use crate::models::{round1, round2, MemData};
use std::ffi::OsString;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStringExt;
use windows_sys::Win32::Foundation::{FreeLibrary, FILETIME, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Power::{
    CallNtPowerInformation, GetSystemPowerStatus, ProcessorInformation, SYSTEM_POWER_STATUS,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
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

/// Reads real-time boosted CPU clock via Windows PDH `% Processor Performance` * base MHz
/// (the same APERF/MPERF-backed formula Windows Task Manager uses).
pub struct Win32CpuClock {
    dll: HMODULE,
    query: *mut std::ffi::c_void,
    counter: *mut std::ffi::c_void,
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
            let _ = collect(query);
            Some(Self { dll, query, counter, collect, get_fmt, close, base_mhz })
        }
    }

    pub fn sample_mhz(&self) -> Option<f64> {
        unsafe {
            if (self.collect)(self.query) != 0 {
                return Some(self.base_mhz);
            }
            let mut val = PdhFmtCounterValue { c_status: 0, double_val: 0.0 };
            // PDH_FMT_DOUBLE = 0x0000_0200
            if (self.get_fmt)(self.counter, 0x0000_0200, std::ptr::null_mut(), &mut val) == 0
                && val.double_val.is_finite()
                && val.double_val > 5.0
                && val.double_val < 300.0
            {
                return Some((self.base_mhz * (val.double_val / 100.0)).round());
            }
            Some(self.base_mhz)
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
