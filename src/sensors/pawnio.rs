//! Native PawnIO kernel-driver CPU temperature & RAPL package power backend.
//! Communicates with the WHQL-signed PawnIO driver strictly over its public IOCTL
//! interface using signed LGPL-2.1 modules (AMDFamily17.bin / IntelMSR.bin).

use crate::models::round1;
use std::ffi::c_void;
use std::ptr;
use std::time::Instant;
use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, ReleaseMutex, WaitForSingleObject,
};

const AMD_FAMILY17_MOD: &[u8] = include_bytes!("../../assets/pawnio/AMDFamily17.bin");
const INTEL_MSR_MOD: &[u8] = include_bytes!("../../assets/pawnio/IntelMSR.bin");

// CTL_CODE(41394, func, METHOD_BUFFERED=0, FILE_ANY_ACCESS=0)
const DEVICE_TYPE: u32 = 41394;
const IOCTL_PIO_LOAD_BINARY: u32 = (DEVICE_TYPE << 16) | (0x821 << 2);
const IOCTL_PIO_EXECUTE_FN: u32 = (DEVICE_TYPE << 16) | (0x841 << 2);

// AMD Zen (Family 17h..=1Ah) registers
const AMD_SMN_THM_TCON_CUR_TMP: u64 = 0x0005_9800;
const AMD_TEMP_OFFSET_FLAG: u32 = 1 << 19;
const AMD_MSR_PWR_UNIT: u64 = 0xC001_0299;
const AMD_MSR_PKG_ENERGY_STAT: u64 = 0xC001_029B;

// Intel Core registers
const INTEL_MSR_TEMP_TARGET: u64 = 0x0000_01A2;
const INTEL_MSR_PKG_THERM_STATUS: u64 = 0x0000_01B1;
const INTEL_MSR_CORE_THERM_STATUS: u64 = 0x0000_019C;
const INTEL_MSR_RAPL_POWER_UNIT: u64 = 0x0000_0606;
const INTEL_MSR_PKG_ENERGY_STATUS: u64 = 0x0000_0611;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CpuKind {
    AmdZen,
    Intel,
}

pub struct PawnIoCpu {
    handle: HANDLE,
    pci_mutex: HANDLE,
    kind: CpuKind,
    tctl_offset: f64,
    intel_tj_max: f64,
    energy_unit: Option<f64>,
    prev_energy: Option<(u32, Instant)>,
}

unsafe impl Send for PawnIoCpu {}

impl PawnIoCpu {
    pub fn try_init(cpu_name: Option<&str>) -> Option<Self> {
        let upper = cpu_name.unwrap_or("").to_ascii_uppercase();
        let try_amd_first = upper.contains("AMD") || upper.contains("RYZEN");

        let candidates: [(CpuKind, &[u8]); 2] = if try_amd_first {
            [
                (CpuKind::AmdZen, AMD_FAMILY17_MOD),
                (CpuKind::Intel, INTEL_MSR_MOD),
            ]
        } else {
            [
                (CpuKind::Intel, INTEL_MSR_MOD),
                (CpuKind::AmdZen, AMD_FAMILY17_MOD),
            ]
        };

        for (kind, blob) in candidates {
            let Some(handle) = open_pawnio_device() else {
                return None;
            };
            if !load_binary(handle, blob) {
                unsafe { CloseHandle(handle) };
                continue;
            }

            let pci_mutex = create_pci_mutex();
            let tctl_offset = detect_amd_tctl_offset(&upper);
            let mut inst = Self {
                handle,
                pci_mutex,
                kind,
                tctl_offset,
                intel_tj_max: 100.0,
                energy_unit: None,
                prev_energy: None,
            };

            match kind {
                CpuKind::AmdZen => {
                    if let Some(unit_raw) = inst.read_msr(AMD_MSR_PWR_UNIT) {
                        let esu = ((unit_raw >> 8) & 0x1F) as i32;
                        if (1..=30).contains(&esu) {
                            inst.energy_unit = Some(0.5_f64.powi(esu));
                        }
                    }
                    if let Some(e) = inst.read_msr(AMD_MSR_PKG_ENERGY_STAT) {
                        inst.prev_energy = Some((e as u32, Instant::now()));
                    }
                }
                CpuKind::Intel => {
                    if let Some(t) = inst.read_msr(INTEL_MSR_TEMP_TARGET) {
                        let tj = ((t >> 16) & 0xFF) as f64;
                        if (60.0..=125.0).contains(&tj) {
                            inst.intel_tj_max = tj;
                        }
                    }
                    if let Some(unit_raw) = inst.read_msr(INTEL_MSR_RAPL_POWER_UNIT) {
                        let esu = ((unit_raw >> 8) & 0x1F) as i32;
                        if (1..=30).contains(&esu) {
                            inst.energy_unit = Some(0.5_f64.powi(esu));
                        }
                    }
                    if let Some(e) = inst.read_msr(INTEL_MSR_PKG_ENERGY_STATUS) {
                        inst.prev_energy = Some((e as u32, Instant::now()));
                    }
                }
            }

            return Some(inst);
        }

        None
    }

    pub fn sample(&mut self) -> (Option<f64>, Option<f64>) {
        match self.kind {
            CpuKind::AmdZen => (self.sample_amd_temp(), self.sample_rapl_power(AMD_MSR_PKG_ENERGY_STAT)),
            CpuKind::Intel => (
                self.sample_intel_temp(),
                self.sample_rapl_power(INTEL_MSR_PKG_ENERGY_STATUS),
            ),
        }
    }

