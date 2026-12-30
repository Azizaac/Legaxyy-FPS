//! Dynamic AMD ADLX (`amdadlx64.dll`) GPU sensor backend.
//! Zero SDK compile-time dependency; vtable layouts verified from GPUOpen ADLX C headers.

use crate::models::{round1, round2, GpuData};
use std::ffi::{c_char, c_int, c_long, c_uint, c_void, CStr};
use std::ptr;
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type AdlxResult = c_int;
const ADLX_OK: AdlxResult = 0;
const ADLX_GPU_TYPE_DISCRETE: c_int = 2;

type QueryFullVersionFn = unsafe extern "C" fn(*mut u64) -> AdlxResult;
type InitializeFn = unsafe extern "C" fn(u64, *mut *mut IAdlxSystem) -> AdlxResult;
type TerminateFn = unsafe extern "C" fn() -> AdlxResult;

#[repr(C)]
struct IAdlxSystem {
    vtbl: *const IAdlxSystemVtbl,
}

#[repr(C)]
struct IAdlxSystemVtbl {
    get_hybrid_graphics_type: *const c_void,
    get_gpus: unsafe extern "system" fn(*mut IAdlxSystem, *mut *mut IAdlxGpuList) -> AdlxResult,
    query_interface: *const c_void,
    get_displays_services: *const c_void,
    get_desktops_services: *const c_void,
    get_gpus_changed_handling: *const c_void,
    enable_log: *const c_void,
    get_3d_settings_services: *const c_void,
    get_gpu_tuning_services: *const c_void,
    get_performance_monitoring_services: unsafe extern "system" fn(
        *mut IAdlxSystem,
        *mut *mut IAdlxPerfMonServices,
    ) -> AdlxResult,
    total_system_ram: *const c_void,
    get_i2c: *const c_void,
}

#[repr(C)]
struct IAdlxGpuList {
    vtbl: *const IAdlxGpuListVtbl,
}

#[repr(C)]
struct IAdlxGpuListVtbl {
    acquire: unsafe extern "system" fn(*mut IAdlxGpuList) -> c_long,
    release: unsafe extern "system" fn(*mut IAdlxGpuList) -> c_long,
    query_interface: *const c_void,
    size: unsafe extern "system" fn(*mut IAdlxGpuList) -> c_uint,
    empty: *const c_void,
    begin: *const c_void,
    end: *const c_void,
    at: *const c_void,
    clear: *const c_void,
    remove_back: *const c_void,
    add_back: *const c_void,
    at_gpu_list:
        unsafe extern "system" fn(*mut IAdlxGpuList, c_uint, *mut *mut IAdlxGpu) -> AdlxResult,
    add_back_gpu_list: *const c_void,
}

#[repr(C)]
struct IAdlxGpu {
    vtbl: *const IAdlxGpuVtbl,
}

#[repr(C)]
struct IAdlxGpuVtbl {
    acquire: unsafe extern "system" fn(*mut IAdlxGpu) -> c_long,
    release: unsafe extern "system" fn(*mut IAdlxGpu) -> c_long,
    query_interface: *const c_void,
    vendor_id: *const c_void,
    asic_family_type: *const c_void,
    gpu_type: unsafe extern "system" fn(*mut IAdlxGpu, *mut c_int) -> AdlxResult,
    is_external: *const c_void,
    name: unsafe extern "system" fn(*mut IAdlxGpu, *mut *const c_char) -> AdlxResult,
    driver_path: *const c_void,
    pnp_string: *const c_void,
    has_desktops: *const c_void,
    total_vram: unsafe extern "system" fn(*mut IAdlxGpu, *mut c_uint) -> AdlxResult,
}

#[repr(C)]
struct IAdlxPerfMonServices {
    vtbl: *const IAdlxPerfMonServicesVtbl,
}

