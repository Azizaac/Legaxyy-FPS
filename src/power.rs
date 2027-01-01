use crate::models::{round1, PowerBreakdown, PowerData, RamTopology, RamType, StorageKind};
use crate::sensors::{win32, HardwareSnapshot};
use serde::Deserialize;
use std::sync::RwLock;

const EMBEDDED_POWER_DB: &str = include_str!("../assets/hardware_power.json");

#[derive(Debug, Deserialize)]
struct DbEntry {
    #[serde(rename = "match")]
    pattern: String,
    tdp: f64,
    #[serde(rename = "maxW", default)]
    max_w: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PowerDefaults {
    cpu_idle_frac: f64,
    gpu_idle_frac: f64,
    cpu_fallback_tdp_w: f64,
    gpu_fallback_tdp_w: f64,
    cpu_fallback_tdp_laptop_w: f64,
    gpu_fallback_tdp_laptop_w: f64,
    ram_per_gb_w: f64,
    ssd_nvme_w: f64,
    ssd_sata_w: f64,
    hdd_w: f64,
    storage_unknown_w: f64,
    platform_desktop_w: f64,
    platform_laptop_w: f64,
    other_desktop_w: f64,
    other_laptop_w: f64,
    display_laptop_w: f64,
    psu_efficiency_desktop: f64,
    psu_efficiency_laptop: f64,
}

impl Default for PowerDefaults {
    fn default() -> Self {
        Self {
            cpu_idle_frac: 0.22,
            gpu_idle_frac: 0.15,
            cpu_fallback_tdp_w: 65.0,
            gpu_fallback_tdp_w: 120.0,
            cpu_fallback_tdp_laptop_w: 28.0,
            gpu_fallback_tdp_laptop_w: 15.0,
            ram_per_gb_w: 0.25,
            ssd_nvme_w: 5.0,
            ssd_sata_w: 2.5,
            hdd_w: 7.0,
            storage_unknown_w: 4.0,
            platform_desktop_w: 18.0,
            platform_laptop_w: 4.5,
            other_desktop_w: 7.0,
            other_laptop_w: 2.0,
            display_laptop_w: 5.0,
            psu_efficiency_desktop: 0.88,
            psu_efficiency_laptop: 0.87,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct PowerDb {
    #[serde(default)]
    defaults: PowerDefaults,
    #[serde(default)]
    cpus: Vec<DbEntry>,
    #[serde(default)]
    gpus: Vec<DbEntry>,
}

pub struct PowerAggregator {
    defaults: PowerDefaults,
    cpu_index: Vec<(String, f64, f64)>,
    gpu_index: Vec<(String, f64, f64)>,
    device_override: RwLock<String>,
    detected_laptop: bool,
    ema_total: RwLock<Option<f64>>,
}

impl PowerAggregator {
    pub fn new(device_type: &str) -> Self {
        let db = load_db();
        Self {
            cpu_index: build_index(&db.cpus),
            gpu_index: build_index(&db.gpus),
            defaults: db.defaults,
            device_override: RwLock::new(normalize_device_type(device_type)),
            detected_laptop: win32::detect_is_laptop(),
            ema_total: RwLock::new(None),
        }
    }

    pub fn set_device_type(&self, device_type: &str) {
        if let Ok(mut w) = self.device_override.write() {
            *w = normalize_device_type(device_type);
        }
        if let Ok(mut ema) = self.ema_total.write() {
            *ema = None;
        }
    }

    fn is_laptop(&self) -> bool {
        let ov = self
            .device_override
            .read()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "Auto".into());
        if ov.eq_ignore_ascii_case("Laptop") {
            true
        } else if ov.eq_ignore_ascii_case("Desktop") {
            false
        } else {
            self.detected_laptop
        }
    }

    pub fn compute(&self, hw: &HardwareSnapshot) -> PowerData {
        // Priority 1: Direct PSU hardware sensor (e.g. via HWiNFO shared memory)
        if let Some(psu_w) = hw.psu_power_w.filter(|&w| w > 0.0) {
            return PowerData {
                total_w: Some(round1(psu_w)),
                is_estimate: false,
                source: "psu",
                cpu_measured: hw.cpu.power.is_some(),
                gpu_measured: hw.gpu.power.is_some(),
                breakdown: None,
            };
        }

        let laptop = self.is_laptop();
        let cpu_fallback = if laptop {
            self.defaults.cpu_fallback_tdp_laptop_w
        } else {
            self.defaults.cpu_fallback_tdp_w
        };
        let gpu_fallback = if laptop {
            self.defaults.gpu_fallback_tdp_laptop_w
        } else {
            self.defaults.gpu_fallback_tdp_w
        };

        let cpu_load_frac = (hw.cpu.load.unwrap_or(0.0) / 100.0).clamp(0.0, 1.0);
        let gpu_load_frac = (hw.gpu.load.unwrap_or(0.0) / 100.0).clamp(0.0, 1.0);
        let mem_load_frac = (hw.mem.load.unwrap_or(40.0) / 100.0).clamp(0.0, 1.0);
        let disk_load_frac = (hw.disk_busy_pct.unwrap_or(5.0) / 100.0).clamp(0.0, 1.0);

        let (cpu_w, cpu_measured) = match hw.cpu.power.filter(|&w| w > 0.0) {
            Some(w) => (w, true),
            None => {
                let (tdp, max_w) = lookup(&self.cpu_index, hw.device.cpu_name.as_deref(), cpu_fallback);
                let idle_w = tdp * self.defaults.cpu_idle_frac;
                // Modern CPUs boost sharply at partial load and reach PPT/PL2 (max_w) under sustained load.
                let curved = cpu_load_frac.powf(0.85);
                let w = idle_w + (max_w - idle_w).max(0.0) * curved;
                (w, false)
            }
        };

        let (gpu_w, gpu_measured) = match hw.gpu.power.filter(|&w| w > 0.0) {
            Some(w) => (w, true),
            None => {
                let (tdp, max_w) = lookup(&self.gpu_index, hw.device.gpu_name.as_deref(), gpu_fallback);
                let idle_w = tdp * self.defaults.gpu_idle_frac;
                let w = idle_w + (max_w - idle_w).max(0.0) * gpu_load_frac;
                (w, false)
            }
        };

        // RAM power: prefer direct HWiNFO DRAM/PMIC sensor, else SMBIOS DIMM/DDR-aware dynamic model.
        let ram_w = match hw.mem.power.filter(|&w| w > 0.0) {
            Some(w) => w,
            None => estimate_ram_w(
                &hw.device.ram_topology,
                hw.mem.total_gb.unwrap_or(0.0),
                cpu_load_frac,
                mem_load_frac,
                laptop,
            ),
        };

        let storage_w = estimate_storage_w(
            &hw.device.storage_kinds,
            &hw.device.storage_names,
            disk_load_frac,
            laptop,
        );

        // Motherboard chipset + CPU VRM conversion loss (~9% desktop / ~8% laptop of CPU package draw).
        let platform_w = if laptop {
            self.defaults.platform_laptop_w + cpu_w * 0.08
        } else {
            self.defaults.platform_desktop_w + cpu_w * 0.09
        };

        let display_w = if laptop {
            self.defaults.display_laptop_w
        } else {
            0.0
        };

        // Case fans, CPU cooler/pump, RGB & USB peripherals scale modestly with system load.
        let thermal_load = (cpu_load_frac * 0.55 + gpu_load_frac * 0.45).clamp(0.0, 1.0);
        let other_w = if laptop {
            self.defaults.other_laptop_w + 1.5 * thermal_load
        } else {
            self.defaults.other_desktop_w + 5.0 * thermal_load
        };

        let dc_total = cpu_w + gpu_w + ram_w + storage_w + platform_w + display_w + other_w;

        // Convert DC component draw to AC wall draw (what the PLN meter actually bills).
        let psu_loss_w = if !laptop || hw.on_ac_power {
            let eff = psu_efficiency(
                dc_total,
                laptop,
                self.defaults.psu_efficiency_desktop,
                self.defaults.psu_efficiency_laptop,
            );
            dc_total * (1.0 / eff - 1.0)
        } else {
            0.0
        };

        let raw_total = dc_total + psu_loss_w;

        // Light EMA smoothing prevents single-frame GPU power spikes from jittering the HUD.
        let smoothed = if let Ok(mut guard) = self.ema_total.write() {
            let next = match *guard {
                Some(prev) => prev * 0.35 + raw_total * 0.65,
                None => raw_total,
            };
            *guard = Some(next);
            next
        } else {
            raw_total
        };

        let source = match (cpu_measured, gpu_measured) {
            (true, true) => "measured_components",
            (true, false) | (false, true) => "hybrid",
            (false, false) => "estimated",
        };

        PowerData {
            total_w: Some(round1(smoothed)),
            is_estimate: !(cpu_measured && gpu_measured),
            source,
            cpu_measured,
            gpu_measured,
            breakdown: Some(PowerBreakdown {
                cpu_w: round1(cpu_w),
                gpu_w: round1(gpu_w),
                ram_w: round1(ram_w),
                storage_w: round1(storage_w),
                platform_w: round1(platform_w),
                display_w: round1(display_w),
                other_w: round1(other_w),
                psu_loss_w: round1(psu_loss_w),
            }),
        }
    }
}

/// Estimates real-world DRAM power using physical DIMM count, DDR generation, speed,
/// voltage, rank density, and live CPU/memory activity.
fn estimate_ram_w(
    topo: &RamTopology,
    os_total_gb: f64,
    cpu_load_frac: f64,
    mem_load_frac: f64,
    laptop: bool,
) -> f64 {
    let total_gb = if topo.total_gb > 0.0 {
        topo.total_gb
    } else {
        os_total_gb
    };
    if total_gb <= 0.0 && topo.dimm_count == 0 {
        return 0.0;
    }

    let dimms = if topo.dimm_count > 0 {
        topo.dimm_count as f64
    } else if total_gb <= 8.5 {
        1.0
    } else if total_gb <= 34.0 {
        2.0
    } else {
        (total_gb / 16.0).ceil().clamp(2.0, 4.0)
    };

    let gb_per_dimm = (total_gb / dimms).max(4.0);
    let ram_type = topo.ram_type.unwrap_or(RamType::Unknown);

    // Per-DIMM (idle_w, active_delta_w) grounded in JEDEC / Micron / SK Hynix datasheets
    // and desktop DDR4/DDR5 PMIC measurements.
    let (idle_per_dimm, active_per_dimm, base_speed, nominal_mv) = match ram_type {
        RamType::Ddr5 => (1.8, 2.7, 4800.0, 1100.0),
        RamType::Ddr4 => (1.3, 2.3, 2666.0, 1200.0),
        RamType::Ddr3 => (1.8, 2.7, 1600.0, 1500.0),
        RamType::LpDdr5 => (0.45, 1.35, 5500.0, 1050.0),
        RamType::LpDdr4 => (0.55, 1.55, 3733.0, 1100.0),
        RamType::Unknown => {
            if laptop || topo.is_sodimm {
                (1.1, 1.8, 3200.0, 1200.0)
            } else {
                (1.5, 2.4, 3200.0, 1200.0)
            }
        }
    };

    let speed_scale = match topo.speed_mts {
        Some(sp) if sp as f64 > base_speed => {
            1.0 + (((sp as f64 - base_speed) / base_speed) * 0.30).min(0.25)
        }
        _ => 1.0,
    };

    let volt_scale = match topo.voltage_mv {
        Some(mv) if mv as f64 > nominal_mv * 1.03 => {
            let r = (mv as f64 / nominal_mv).clamp(1.0, 1.28);
            (r * r).min(1.35)
        }
        _ => 1.0,
    };

    // High-capacity (>=24 GB/DIMM) sticks are typically dual-rank and draw ~18% more.
    let rank_scale = if gb_per_dimm >= 24.0 {
        1.18
    } else if gb_per_dimm <= 4.5 {
        0.85
    } else {
        1.0
    };

    // Memory bus traffic tracks CPU workload more strongly than static OS allocation.
    let activity = (cpu_load_frac * 0.70 + mem_load_frac * 0.30).clamp(0.0, 1.0);
    let per_dimm = (idle_per_dimm + active_per_dimm * activity) * speed_scale * volt_scale * rank_scale;
    dimms * per_dimm
}

fn estimate_storage_w(
    kinds: &[StorageKind],
    fallback_names: &[String],
    disk_load_frac: f64,
    laptop: bool,
) -> f64 {
    let resolved: Vec<StorageKind> = if !kinds.is_empty() {
        kinds.to_vec()
    } else if !fallback_names.is_empty() {
        fallback_names
            .iter()
            .map(|sname| {
                let n = sname.to_ascii_uppercase();
                if n.contains("NVME") {
                    StorageKind::NvmeSsd
                } else if n.contains("SSD") || n.contains("M.2") {
                    StorageKind::SataSsd
                } else if n.contains("HDD")
                    || n.contains("HARD")
                    || n.contains("7200")
                    || n.contains("5400")
                {
                    StorageKind::Hdd
                } else {
                    StorageKind::UsbOrUnknown
                }
            })
            .collect()
    } else {
        vec![StorageKind::NvmeSsd]
    };

    let n = resolved.len().max(1) as f64;
    // Spread total disk activity realistically across drives (usually 1 drive is busy at a time).
    let active_share = (disk_load_frac / n.sqrt()).clamp(0.0, 1.0);

    let mut total = 0.0;
    for kind in resolved {
        let (idle_w, active_delta_w) = match kind {
            StorageKind::NvmeSsd => (1.0, 4.2),
            StorageKind::SataSsd => (0.6, 2.2),
            StorageKind::Hdd => {
                if laptop {
                    (1.2, 1.8)
                } else {
                    (4.5, 3.0)
                }
            }
            StorageKind::UsbOrUnknown => (1.5, 2.0),
        };
        total += idle_w + active_delta_w * active_share;
    }
    total
}

/// Typical 80+ Bronze/Gold desktop PSU & laptop AC adapter efficiency curve.
fn psu_efficiency(dc_w: f64, laptop: bool, desktop_nom: f64, laptop_nom: f64) -> f64 {
    if laptop {
        return laptop_nom.clamp(0.78, 0.94);
    }
    let peak = desktop_nom.clamp(0.80, 0.94);
    let low = (peak - 0.05).max(0.78);
    if dc_w < 80.0 {
        low
    } else if dc_w < 180.0 {
        low + (peak - low) * ((dc_w - 80.0) / 100.0)
    } else if dc_w <= 480.0 {
        peak
    } else {
        (peak - 0.02 * ((dc_w - 480.0) / 250.0).min(1.0)).max(low)
    }
}

fn normalize_device_type(s: &str) -> String {
    let t = s.trim();
    if t.eq_ignore_ascii_case("Laptop") {
        "Laptop".into()
    } else if t.eq_ignore_ascii_case("Desktop") {
        "Desktop".into()
    } else {
        "Auto".into()
    }
}

fn load_db() -> PowerDb {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let ext = dir.join("hardware_power.json");
            if let Ok(raw) = std::fs::read_to_string(ext) {
                if let Ok(db) = serde_json::from_str::<PowerDb>(&raw) {
                    return db;
                }
            }
        }
    }
    serde_json::from_str(EMBEDDED_POWER_DB).unwrap_or_default()
}

fn build_index(entries: &[DbEntry]) -> Vec<(String, f64, f64)> {
    let mut out: Vec<(String, f64, f64)> = entries
        .iter()
        .map(|e| (normalize(&e.pattern), e.tdp, e.max_w.unwrap_or(e.tdp)))
        .filter(|(p, t, m)| !p.is_empty() && *t > 0.0 && *m > 0.0)
        .collect();
    // Longest normalized pattern wins (e.g. "RTX 4070 Ti Super" beats "RTX 4070").
    out.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    out
}

fn lookup(index: &[(String, f64, f64)], name: Option<&str>, fallback: f64) -> (f64, f64) {
    let Some(name) = name else {
        return (fallback, fallback);
    };
    let n = normalize(name);
    if n.is_empty() {
        return (fallback, fallback);
    }
    for (pattern, tdp, max_w) in index {
        if n.contains(pattern.as_str()) {
            return (*tdp, *max_w);
        }
    }
    (fallback, fallback)
}

const VENDOR_WORDS: &[&str] = &[
    "INTEL",
    "AMD",
    "NVIDIA",
    "GEFORCE",
    "RADEON",
    "CORE",
    "RYZEN",
    "PROCESSOR",
    "GRAPHICS",
    "CPU",
    "GPU",
    "APU",
    "WITH",
    "SERIES",
];

fn normalize(s: &str) -> String {
    let mut u = s
        .to_ascii_uppercase()
        .replace("(R)", "")
        .replace("(TM)", "")
        .replace("(C)", "")
        .replace('@', " ");
    for w in VENDOR_WORDS {
        u = u.replace(w, " ");
    }
    u.chars()
        .filter(|c| !matches!(c, ' ' | '_' | '/' | '-' | '\t'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{CpuData, DeviceInfo, GpuData, MemData};

    #[test]
    fn matches_modern_cpu_and_gpu_in_db() {
        let agg = PowerAggregator::new("Desktop");
        assert_eq!(
            lookup(&agg.cpu_index, Some("AMD Ryzen 5 7500F 6-Core Processor"), 999.0),
            (65.0, 88.0)
        );
        assert_eq!(
            lookup(&agg.cpu_index, Some("Intel(R) Core(TM) i7-14700HX"), 999.0),
            (55.0, 110.0)
        );
        assert_eq!(
            lookup(&agg.cpu_index, Some("Intel(R) Core(TM) Ultra 7 265K"), 999.0),
            (125.0, 195.0)
        );
        assert_eq!(
            lookup(&agg.gpu_index, Some("AMD Radeon RX 9070 XT"), 999.0),
            (304.0, 304.0)
        );
        assert_eq!(
            lookup(&agg.gpu_index, Some("NVIDIA GeForce RTX 5070 Ti Laptop GPU"), 999.0),
            (115.0, 115.0)
        );
    }

    #[test]
    fn ram_power_scales_with_dimm_count_ddr_gen_and_load() {
        let ddr5_2x16 = RamTopology {
            dimm_count: 2,
            total_gb: 32.0,
            speed_mts: Some(6000),
            voltage_mv: Some(1100),
            ram_type: Some(RamType::Ddr5),
            is_sodimm: false,
        };
        let idle = estimate_ram_w(&ddr5_2x16, 32.0, 0.05, 0.25, false);
        let gaming = estimate_ram_w(&ddr5_2x16, 32.0, 0.85, 0.65, false);
        assert!((3.5..=5.5).contains(&idle), "idle={idle}");
        assert!((7.0..=10.5).contains(&gaming), "gaming={gaming}");
        assert!(gaming > idle);

        // 2x32GB (64GB) should NOT double power like linear GB formula did
        let ddr5_2x32 = RamTopology {
            total_gb: 64.0,
            ..ddr5_2x16
        };
        let gaming_64 = estimate_ram_w(&ddr5_2x32, 64.0, 0.85, 0.65, false);
        assert!((8.5..=12.5).contains(&gaming_64), "gaming_64={gaming_64}");
    }

    #[test]
    fn hybrid_measured_gpu_and_estimated_cpu_breakdown_with_psu_loss() {
        let agg = PowerAggregator::new("Desktop");
        let snap = HardwareSnapshot {
            device: DeviceInfo {
                cpu_name: Some("AMD Ryzen 5 7500F 6-Core Processor".into()),
                gpu_name: Some("AMD Radeon RX 9070 XT".into()),
                ram_label: Some("32 GB DDR5-6000".into()),
                ram_topology: RamTopology {
                    dimm_count: 2,
                    total_gb: 32.0,
                    speed_mts: Some(6000),
                    voltage_mv: Some(1100),
                    ram_type: Some(RamType::Ddr5),
                    is_sodimm: false,
                },
                storage_names: vec!["NVMe Samsung 990 PRO".into()],
                storage_kinds: vec![StorageKind::NvmeSsd],
            },
            cpu: CpuData {
                load: Some(50.0),
                ..CpuData::default()
            },
            gpu: GpuData {
                power: Some(210.0),
                load: Some(85.0),
                ..GpuData::default()
            },
            mem: MemData {
                total_gb: Some(32.0),
                load: Some(60.0),
                ..MemData::default()
            },
            disk_busy_pct: Some(10.0),
            on_ac_power: true,
            psu_power_w: None,
            gpu_backend: "ADLX",
            hwinfo_active: false,
        };

        let p = agg.compute(&snap);
        assert_eq!(p.source, "hybrid");
        assert!(p.is_estimate);
        assert!(p.gpu_measured);
        assert!(!p.cpu_measured);
        let bd = p.breakdown.expect("breakdown");
        assert_eq!(bd.gpu_w, 210.0);
        assert!(bd.ram_w >= 5.0 && bd.ram_w <= 9.0, "ram_w={}", bd.ram_w);
        assert!(bd.storage_w >= 1.0 && bd.storage_w <= 3.0, "storage_w={}", bd.storage_w);
        assert!(bd.psu_loss_w > 30.0, "psu_loss_w={}", bd.psu_loss_w);
        assert!(p.total_w.unwrap() > 330.0);
    }

    #[test]
    fn psu_sensor_overrides_estimation() {
        let agg = PowerAggregator::new("Desktop");
        let snap = HardwareSnapshot {
            psu_power_w: Some(342.4),
            ..HardwareSnapshot::default()
        };
        let p = agg.compute(&snap);
        assert_eq!(p.source, "psu");
        assert!(!p.is_estimate);
        assert_eq!(p.total_w, Some(342.4));
    }
}
