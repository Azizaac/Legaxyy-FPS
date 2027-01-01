use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RamType {
    Unknown,
    Ddr3,
    Ddr4,
    Ddr5,
    LpDdr4,
    LpDdr5,
}

impl RamType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ddr3 => "DDR3",
            Self::Ddr4 => "DDR4",
            Self::Ddr5 => "DDR5",
            Self::LpDdr4 => "LPDDR4",
            Self::LpDdr5 => "LPDDR5",
            Self::Unknown => "RAM",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RamTopology {
    pub dimm_count: u32,
    pub total_gb: f64,
    pub speed_mts: Option<u32>,
    pub voltage_mv: Option<u32>,
    pub ram_type: Option<RamType>,
    pub is_sodimm: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageKind {
    NvmeSsd,
    SataSsd,
    Hdd,
    UsbOrUnknown,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub cpu_name: Option<String>,
    pub gpu_name: Option<String>,
    pub ram_label: Option<String>,
    #[serde(skip)]
    pub ram_topology: RamTopology,
    #[serde(skip)]
    pub storage_names: Vec<String>,
    #[serde(skip)]
    pub storage_kinds: Vec<StorageKind>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuData {
    pub temp: Option<f64>,
    pub load: Option<f64>,
    pub clock: Option<f64>,
    pub power: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemData {
    pub load: Option<f64>,
    pub used_gb: Option<f64>,
    pub total_gb: Option<f64>,
    pub clock: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuData {
    pub temp: Option<f64>,
    pub hot_spot_temp: Option<f64>,
    pub mem_temp: Option<f64>,
    pub load: Option<f64>,
    pub core_clock: Option<f64>,
    pub mem_clock: Option<f64>,
    pub fan_rpm: Option<f64>,
    pub vram_used_gb: Option<f64>,
    pub vram_total_gb: Option<f64>,
    pub vram_pct: Option<f64>,
    pub power: Option<f64>,
}

impl GpuData {
    pub fn compute_vram_pct(&mut self) {
        self.vram_pct = match (self.vram_used_gb, self.vram_total_gb) {
            (Some(u), Some(t)) if t > 0.0 => Some(round1(u / t * 100.0)),
            _ => None,
        };
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FpsData {
    pub current: Option<f64>,
    pub low1pct: Option<f64>,
    pub low01pct: Option<f64>,
    pub frametime_ms: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PowerBreakdown {
    pub cpu_w: f64,
    pub gpu_w: f64,
    pub ram_w: f64,
    pub storage_w: f64,
    pub platform_w: f64,
    pub display_w: f64,
    pub other_w: f64,
    pub psu_loss_w: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PowerData {
    pub total_w: Option<f64>,
    pub is_estimate: bool,
    pub source: &'static str,
    pub cpu_measured: bool,
    pub gpu_measured: bool,
    pub breakdown: Option<PowerBreakdown>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PowerPayload {
    pub total_w: Option<f64>,
    pub is_estimate: bool,
    pub source: &'static str,
    pub today_kwh: f64,
    pub month_kwh: f64,
    pub breakdown: Option<PowerBreakdown>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetryPayload {
    pub device: DeviceInfo,
    pub cpu: CpuData,
    pub mem: MemData,
    pub gpu: GpuData,
    pub fps: FpsData,
    pub power: PowerPayload,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtssOsdStyle {
    HorizontalBar,
    StackedBlock,
    FullAllInOne,
    VerticalList,
    Minimal,
}

impl RtssOsdStyle {
    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "HorizontalBar" => Self::HorizontalBar,
            "StackedBlock" => Self::StackedBlock,
            "VerticalList" => Self::VerticalList,
            "Minimal" => Self::Minimal,
            _ => Self::FullAllInOne,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::HorizontalBar => "HorizontalBar",
            Self::StackedBlock => "StackedBlock",
            Self::FullAllInOne => "FullAllInOne",
            Self::VerticalList => "VerticalList",
            Self::Minimal => "Minimal",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OsdOptions {
    pub position: String,
    pub pos_x: i32,
    pub pos_y: i32,
    pub font_size: u16,
    pub show_bg: bool,
    pub show_hw_names: bool,
    pub show_cpu: bool,
    pub show_cpu_clock: bool,
    pub show_cpu_power: bool,
    pub show_gpu: bool,
    pub show_gpu_hotspot: bool,
    pub show_gpu_clock: bool,
    pub show_gpu_power: bool,
    pub show_gpu_fan: bool,
    pub show_vram: bool,
    pub show_ram: bool,
    pub show_fps: bool,
    pub show_low1: bool,
    pub show_low01: bool,
    pub show_total_power: bool,
    pub show_pln: bool,
}

impl Default for OsdOptions {
    fn default() -> Self {
        Self {
            position: "default".into(),
            pos_x: 10,
            pos_y: 10,
            font_size: 100,
            show_bg: false,
            show_hw_names: true,
            show_cpu: true,
            show_cpu_clock: true,
            show_cpu_power: true,
            show_gpu: true,
            show_gpu_hotspot: true,
            show_gpu_clock: true,
            show_gpu_power: true,
            show_gpu_fan: false,
            show_vram: true,
            show_ram: true,
            show_fps: true,
            show_low1: true,
            show_low01: false,
            show_total_power: true,
            show_pln: true,
        }
    }
}

impl OsdOptions {
    pub fn sanitized(mut self) -> Self {
        self.font_size = self.font_size.clamp(60, 220);
        self.pos_x = self.pos_x.clamp(-4096, 4096);
        self.pos_y = self.pos_y.clamp(-4096, 4096);
        let valid_pos = matches!(
            self.position.as_str(),
            "default"
                | "top_left"
                | "top_center"
                | "top_right"
                | "mid_left"
                | "center"
                | "mid_right"
                | "bottom_left"
                | "bottom_center"
                | "bottom_right"
                | "custom"
        );
        if !valid_pos {
            self.position = "default".into();
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct UserSettings {
    pub mode: String,
    pub rtss_osd_enabled: bool,
    pub rtss_style: String,
    pub pln_rate: f64,
    pub pln_hours: i32,
    pub pln_days: i32,
    pub pln_tier: String,
    pub pln_label: String,
    pub billing_cycle_start_day: u32,
    pub device_type: String,
    pub osd: OsdOptions,
}

impl Default for UserSettings {
    fn default() -> Self {
        Self {
            mode: "Streamer".into(),
            rtss_osd_enabled: true,
            rtss_style: "FullAllInOne".into(),
            pln_rate: 1352.0,
            pln_hours: 8,
            pln_days: 30,
            pln_tier: "900_nonsubsidi".into(),
            pln_label: "900 VA".into(),
            billing_cycle_start_day: 1,
            device_type: "Auto".into(),
            osd: OsdOptions::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ElectricityConfig {
    pub tariff_per_kwh: f64,
    pub hours_per_day: i32,
    pub days_per_month: i32,
    pub tariff_type: String,
    pub label: String,
}

impl Default for ElectricityConfig {
    fn default() -> Self {
        Self {
            tariff_per_kwh: 1352.0,
            hours_per_day: 8,
            days_per_month: 30,
            tariff_type: "900_nonsubsidi".into(),
            label: "900 VA (R-1)".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppConfig {
    pub web_socket_port: u16,
    pub http_port: u16,
    pub ws_bind_address: String,
    pub hardware_update_interval_ms: u64,
    pub fps_update_interval_ms: u64,
    pub broadcast_interval_ms: u64,
    pub electricity: ElectricityConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            web_socket_port: 8765,
            http_port: 8766,
            ws_bind_address: "127.0.0.1".into(),
            hardware_update_interval_ms: 1000,
            fps_update_interval_ms: 300,
            broadcast_interval_ms: 500,
            electricity: ElectricityConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn load() -> Self {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let p = dir.join("appsettings.json");
                if let Ok(raw) = std::fs::read_to_string(p) {
                    if let Ok(cfg) = serde_json::from_str::<AppConfig>(&raw) {
                        return cfg;
                    }
                }
            }
        }
        Self::default()
    }
}

pub fn app_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("LegaxyyFPS");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn load_user_settings(cfg: &AppConfig) -> UserSettings {
    let path = app_data_dir().join("user_settings.json");
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(mut s) = serde_json::from_str::<UserSettings>(&raw) {
            s.billing_cycle_start_day = s.billing_cycle_start_day.clamp(1, 28);
            s.osd = s.osd.sanitized();
            return s;
        }
    }
    UserSettings {
        pln_rate: cfg.electricity.tariff_per_kwh,
        pln_hours: cfg.electricity.hours_per_day,
        pln_days: cfg.electricity.days_per_month,
        pln_tier: cfg.electricity.tariff_type.clone(),
        pln_label: cfg.electricity.label.clone(),
        ..UserSettings::default()
    }
}

pub fn save_user_settings(settings: &UserSettings) {
    let path = app_data_dir().join("user_settings.json");
    if let Ok(json) = serde_json::to_string_pretty(settings) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

#[inline]
pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[inline]
pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[inline]
pub fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}
