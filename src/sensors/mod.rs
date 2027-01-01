pub mod adlx;
pub mod hwinfo;
pub mod nvml;
pub mod pawnio;
pub mod win32;

use crate::models::{CpuData, DeviceInfo, GpuData, MemData};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct HardwareSnapshot {
    pub device: DeviceInfo,
    pub cpu: CpuData,
    pub gpu: GpuData,
    pub mem: MemData,
    pub disk_busy_pct: Option<f64>,
    pub on_ac_power: bool,
    pub psu_power_w: Option<f64>,
    pub gpu_backend: &'static str,
    pub hwinfo_active: bool,
}

enum GpuBackend {
    Adlx(adlx::AdlxMonitor),
    Nvml(nvml::NvmlMonitor),
    None,
}

pub struct HardwareMonitor {
    state: Arc<RwLock<HardwareSnapshot>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl HardwareMonitor {
    pub fn start(interval_ms: u64) -> Self {
        let state = Arc::new(RwLock::new(HardwareSnapshot::default()));
        let stop = Arc::new(AtomicBool::new(false));

        let st = Arc::clone(&state);
        let flag = Arc::clone(&stop);

        // Perform one synchronous initial probe so device names & first metrics exist immediately.
        let mut backend = init_gpu_backend();
        let mut cpu_load = win32::Win32CpuLoad::new();
        let cpu_clock = win32::Win32CpuClock::new();
        let cpu_name = win32::read_cpu_name();
        let mut pawnio_cpu = pawnio::PawnIoCpu::try_init(cpu_name.as_deref());
        let storage_names = win32::read_storage_names();
        let storage_kinds = win32::read_storage_kinds(&storage_names);
        let ram_topology = win32::read_ram_topology();
        let fallback_gpu = win32::read_fallback_gpu_name();

        let gpu_name = match &backend {
            GpuBackend::Adlx(a) => Some(a.gpu_name.clone()),
            GpuBackend::Nvml(n) => Some(n.gpu_name.clone()),
            GpuBackend::None => fallback_gpu,
        };
        let backend_name = match &backend {
            GpuBackend::Adlx(_) => "ADLX",
            GpuBackend::Nvml(_) => "NVML",
            GpuBackend::None => "Fallback",
        };

        let initial_mem = win32::read_memory();
        let ram_gb = if ram_topology.total_gb > 0.0 {
            Some(ram_topology.total_gb.round() as u32)
        } else {
            initial_mem.total_gb.map(|gb| gb.round() as u32)
        };
        let ram_label = ram_gb.map(|gb| match (ram_topology.ram_type, ram_topology.speed_mts) {
            (Some(rt), Some(sp)) => format!("{gb} GB {}-{sp}", rt.as_str()),
            (Some(rt), None) => format!("{gb} GB {}", rt.as_str()),
            _ => format!("{gb} GB RAM"),
        });

        let base_device = DeviceInfo {
            cpu_name,
            gpu_name,
            ram_label,
            ram_topology,
            storage_names,
            storage_kinds,
        };

        // Prime initial snapshot
        {
            let snap = sample_once(
                &base_device,
                backend_name,
                &mut backend,
                &mut cpu_load,
                cpu_clock.as_ref(),
                &mut pawnio_cpu,
            );
            if let Ok(mut w) = st.write() {
                *w = snap;
            }
        }

        let handle = thread::Builder::new()
            .name("hw-monitor".into())
            .spawn(move || {
                let sleep = Duration::from_millis(interval_ms.max(250));
                while !flag.load(Ordering::Relaxed) {
                    thread::sleep(sleep);
                    if flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let snap = sample_once(
                        &base_device,
                        backend_name,
                        &mut backend,
                        &mut cpu_load,
                        cpu_clock.as_ref(),
                        &mut pawnio_cpu,
                    );
                    if let Ok(mut w) = st.write() {
                        *w = snap;
                    }
                }
            })
            .ok();

        Self {
            state,
            stop,
            handle,
        }
    }

    pub fn snapshot(&self) -> HardwareSnapshot {
        self.state.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for HardwareMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn init_gpu_backend() -> GpuBackend {
    // Prefer discrete vendor SDKs directly: ADLX (AMD) and NVML (NVIDIA).
    if let Some(adlx) = adlx::AdlxMonitor::try_init() {
        return GpuBackend::Adlx(adlx);
    }
    if let Some(nvml) = nvml::NvmlMonitor::try_init() {
        return GpuBackend::Nvml(nvml);
    }
    GpuBackend::None
}

fn sample_once(
    device: &DeviceInfo,
    backend_name: &'static str,
    backend: &mut GpuBackend,
    cpu_load: &mut win32::Win32CpuLoad,
    cpu_clock: Option<&win32::Win32CpuClock>,
    pawnio_cpu: &mut Option<pawnio::PawnIoCpu>,
) -> HardwareSnapshot {
    let (pawn_temp, pawn_power) = match pawnio_cpu.as_mut() {
        Some(p) => p.sample(),
        None => (None, None),
    };

    let (pdh_clock, disk_busy_pct) = match cpu_clock {
        Some(c) => c.sample(),
        None => (None, None),
    };

    let mut cpu = CpuData {
        temp: pawn_temp,
        load: cpu_load.sample(),
        clock: pdh_clock.or_else(win32::read_cpu_clock_mhz),
        power: pawn_power,
    };

    let mut mem = win32::read_memory();
    if let Some(speed) = device.ram_topology.speed_mts {
        mem.clock = Some(speed as f64);
    }

    let mut gpu = match backend {
        GpuBackend::Adlx(a) => a.sample(),
        GpuBackend::Nvml(n) => n.sample(),
        GpuBackend::None => GpuData::default(),
    };

    let mut psu_power_w = None;
    let mut hwinfo_active = false;

    if let Some(hw) = hwinfo::try_read_hwinfo() {
        hwinfo_active = true;
        if hw.cpu_temp.is_some() {
            cpu.temp = hw.cpu_temp;
        }
        if hw.cpu_power.is_some() {
            cpu.power = hw.cpu_power;
        }
        if hw.psu_power.is_some() {
            psu_power_w = hw.psu_power;
        }
        if hw.ram_clock.is_some() {
            mem.clock = hw.ram_clock;
        }
        if hw.ram_power.is_some() {
            mem.power = hw.ram_power;
        }
        // Enrich GPU with HWiNFO fields (e.g. VRAM junction temp or fallback GPU metrics)
        if gpu.temp.is_none() {
            gpu.temp = hw.gpu_temp;
        }
        if gpu.hot_spot_temp.is_none() {
            gpu.hot_spot_temp = hw.gpu_hotspot;
        }
        if gpu.mem_temp.is_none() {
            gpu.mem_temp = hw.gpu_mem_temp;
        }
        if gpu.power.is_none() {
            gpu.power = hw.gpu_power;
        }
        if gpu.load.is_none() {
            gpu.load = hw.gpu_load;
        }
        if gpu.core_clock.is_none() {
            gpu.core_clock = hw.gpu_core_clock;
        }
        if gpu.mem_clock.is_none() {
            gpu.mem_clock = hw.gpu_mem_clock;
        }
        if gpu.fan_rpm.is_none() {
            gpu.fan_rpm = hw.gpu_fan_rpm;
        }
        gpu.compute_vram_pct();
    }

    HardwareSnapshot {
        device: device.clone(),
        cpu,
        gpu,
        mem,
        disk_busy_pct,
        on_ac_power: win32::is_on_ac_power(),
        psu_power_w,
        gpu_backend: backend_name,
        hwinfo_active,
    }
}
