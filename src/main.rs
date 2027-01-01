#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod energy;
mod models;
mod power;
mod rtss;
mod sensors;
mod server;
mod tray;

use crate::energy::EnergyTracker;
use crate::models::{load_user_settings, AppConfig, RtssOsdStyle};
use crate::power::PowerAggregator;
use crate::rtss::{OsdConfig, RtssOsdWriter, RtssReader};
use crate::sensors::HardwareMonitor;
use crate::server::{is_startup_task_enabled, ServerHandles, SharedApp};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows_sys::Win32::System::Threading::CreateMutexW;

struct InstanceGuard(HANDLE);
impl Drop for InstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

fn acquire_single_instance() -> Option<InstanceGuard> {
    unsafe {
        let name: Vec<u16> = "Local\\LegaxyyFPS_Rust_SingleInstance\0"
            .encode_utf16()
            .collect();
        let h = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if h.is_null() {
            return None;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(h);
            return None;
        }
        Some(InstanceGuard(h))
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let once_mode = args.iter().any(|a| a == "--once");
    let no_tray = args.iter().any(|a| a == "--no-tray");
    let open_dashboard = args.iter().any(|a| a == "--open");

    let cfg = AppConfig::load();
    let settings = load_user_settings(&cfg);

    // Quick CLI diagnostic mode: sample once and print JSON telemetry.
    if once_mode {
        let hw = Arc::new(HardwareMonitor::start(250));
        // Wait for one full polling tick so Win32 CPU load delta has a live sample.
        std::thread::sleep(Duration::from_millis(450));
        let fps = Arc::new(RtssReader::start(cfg.fps_update_interval_ms));
        std::thread::sleep(Duration::from_millis(150));
        let power = Arc::new(PowerAggregator::new(&settings.device_type));
        let snap = hw.snapshot();
        let pwr = power.compute(&snap);
        let out = serde_json::json!({
            "gpuBackend": snap.gpu_backend,
            "hwinfoActive": snap.hwinfo_active,
            "device": snap.device,
            "cpu": snap.cpu,
            "mem": snap.mem,
            "gpu": snap.gpu,
            "fps": fps.snapshot(),
            "power": pwr,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into())
        );
        return;
    }

    let _guard = match acquire_single_instance() {
        Some(g) => g,
        None => {
            // Already running: open the existing instance's dashboard app window and exit.
            tray::open_dashboard_app_window(&format!("http://127.0.0.1:{}", cfg.http_port));
            return;
        }
    };

    let hw = Arc::new(HardwareMonitor::start(cfg.hardware_update_interval_ms));
    let rtss_reader = Arc::new(RtssReader::start(cfg.fps_update_interval_ms));
    let power = Arc::new(PowerAggregator::new(&settings.device_type));
    let energy = Arc::new(EnergyTracker::start(
        Arc::clone(&hw),
        Arc::clone(&power),
        settings.billing_cycle_start_day,
    ));
    let rtss_writer = Arc::new(RtssOsdWriter::start(
        Arc::clone(&hw),
        Arc::clone(&rtss_reader),
        Arc::clone(&power),
        Arc::clone(&energy),
        OsdConfig {
            enabled: settings.rtss_osd_enabled,
            style: RtssOsdStyle::parse(&settings.rtss_style),
            tariff_per_kwh: settings.pln_rate,
            hours_per_day: settings.pln_hours,
            days_per_month: settings.pln_days,
            options: settings.osd.clone(),
        },
    ));

    let startup = is_startup_task_enabled();
    let app = Arc::new(SharedApp {
        cfg,
        hw,
        rtss_reader,
        power,
        energy,
        rtss_writer,
        settings: Mutex::new(settings),
        startup_enabled: AtomicBool::new(startup),
        ws_clients_count: AtomicUsize::new(0),
    });

    let mut servers = ServerHandles::start(Arc::clone(&app));

    let open_on_start = open_dashboard
        || app
            .settings
            .lock()
            .map(|s| s.mode.eq_ignore_ascii_case("Streamer"))
            .unwrap_or(false);

    if open_on_start && !no_tray {
        tray::open_dashboard_app_window(&app.dashboard_url());
    }

    if no_tray {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    } else {
        tray::run_tray_loop(Arc::clone(&app));
    }

    // Clean shutdown: flush final energy_log.json, stop servers, clear RTSS OSD.
    app.energy.flush();
    servers.stop();
    rtss::clear_osd();
}
