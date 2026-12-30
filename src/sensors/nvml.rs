//! Dynamic NVIDIA NVML (`nvml.dll`) GPU sensor backend.
//! Loaded at runtime via LoadLibraryW so non-NVIDIA systems incur zero cost or failure.

use crate::models::{round1, round2, GpuData};
use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::ptr;
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type NvmlReturn = c_int;
type NvmlDevice = *mut c_void;
const NVML_SUCCESS: NvmlReturn = 0;

#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

type InitFn = unsafe extern "C" fn() -> NvmlReturn;
type ShutdownFn = unsafe extern "C" fn() -> NvmlReturn;
type GetHandleFn = unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn;
type GetNameFn = unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn;
type GetTempFn = unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn;
type GetPowerFn = unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn;
type GetUtilFn = unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn;
type GetClockFn = unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn;
type GetMemFn = unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn;
type GetFanFn = unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn;

pub struct NvmlMonitor {
    dll: HMODULE,
    device: NvmlDevice,
    pub gpu_name: String,
    shutdown: ShutdownFn,
    get_temp: Option<GetTempFn>,
    get_power: Option<GetPowerFn>,
    get_util: Option<GetUtilFn>,
    get_clock: Option<GetClockFn>,
    get_mem: Option<GetMemFn>,
    get_fan: Option<GetFanFn>,
}

unsafe impl Send for NvmlMonitor {}

impl NvmlMonitor {
    pub fn try_init() -> Option<Self> {
        unsafe {
            let candidates = [
                "nvml.dll",
                "C:\\Program Files\\NVIDIA Corporation\\NVSMI\\nvml.dll",
            ];
            let mut dll: HMODULE = ptr::null_mut();
            for path in candidates {
                let w: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
                dll = LoadLibraryW(w.as_ptr());
                if !dll.is_null() {
                    break;
                }
            }
            if dll.is_null() {
                return None;
            }

            let init: InitFn = std::mem::transmute(
                GetProcAddress(dll, b"nvmlInit_v2\0".as_ptr())
                    .or_else(|| GetProcAddress(dll, b"nvmlInit\0".as_ptr()))?,
            );
            let shutdown: ShutdownFn =
                std::mem::transmute(GetProcAddress(dll, b"nvmlShutdown\0".as_ptr())?);
            let get_handle: GetHandleFn = std::mem::transmute(
                GetProcAddress(dll, b"nvmlDeviceGetHandleByIndex_v2\0".as_ptr())
                    .or_else(|| GetProcAddress(dll, b"nvmlDeviceGetHandleByIndex\0".as_ptr()))?,
            );

            if init() != NVML_SUCCESS {
                FreeLibrary(dll);
                return None;
            }

            let mut device: NvmlDevice = ptr::null_mut();
            if get_handle(0, &mut device) != NVML_SUCCESS || device.is_null() {
                shutdown();
                FreeLibrary(dll);
                return None;
            }

            let mut gpu_name = "NVIDIA GPU".to_string();
            if let Some(f) = GetProcAddress(dll, b"nvmlDeviceGetName\0".as_ptr()) {
                let get_name: GetNameFn = std::mem::transmute(f);
                let mut buf = [0i8; 128];
                if get_name(device, buf.as_mut_ptr(), buf.len() as u32) == NVML_SUCCESS {
                    gpu_name = CStr::from_ptr(buf.as_ptr())
                        .to_string_lossy()
                        .trim()
                        .to_string();
                }
            }

            let get_temp = GetProcAddress(dll, b"nvmlDeviceGetTemperature\0".as_ptr())
                .map(|p| std::mem::transmute(p));
            let get_power = GetProcAddress(dll, b"nvmlDeviceGetPowerUsage\0".as_ptr())
                .map(|p| std::mem::transmute(p));
            let get_util = GetProcAddress(dll, b"nvmlDeviceGetUtilizationRates\0".as_ptr())
                .map(|p| std::mem::transmute(p));
            let get_clock = GetProcAddress(dll, b"nvmlDeviceGetClockInfo\0".as_ptr())
                .map(|p| std::mem::transmute(p));
            let get_mem = GetProcAddress(dll, b"nvmlDeviceGetMemoryInfo\0".as_ptr())
                .map(|p| std::mem::transmute(p));
            let get_fan = GetProcAddress(dll, b"nvmlDeviceGetFanSpeed\0".as_ptr())
                .map(|p| std::mem::transmute(p));

            Some(Self {
                dll,
                device,
                gpu_name,
                shutdown,
                get_temp,
                get_power,
                get_util,
                get_clock,
                get_mem,
                get_fan,
            })
        }
    }

    pub fn sample(&self) -> GpuData {
        let mut out = GpuData::default();
        unsafe {
            if let Some(f) = self.get_temp {
                let mut t = 0u32;
                if f(self.device, 0, &mut t) == NVML_SUCCESS && t > 0 {
                    out.temp = Some(t as f64);
                }
            }
            if let Some(f) = self.get_power {
                let mut mw = 0u32;
                if f(self.device, &mut mw) == NVML_SUCCESS && mw > 0 {
                    out.power = Some(round1(mw as f64 / 1000.0));
                }
            }
            if let Some(f) = self.get_util {
                let mut u = NvmlUtilization::default();
                if f(self.device, &mut u) == NVML_SUCCESS {
                    out.load = Some(u.gpu.min(100) as f64);
                }
            }
            if let Some(f) = self.get_clock {
                let mut clk = 0u32;
                if f(self.device, 0, &mut clk) == NVML_SUCCESS && clk > 0 {
                    out.core_clock = Some(clk as f64);
                }
                if f(self.device, 2, &mut clk) == NVML_SUCCESS && clk > 0 {
                    out.mem_clock = Some(clk as f64);
                }
            }
            if let Some(f) = self.get_mem {
                let mut m = NvmlMemory::default();
                if f(self.device, &mut m) == NVML_SUCCESS && m.total > 0 {
                    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
                    out.vram_used_gb = Some(round2(m.used as f64 / GB));
                    out.vram_total_gb = Some(round2(m.total as f64 / GB));
                }
            }
            // shortcut: NVML reports fan % rather than RPM; left unset if fan RPM unavailable.
            let _ = self.get_fan;
        }
        out.compute_vram_pct();
        out
    }
}

impl Drop for NvmlMonitor {
    fn drop(&mut self) {
        unsafe {
            (self.shutdown)();
            FreeLibrary(self.dll);
        }
    }
}