    fn sample_amd_temp(&self) -> Option<f64> {
        let raw = self.read_smn(AMD_SMN_THM_TCON_CUR_TMP)? as u32;
        decode_amd_temp(raw, self.tctl_offset)
    }

    fn sample_intel_temp(&self) -> Option<f64> {
        let raw = self
            .read_msr(INTEL_MSR_PKG_THERM_STATUS)
            .filter(|&v| (v & (1 << 31)) != 0)
            .or_else(|| {
                self.read_msr(INTEL_MSR_CORE_THERM_STATUS)
                    .filter(|&v| (v & (1 << 31)) != 0)
            })?;
        let readout = ((raw >> 16) & 0x7F) as f64;
        let temp = self.intel_tj_max - readout;
        if (5.0..=130.0).contains(&temp) {
            Some(round1(temp))
        } else {
            None
        }
    }

    fn sample_rapl_power(&mut self, msr: u64) -> Option<f64> {
        let unit = self.energy_unit?;
        let raw = self.read_msr(msr)? as u32;
        let now = Instant::now();
        let prev = self.prev_energy.replace((raw, now));
        let (prev_raw, prev_t) = prev?;
        let dt = now.duration_since(prev_t).as_secs_f64();
        if dt < 0.05 {
            return None;
        }
        let delta = raw.wrapping_sub(prev_raw) as f64;
        let watts = (delta * unit) / dt;
        if watts.is_finite() && (0.5..=600.0).contains(&watts) {
            Some(round1(watts))
        } else {
            None
        }
    }

    fn read_msr(&self, msr: u64) -> Option<u64> {
        let mut out = [0u64; 1];
        if execute_fn(self.handle, "ioctl_read_msr", &[msr], &mut out) {
            Some(out[0])
        } else {
            None
        }
    }

    fn read_smn(&self, addr: u64) -> Option<u64> {
        unsafe {
            if !self.pci_mutex.is_null() {
                WaitForSingleObject(self.pci_mutex, 50);
            }
        }
        let mut out = [0u64; 1];
        let ok = execute_fn(self.handle, "ioctl_read_smn", &[addr], &mut out);
        unsafe {
            if !self.pci_mutex.is_null() {
                ReleaseMutex(self.pci_mutex);
            }
        }
        ok.then_some(out[0])
    }
}

impl Drop for PawnIoCpu {
    fn drop(&mut self) {
        unsafe {
            if !self.pci_mutex.is_null() {
                CloseHandle(self.pci_mutex);
            }
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                CloseHandle(self.handle);
            }
        }
    }
}

fn detect_amd_tctl_offset(upper_name: &str) -> f64 {
    if upper_name.contains("1600X")
        || upper_name.contains("1700X")
        || upper_name.contains("1800X")
    {
        -20.0
    } else if upper_name.contains("2700X") {
        -10.0
    } else {
        0.0
    }
}

fn open_pawnio_device() -> Option<HANDLE> {
    let paths = ["\\\\.\\GlobalRoot\\Device\\PawnIO", "\\\\.\\PawnIO"];
    for path in paths {
        let w: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let h = unsafe {
            CreateFileW(
                w.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if !h.is_null() && h != INVALID_HANDLE_VALUE {
            return Some(h);
        }
    }
    None
}

fn load_binary(handle: HANDLE, blob: &[u8]) -> bool {
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_PIO_LOAD_BINARY,
            blob.as_ptr() as *const c_void,
            blob.len() as u32,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
    ok != 0
}

fn execute_fn(handle: HANDLE, fn_name: &str, inputs: &[u64], outputs: &mut [u64]) -> bool {
    let mut in_buf = vec![0u8; 32 + inputs.len() * 8];
    let name_bytes = fn_name.as_bytes();
    let n = name_bytes.len().min(31);
    in_buf[..n].copy_from_slice(&name_bytes[..n]);
    for (i, &v) in inputs.iter().enumerate() {
        let off = 32 + i * 8;
        in_buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }

    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_PIO_EXECUTE_FN,
            in_buf.as_ptr() as *const c_void,
            in_buf.len() as u32,
            outputs.as_mut_ptr() as *mut c_void,
            (outputs.len() * 8) as u32,
            &mut returned,
            ptr::null_mut(),
        )
    };
    ok != 0 && (returned as usize) >= outputs.len() * 8
}

fn create_pci_mutex() -> HANDLE {
    let name: Vec<u16> = "Global\\Access_PCI\0".encode_utf16().collect();
    unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) }
}

fn decode_amd_temp(raw: u32, tctl_offset: f64) -> Option<f64> {
    let mut temp = ((raw >> 21) & 0x7FF) as f64 * 0.125;
    if (raw & AMD_TEMP_OFFSET_FLAG) != 0 {
        temp -= 49.0;
    }
    temp += tctl_offset;
    if (5.0..=130.0).contains(&temp) {
        Some(round1(temp))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_zen_tctl_normal_and_range_adjusted() {
        // 50.0 C without range-adjust bit: 50 / 0.125 = 400 -> 400 << 21
        assert_eq!(decode_amd_temp(400 << 21, 0.0), Some(50.0));
        // 48.5 C with range-adjust bit (+49C encoded = 97.5C -> 780 << 21 | bit19)
        assert_eq!(decode_amd_temp((780 << 21) | AMD_TEMP_OFFSET_FLAG, 0.0), Some(48.5));
    }
}
