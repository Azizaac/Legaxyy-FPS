use crate::models::{round1, PowerBreakdown, PowerData};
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
            platform_desktop_w: 25.0,
            platform_laptop_w: 6.0,
            other_desktop_w: 10.0,
            other_laptop_w: 2.5,
            display_laptop_w: 5.0,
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

        let ram_w = hw.mem.total_gb.unwrap_or(0.0) * self.defaults.ram_per_gb_w;

        let mut storage_w = 0.0;
        for sname in &hw.device.storage_names {
            let n = sname.to_ascii_uppercase();
            if n.contains("NVME") {
                storage_w += self.defaults.ssd_nvme_w;
            } else if n.contains("SSD") || n.contains("M.2") {
                storage_w += self.defaults.ssd_sata_w;
            } else if n.contains("HDD")
                || n.contains("HARD")
                || n.contains("7200")
                || n.contains("5400")
            {
                storage_w += self.defaults.hdd_w;
            } else {
                storage_w += self.defaults.storage_unknown_w;
            }
        }
        if hw.device.storage_names.is_empty() {
            storage_w = self.defaults.ssd_nvme_w;
        }

        let platform_w = if laptop {
            self.defaults.platform_laptop_w
        } else {
            self.defaults.platform_desktop_w
        };
        let display_w = if laptop {
            self.defaults.display_laptop_w
        } else {
            0.0
        };
        let other_w = if laptop {
            self.defaults.other_laptop_w
        } else {
            self.defaults.other_desktop_w
        };

        let raw_total = cpu_w + gpu_w + ram_w + storage_w + platform_w + display_w + other_w;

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
            }),
        }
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
    fn hybrid_measured_gpu_and_estimated_cpu_breakdown() {
        let agg = PowerAggregator::new("Desktop");
        let snap = HardwareSnapshot {
            device: DeviceInfo {
                cpu_name: Some("AMD Ryzen 5 7500F 6-Core Processor".into()),
                gpu_name: Some("AMD Radeon RX 9070 XT".into()),
                ram_label: Some("32 GB RAM".into()),
                storage_names: vec!["NVMe Samsung 990 PRO".into()],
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
                ..MemData::default()
            },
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
        assert_eq!(bd.ram_w, 8.0);
        assert_eq!(bd.storage_w, 5.0);
        assert!(p.total_w.unwrap() > 280.0);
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