#[repr(C)]
struct IAdlxPerfMonServicesVtbl {
    acquire: unsafe extern "system" fn(*mut IAdlxPerfMonServices) -> c_long,
    release: unsafe extern "system" fn(*mut IAdlxPerfMonServices) -> c_long,
    query_interface: *const c_void,
    get_sampling_interval_range: *const c_void,
    set_sampling_interval: *const c_void,
    get_sampling_interval: *const c_void,
    get_max_history_range: *const c_void,
    set_max_history: *const c_void,
    get_max_history: *const c_void,
    clear_history: *const c_void,
    get_current_history_size: *const c_void,
    start_tracking: *const c_void,
    stop_tracking: *const c_void,
    get_all_metrics_history: *const c_void,
    get_gpu_metrics_history: *const c_void,
    get_system_metrics_history: *const c_void,
    get_fps_history: *const c_void,
    get_current_all_metrics: *const c_void,
    get_current_gpu_metrics: unsafe extern "system" fn(
        *mut IAdlxPerfMonServices,
        *mut IAdlxGpu,
        *mut *mut IAdlxGpuMetrics,
    ) -> AdlxResult,
}

#[repr(C)]
struct IAdlxGpuMetrics {
    vtbl: *const IAdlxGpuMetricsVtbl,
}

#[repr(C)]
struct IAdlxGpuMetricsVtbl {
    acquire: unsafe extern "system" fn(*mut IAdlxGpuMetrics) -> c_long,
    release: unsafe extern "system" fn(*mut IAdlxGpuMetrics) -> c_long,
    query_interface: unsafe extern "system" fn(
        *mut IAdlxGpuMetrics,
        *const u16,
        *mut *mut c_void,
    ) -> AdlxResult,
    timestamp: *const c_void,
    gpu_usage: unsafe extern "system" fn(*mut IAdlxGpuMetrics, *mut f64) -> AdlxResult,
    gpu_clock_speed: unsafe extern "system" fn(*mut IAdlxGpuMetrics, *mut c_int) -> AdlxResult,
    gpu_vram_clock_speed: unsafe extern "system" fn(*mut IAdlxGpuMetrics, *mut c_int) -> AdlxResult,
    gpu_temperature: unsafe extern "system" fn(*mut IAdlxGpuMetrics, *mut f64) -> AdlxResult,
    gpu_hotspot_temperature:
        unsafe extern "system" fn(*mut IAdlxGpuMetrics, *mut f64) -> AdlxResult,
    gpu_power: unsafe extern "system" fn(*mut IAdlxGpuMetrics, *mut f64) -> AdlxResult,
    gpu_total_board_power: unsafe extern "system" fn(*mut IAdlxGpuMetrics, *mut f64) -> AdlxResult,
    gpu_fan_speed: unsafe extern "system" fn(*mut IAdlxGpuMetrics, *mut c_int) -> AdlxResult,
    gpu_vram: unsafe extern "system" fn(*mut IAdlxGpuMetrics, *mut c_int) -> AdlxResult,
    gpu_voltage: *const c_void,
    gpu_intake_temperature: *const c_void,
}

#[repr(C)]
struct IAdlxGpuMetrics1 {
    vtbl: *const IAdlxGpuMetrics1Vtbl,
}

#[repr(C)]
struct IAdlxGpuMetrics1Vtbl {
    base: IAdlxGpuMetricsVtbl,
    gpu_memory_temperature:
        unsafe extern "system" fn(*mut IAdlxGpuMetrics1, *mut f64) -> AdlxResult,
}

pub struct AdlxMonitor {
    dll: HMODULE,
    terminate: TerminateFn,
    perf: *mut IAdlxPerfMonServices,
    gpu: *mut IAdlxGpu,
    pub gpu_name: String,
    vram_total_gb: Option<f64>,
}

// ADLX calls happen exclusively from the single HardwareMonitor polling thread.
unsafe impl Send for AdlxMonitor {}

