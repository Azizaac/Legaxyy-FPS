use crate::models::{round1, round2, MemData, RamTopology, RamType, StorageKind};
use std::ffi::{c_void, OsString};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStringExt;
use windows_sys::Win32::Foundation::{CloseHandle, FreeLibrary, FILETIME, HMODULE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Power::{
    CallNtPowerInformation, GetSystemPowerStatus, ProcessorInformation, SYSTEM_POWER_STATUS,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemFirmwareTable, GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows_sys::Win32::System::Threading::GetSystemTimes;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessorPowerInformation {
    number: u32,
    max_mhz: u32,
    current_mhz: u32,
    mhz_limit: u32,
    max_idle_state: u32,
    current_idle_state: u32,
}

pub struct Win32CpuLoad {
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    initialized: bool,
}

impl Win32CpuLoad {
    pub fn new() -> Self {
        let mut s = Self {
            prev_idle: 0,
            prev_kernel: 0,
            prev_user: 0,
            initialized: false,
        };
        let _ = s.sample();
        s
    }

    pub fn sample(&mut self) -> Option<f64> {
        unsafe {
            let mut idle: FILETIME = zeroed();
            let mut kernel: FILETIME = zeroed();
            let mut user: FILETIME = zeroed();
            if GetSystemTimes(&mut idle, &mut kernel, &mut user) == 0 {
                return None;
            }
            let i = ft_to_u64(idle);
            let k = ft_to_u64(kernel);
            let u = ft_to_u64(user);
            if !self.initialized {
                self.prev_idle = i;
                self.prev_kernel = k;
                self.prev_user = u;
                self.initialized = true;
                return None;
            }
            let di = i.saturating_sub(self.prev_idle);
            let dk = k.saturating_sub(self.prev_kernel);
            let du = u.saturating_sub(self.prev_user);
            self.prev_idle = i;
            self.prev_kernel = k;
            self.prev_user = u;

            let total = dk.saturating_add(du);
            if total == 0 {
                return Some(0.0);
            }
            let busy = total.saturating_sub(di);
            let pct = (busy as f64 / total as f64) * 100.0;
            Some(round1(pct.clamp(0.0, 100.0)))
        }
    }
}

#[inline]
fn ft_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

#[repr(C)]
struct PdhFmtCounterValue {
    c_status: u32,
    double_val: f64,
}

type PdhOpenQueryFn = unsafe extern "system" fn(*const u16, usize, *mut *mut std::ffi::c_void) -> i32;
type PdhAddCounterFn = unsafe extern "system" fn(*mut std::ffi::c_void, *const u16, usize, *mut *mut std::ffi::c_void) -> i32;
type PdhCollectFn = unsafe extern "system" fn(*mut std::ffi::c_void) -> i32;
type PdhGetFmtFn = unsafe extern "system" fn(*mut std::ffi::c_void, u32, *mut u32, *mut PdhFmtCounterValue) -> i32;
type PdhCloseFn = unsafe extern "system" fn(*mut std::ffi::c_void) -> i32;

/// Reads real-time boosted CPU clock (`% Processor Performance` * base MHz) and
/// total physical disk busy percentage via a single Windows PDH query.
pub struct Win32CpuClock {
    dll: HMODULE,
    query: *mut std::ffi::c_void,
    counter: *mut std::ffi::c_void,
    disk_counter: *mut std::ffi::c_void,
    collect: PdhCollectFn,
    get_fmt: PdhGetFmtFn,
    close: PdhCloseFn,
    base_mhz: f64,
}

unsafe impl Send for Win32CpuClock {}

impl Win32CpuClock {
    pub fn new() -> Option<Self> {
        let base_mhz = read_cpu_base_mhz()?;
        unsafe {
            let dll = LoadLibraryW(to_wide("pdh.dll").as_ptr());
            if dll.is_null() {
                return None;
            }
            let open: PdhOpenQueryFn = std::mem::transmute(GetProcAddress(dll, b"PdhOpenQueryW\0".as_ptr())?);
            let add: PdhAddCounterFn = std::mem::transmute(GetProcAddress(dll, b"PdhAddEnglishCounterW\0".as_ptr())?);
            let collect: PdhCollectFn = std::mem::transmute(GetProcAddress(dll, b"PdhCollectQueryData\0".as_ptr())?);
            let get_fmt: PdhGetFmtFn = std::mem::transmute(GetProcAddress(dll, b"PdhGetFormattedCounterValue\0".as_ptr())?);
            let close: PdhCloseFn = std::mem::transmute(GetProcAddress(dll, b"PdhCloseQuery\0".as_ptr())?);

            let mut query = std::ptr::null_mut();
            if open(std::ptr::null(), 0, &mut query) != 0 || query.is_null() {
                FreeLibrary(dll);
                return None;
            }
            let mut counter = std::ptr::null_mut();
            let path = to_wide("\\Processor Information(_Total)\\% Processor Performance");
            if add(query, path.as_ptr(), 0, &mut counter) != 0 || counter.is_null() {
                close(query);
                FreeLibrary(dll);
                return None;
            }
            let mut disk_counter = std::ptr::null_mut();
            let disk_path = to_wide("\\PhysicalDisk(_Total)\\% Disk Time");
            if add(query, disk_path.as_ptr(), 0, &mut disk_counter) != 0 {
                disk_counter = std::ptr::null_mut();
            }
            let _ = collect(query);
            Some(Self {
                dll,
                query,
                counter,
                disk_counter,
                collect,
                get_fmt,
                close,
                base_mhz,
            })
        }
    }

    /// Returns `(cpu_clock_mhz, disk_busy_pct)`.
    pub fn sample(&self) -> (Option<f64>, Option<f64>) {
        unsafe {
            if (self.collect)(self.query) != 0 {
                return (Some(self.base_mhz), None);
            }
            // PDH_FMT_DOUBLE = 0x0000_0200
            let mut val = PdhFmtCounterValue { c_status: 0, double_val: 0.0 };
            let mhz = if (self.get_fmt)(self.counter, 0x0000_0200, std::ptr::null_mut(), &mut val) == 0
                && val.double_val.is_finite()
                && val.double_val > 5.0
                && val.double_val < 300.0
            {
                Some((self.base_mhz * (val.double_val / 100.0)).round())
            } else {
                Some(self.base_mhz)
            };

            let disk_pct = if !self.disk_counter.is_null() {
                let mut dval = PdhFmtCounterValue { c_status: 0, double_val: 0.0 };
                if (self.get_fmt)(self.disk_counter, 0x0000_0200, std::ptr::null_mut(), &mut dval) == 0
                    && dval.double_val.is_finite()
                {
                    Some(dval.double_val.clamp(0.0, 100.0))
                } else {
                    None
                }
            } else {
                None
            };

            (mhz, disk_pct)
        }
    }
}

impl Drop for Win32CpuClock {
    fn drop(&mut self) {
        unsafe {
            (self.close)(self.query);
            FreeLibrary(self.dll);
        }
    }
}

pub fn read_cpu_base_mhz() -> Option<f64> {
    unsafe {
        let mut si: SYSTEM_INFO = zeroed();
        GetSystemInfo(&mut si);
        let n = (si.dwNumberOfProcessors as usize).clamp(1, 256);
        let mut buf = vec![ProcessorPowerInformation::default(); n];
        let status = CallNtPowerInformation(
            ProcessorInformation,
            std::ptr::null(),
            0,
            buf.as_mut_ptr() as *mut _,
            (buf.len() * size_of::<ProcessorPowerInformation>()) as u32,
        );
        if status != 0 {
            return None;
        }
        buf.iter()
            .find(|b| b.max_mhz > 100)
            .map(|b| b.max_mhz as f64)
            .or_else(|| buf.iter().find(|b| b.current_mhz > 100).map(|b| b.current_mhz as f64))
    }
}

pub fn read_cpu_clock_mhz() -> Option<f64> {
    read_cpu_base_mhz()
}

pub fn read_memory() -> MemData {
    unsafe {
        let mut ms: MEMORYSTATUSEX = zeroed();
        ms.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut ms) == 0 || ms.ullTotalPhys == 0 {
            return MemData::default();
        }
        const GB: f64 = 1024.0 * 1024.0 * 1024.0;
        let total = ms.ullTotalPhys as f64 / GB;
        let used = ms.ullTotalPhys.saturating_sub(ms.ullAvailPhys) as f64 / GB;
        let load = (used / total) * 100.0;
        MemData {
            total_gb: Some(round2(total)),
            used_gb: Some(round2(used)),
            load: Some(round1(load)),
            clock: None,
            power: None,
        }
    }
}

pub fn detect_is_laptop() -> bool {
    unsafe {
        let mut ps: SYSTEM_POWER_STATUS = zeroed();
        if GetSystemPowerStatus(&mut ps) == 0 {
            return false;
        }
        // 128 = No system battery, 255 = Unknown
        ps.BatteryFlag != 128 && ps.BatteryFlag != 255
    }
}

pub fn is_on_ac_power() -> bool {
    unsafe {
        let mut ps: SYSTEM_POWER_STATUS = zeroed();
        if GetSystemPowerStatus(&mut ps) == 0 {
            return true;
        }
        // 0 = Offline (battery), 1 = Online (AC), 255 = Unknown
        ps.ACLineStatus != 0
    }
}

/// Reads physical RAM topology (DIMM count, DDR generation, speed MT/s, voltage mV)
/// directly from Windows SMBIOS Type 17 table via `GetSystemFirmwareTable('RSMB')`.
pub fn read_ram_topology() -> RamTopology {
    const RSMB_SIG: u32 = 0x5253_4D42; // 'RSMB'
    unsafe {
        let needed = GetSystemFirmwareTable(RSMB_SIG, 0, std::ptr::null_mut(), 0);
        if needed < 12 || needed > 1_048_576 {
            return RamTopology::default();
        }
        let mut buf = vec![0u8; needed as usize];
        let got = GetSystemFirmwareTable(RSMB_SIG, 0, buf.as_mut_ptr(), needed);
        if got < 12 {
            return RamTopology::default();
        }
        parse_smbios_type17(&buf[..got as usize])
    }
}

fn parse_smbios_type17(raw: &[u8]) -> RamTopology {
    if raw.len() < 8 {
        return RamTopology::default();
    }
    let table_len = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
    let table = &raw[8..raw.len().min(8 + table_len)];

    let mut topo = RamTopology::default();
    let mut total_mb: f64 = 0.0;
    let mut i = 0usize;

    while i + 4 <= table.len() {
        let stype = table[i];
        let slen = table[i + 1] as usize;
        if slen < 4 || i + slen > table.len() {
            break;
        }

        if stype == 17 && slen >= 0x15 {
            let s = &table[i..i + slen];
            let raw_size = u16::from_le_bytes([s[0x0C], s[0x0D]]);
            let size_mb: f64 = if raw_size == 0 || raw_size == 0xFFFF {
                0.0
            } else if raw_size == 0x7FFF && slen >= 0x20 {
                let ext = u32::from_le_bytes([s[0x1C], s[0x1D], s[0x1E], s[0x1F]]) & 0x7FFF_FFFF;
                ext as f64
            } else if (raw_size & 0x8000) != 0 {
                (raw_size & 0x7FFF) as f64 / 1024.0
            } else {
                raw_size as f64
            };

            if size_mb > 0.0 {
                topo.dimm_count += 1;
                total_mb += size_mb;

                let form_factor = s[0x0E];
                if form_factor == 0x0D {
                    topo.is_sodimm = true;
                }

                let mem_type = match s[0x12] {
                    0x18 => Some(RamType::Ddr3),
                    0x1A => Some(RamType::Ddr4),
                    0x1E => Some(RamType::LpDdr4),
                    0x22 => Some(RamType::Ddr5),
                    0x23 => Some(RamType::LpDdr5),
                    _ => None,
                };
                if topo.ram_type.is_none() {
                    topo.ram_type = mem_type;
                }

                let mut speed = if slen >= 0x22 {
                    u16::from_le_bytes([s[0x20], s[0x21]]) as u32
                } else {
                    0
                };
                if speed == 0xFFFF && slen >= 0x58 {
                    speed = u32::from_le_bytes([s[0x54], s[0x55], s[0x56], s[0x57]]);
                }
                if speed == 0 && slen >= 0x17 {
                    speed = u16::from_le_bytes([s[0x15], s[0x16]]) as u32;
                }
                if (400..=16000).contains(&speed) {
                    topo.speed_mts = Some(topo.speed_mts.map_or(speed, |prev| prev.max(speed)));
                }

                if slen >= 0x28 {
                    let mv = u16::from_le_bytes([s[0x26], s[0x27]]) as u32;
                    if (500..=2000).contains(&mv) {
                        topo.voltage_mv = Some(topo.voltage_mv.map_or(mv, |prev| prev.max(mv)));
                    }
                }
            }
        }

        // Advance past unformatted string section terminated by \0\0.
        let mut next = i + slen;
        while next + 1 < table.len() {
            if table[next] == 0 && table[next + 1] == 0 {
                next += 2;
                break;
            }
            next += 1;
        }
        if next <= i + slen {
            break;
        }
        i = next;
    }

    topo.total_gb = (total_mb / 1024.0).round();
    topo
}

/// Classifies physical drives using `IOCTL_STORAGE_QUERY_PROPERTY` (bus type + seek penalty),
/// falling back to registry disk names if device metadata is inaccessible.
pub fn read_storage_kinds(fallback_names: &[String]) -> Vec<StorageKind> {
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    let mut kinds = Vec::new();

    for idx in 0..16u32 {
        let dev_path = to_wide(&format!("\\\\.\\PhysicalDrive{idx}"));
        let h = unsafe {
            CreateFileW(
                dev_path.as_ptr(),
                0, // metadata-only access works without elevation
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            continue;
        }

        let bus_type = query_storage_bus_type(h, IOCTL_STORAGE_QUERY_PROPERTY);
        let seek_penalty = query_storage_seek_penalty(h, IOCTL_STORAGE_QUERY_PROPERTY);
        unsafe { CloseHandle(h) };

        let kind = match (bus_type, seek_penalty) {
            (Some(17), _) => StorageKind::NvmeSsd, // BusTypeNvme
            (Some(7), _) => StorageKind::UsbOrUnknown, // BusTypeUsb
            (_, Some(true)) => StorageKind::Hdd,
            (_, Some(false)) => StorageKind::SataSsd,
            (Some(11) | Some(3), None) => StorageKind::SataSsd,
            _ => StorageKind::UsbOrUnknown,
        };
        kinds.push(kind);
    }

    if !kinds.is_empty() {
        return kinds;
    }

    fallback_names
        .iter()
        .map(|sname| {
            let n = sname.to_ascii_uppercase();
            if n.contains("NVME") {
                StorageKind::NvmeSsd
            } else if n.contains("SSD") || n.contains("M.2") {
                StorageKind::SataSsd
            } else if n.contains("HDD") || n.contains("HARD") || n.contains("7200") || n.contains("5400") {
                StorageKind::Hdd
            } else {
                StorageKind::UsbOrUnknown
            }
        })
        .collect()
}

fn query_storage_bus_type(handle: windows_sys::Win32::Foundation::HANDLE, ioctl: u32) -> Option<u8> {
    #[repr(C)]
    struct StoragePropertyQuery {
        property_id: u32,
        query_type: u32,
        additional: [u8; 4],
    }
    let query = StoragePropertyQuery {
        property_id: 0, // StorageDeviceProperty
        query_type: 0,  // PropertyStandardQuery
        additional: [0; 4],
    };
    let mut out = [0u8; 512];
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            ioctl,
            &query as *const _ as *const c_void,
            size_of::<StoragePropertyQuery>() as u32,
            out.as_mut_ptr() as *mut c_void,
            out.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    // STORAGE_DEVICE_DESCRIPTOR.BusType is at byte offset 28.
    if ok != 0 && returned >= 32 {
        Some(out[28])
    } else {
        None
    }
}

fn query_storage_seek_penalty(handle: windows_sys::Win32::Foundation::HANDLE, ioctl: u32) -> Option<bool> {
    #[repr(C)]
    struct StoragePropertyQuery {
        property_id: u32,
        query_type: u32,
        additional: [u8; 4],
    }
    #[repr(C)]
    struct SeekPenaltyDesc {
        version: u32,
        size: u32,
        incurs_seek_penalty: u8,
        _pad: [u8; 3],
    }
    let query = StoragePropertyQuery {
        property_id: 7, // StorageDeviceSeekPenaltyProperty
        query_type: 0,
        additional: [0; 4],
    };
    let mut out = SeekPenaltyDesc {
        version: 0,
        size: 0,
        incurs_seek_penalty: 0,
        _pad: [0; 3],
    };
    let mut returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            ioctl,
            &query as *const _ as *const c_void,
            size_of::<StoragePropertyQuery>() as u32,
            &mut out as *mut _ as *mut c_void,
            size_of::<SeekPenaltyDesc>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok != 0 && returned >= 9 {
        Some(out.incurs_seek_penalty != 0)
    } else {
        None
    }
}

pub fn read_cpu_name() -> Option<String> {
    read_reg_sz(
        HKEY_LOCAL_MACHINE,
        "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0",
        "ProcessorNameString",
    )
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
}

pub fn read_fallback_gpu_name() -> Option<String> {
    for idx in 0..4 {
        let sub = format!(
            "SYSTEM\\CurrentControlSet\\Control\\Class\\{{4d36e968-e325-11ce-bfc1-08002be10318}}\\{idx:04}"
        );
        if let Some(desc) = read_reg_sz(HKEY_LOCAL_MACHINE, &sub, "DriverDesc") {
            let trimmed = desc.trim();
            if !trimmed.is_empty() && !trimmed.contains("Basic Display") {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn read_storage_names() -> Vec<String> {
    let mut names = Vec::new();
    let sub = "SYSTEM\\CurrentControlSet\\Services\\disk\\Enum";
    let count = read_reg_dword(HKEY_LOCAL_MACHINE, sub, "Count").unwrap_or(0);
    for i in 0..count.min(16) {
        if let Some(val) = read_reg_sz(HKEY_LOCAL_MACHINE, sub, &i.to_string()) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                names.push(trimmed.to_string());
            }
        }
    }
    names
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn read_reg_sz(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        let sub_w = to_wide(subkey);
        if RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }
        let val_w = to_wide(value_name);
        let mut reg_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let rc = RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            std::ptr::null_mut(),
            &mut byte_len,
        );
        if rc != 0 || reg_type != REG_SZ || byte_len == 0 || byte_len > 8192 {
            RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize + 1) / 2];
        let rc = RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            buf.as_mut_ptr() as *mut u8,
            &mut byte_len,
        );
        RegCloseKey(hkey);
        if rc != 0 {
            return None;
        }
        while buf.last() == Some(&0) {
            buf.pop();
        }
        Some(OsString::from_wide(&buf).to_string_lossy().into_owned())
    }
}

fn read_reg_dword(root: HKEY, subkey: &str, value_name: &str) -> Option<u32> {
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        let sub_w = to_wide(subkey);
        if RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }
        let val_w = to_wide(value_name);
        let mut reg_type: u32 = 0;
        let mut val: u32 = 0;
        let mut byte_len: u32 = size_of::<u32>() as u32;
        let rc = RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            &mut val as *mut u32 as *mut u8,
            &mut byte_len,
        );
        RegCloseKey(hkey);
        if rc == 0 {
            Some(val)
        } else {
            None
        }
    }
}