impl AdlxMonitor {
    pub fn try_init() -> Option<Self> {
        unsafe {
            let dll_name: Vec<u16> = "amdadlx64.dll\0".encode_utf16().collect();
            let dll = LoadLibraryW(dll_name.as_ptr());
            if dll.is_null() {
                return None;
            }

            let qver_ptr = GetProcAddress(dll, b"ADLXQueryFullVersion\0".as_ptr());
            let init_ptr = GetProcAddress(dll, b"ADLXInitialize\0".as_ptr());
            let term_ptr = GetProcAddress(dll, b"ADLXTerminate\0".as_ptr());
            let (Some(qver_p), Some(init_p), Some(term_p)) = (qver_ptr, init_ptr, term_ptr) else {
                FreeLibrary(dll);
                return None;
            };

            let query_ver: QueryFullVersionFn = std::mem::transmute(qver_p);
            let initialize: InitializeFn = std::mem::transmute(init_p);
            let terminate: TerminateFn = std::mem::transmute(term_p);

            let mut full_ver: u64 = 0;
            if query_ver(&mut full_ver) != ADLX_OK {
                FreeLibrary(dll);
                return None;
            }

            let mut sys: *mut IAdlxSystem = ptr::null_mut();
            if initialize(full_ver, &mut sys) != ADLX_OK || sys.is_null() {
                FreeLibrary(dll);
                return None;
            }

            let mut gpus: *mut IAdlxGpuList = ptr::null_mut();
            if ((*(*sys).vtbl).get_gpus)(sys, &mut gpus) != ADLX_OK || gpus.is_null() {
                terminate();
                FreeLibrary(dll);
                return None;
            }

            let count = ((*(*gpus).vtbl).size)(gpus);
            let mut chosen_gpu: *mut IAdlxGpu = ptr::null_mut();
            let mut chosen_is_discrete = false;
            let mut chosen_vram_mb = 0u32;

            for i in 0..count {
                let mut g: *mut IAdlxGpu = ptr::null_mut();
                if ((*(*gpus).vtbl).at_gpu_list)(gpus, i, &mut g) != ADLX_OK || g.is_null() {
                    continue;
                }
                let mut gtype: c_int = 0;
                let _ = ((*(*g).vtbl).gpu_type)(g, &mut gtype);
                let mut vram_mb: c_uint = 0;
                let _ = ((*(*g).vtbl).total_vram)(g, &mut vram_mb);
                let is_discrete = gtype == ADLX_GPU_TYPE_DISCRETE;

                let better = chosen_gpu.is_null()
                    || (is_discrete && !chosen_is_discrete)
                    || (is_discrete == chosen_is_discrete && vram_mb > chosen_vram_mb);

                if better {
                    if !chosen_gpu.is_null() {
                        ((*(*chosen_gpu).vtbl).release)(chosen_gpu);
                    }
                    chosen_gpu = g;
                    chosen_is_discrete = is_discrete;
                    chosen_vram_mb = vram_mb;
                } else {
                    ((*(*g).vtbl).release)(g);
                }
            }
            ((*(*gpus).vtbl).release)(gpus);

            if chosen_gpu.is_null() {
                terminate();
                FreeLibrary(dll);
                return None;
            }

            let mut name_ptr: *const c_char = ptr::null();
            let gpu_name = if ((*(*chosen_gpu).vtbl).name)(chosen_gpu, &mut name_ptr) == ADLX_OK
                && !name_ptr.is_null()
            {
                CStr::from_ptr(name_ptr).to_string_lossy().trim().to_string()
            } else {
                "AMD Radeon GPU".to_string()
            };

            let vram_total_gb = if chosen_vram_mb > 0 {
                Some(round2(chosen_vram_mb as f64 / 1024.0))
            } else {
                None
            };

            let mut perf: *mut IAdlxPerfMonServices = ptr::null_mut();
            if ((*(*sys).vtbl).get_performance_monitoring_services)(sys, &mut perf) != ADLX_OK
                || perf.is_null()
            {
                ((*(*chosen_gpu).vtbl).release)(chosen_gpu);
                terminate();
                FreeLibrary(dll);
                return None;
            }

            Some(Self {
                dll,
                terminate,
                perf,
                gpu: chosen_gpu,
                gpu_name,
                vram_total_gb,
            })
        }
    }

    pub fn sample(&self) -> GpuData {
        let mut out = GpuData {
            vram_total_gb: self.vram_total_gb,
            ..GpuData::default()
        };

        unsafe {
            let mut m: *mut IAdlxGpuMetrics = ptr::null_mut();
            if ((*(*self.perf).vtbl).get_current_gpu_metrics)(self.perf, self.gpu, &mut m)
                != ADLX_OK
                || m.is_null()
            {
                return out;
            }

            let vtbl = &*(*m).vtbl;

            let mut val_f64 = 0.0f64;
            if (vtbl.gpu_usage)(m, &mut val_f64) == ADLX_OK && val_f64.is_finite() {
                out.load = Some(round1(val_f64.clamp(0.0, 100.0)));
            }
            if (vtbl.gpu_temperature)(m, &mut val_f64) == ADLX_OK
                && val_f64.is_finite()
                && val_f64 > 0.0
            {
                out.temp = Some(round1(val_f64));
            }
            if (vtbl.gpu_hotspot_temperature)(m, &mut val_f64) == ADLX_OK
                && val_f64.is_finite()
                && val_f64 > 0.0
            {
                out.hot_spot_temp = Some(round1(val_f64));
            }

            // Prefer Total Board Power (TBP) for true wall-closer GPU power; fall back to GPUPower.
            let mut tbp = 0.0f64;
            let mut core_p = 0.0f64;
            if (vtbl.gpu_total_board_power)(m, &mut tbp) == ADLX_OK && tbp.is_finite() && tbp > 0.0
            {
                out.power = Some(round1(tbp));
            } else if (vtbl.gpu_power)(m, &mut core_p) == ADLX_OK
                && core_p.is_finite()
                && core_p > 0.0
            {
                out.power = Some(round1(core_p));
            }

            let mut val_i32: c_int = 0;
            if (vtbl.gpu_clock_speed)(m, &mut val_i32) == ADLX_OK && val_i32 >= 0 {
                out.core_clock = Some(val_i32 as f64);
            }
            if (vtbl.gpu_vram_clock_speed)(m, &mut val_i32) == ADLX_OK && val_i32 >= 0 {
                out.mem_clock = Some(val_i32 as f64);
            }
            if (vtbl.gpu_fan_speed)(m, &mut val_i32) == ADLX_OK && val_i32 >= 0 {
                out.fan_rpm = Some(val_i32 as f64);
            }
            if (vtbl.gpu_vram)(m, &mut val_i32) == ADLX_OK && val_i32 >= 0 {
                out.vram_used_gb = Some(round2(val_i32 as f64 / 1024.0));
            }

            // Query IADLXGPUMetrics1 (ADLX 1.4+) for real VRAM / Memory Junction temperature.
            let iid: Vec<u16> = "IADLXGPUMetrics1\0".encode_utf16().collect();
            let mut m1_raw: *mut c_void = ptr::null_mut();
            if (vtbl.query_interface)(m, iid.as_ptr(), &mut m1_raw) == ADLX_OK && !m1_raw.is_null()
            {
                let m1 = m1_raw as *mut IAdlxGpuMetrics1;
                let mut mem_t = 0.0f64;
                if ((*(*m1).vtbl).gpu_memory_temperature)(m1, &mut mem_t) == ADLX_OK
                    && mem_t.is_finite()
                    && mem_t > 0.0
                {
                    out.mem_temp = Some(round1(mem_t));
                }
                ((*(*m1).vtbl).base.release)(m1 as *mut IAdlxGpuMetrics);
            }

            (vtbl.release)(m);
        }

        out.compute_vram_pct();
        out
    }
}

impl Drop for AdlxMonitor {
    fn drop(&mut self) {
        unsafe {
            if !self.perf.is_null() {
                ((*(*self.perf).vtbl).release)(self.perf);
            }
            if !self.gpu.is_null() {
                ((*(*self.gpu).vtbl).release)(self.gpu);
            }
            (self.terminate)();
            FreeLibrary(self.dll);
        }
    }
}
