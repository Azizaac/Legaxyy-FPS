//! Optional HWiNFO64 Shared Memory (`Global\HWiNFO_SENS_SM2`) reader.
//! Automatically enriches CPU temp, CPU package power (W), PSU input power (W),
//! and GPU memory temperature whenever HWiNFO64 is running with Shared Memory enabled.

use crate::models::round1;
use std::ptr;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
};

const HWINFO_SIG: u32 = 0x5369_5748; // "HWiS"
const READING_TEMP: u32 = 1;
const READING_FAN: u32 = 3;
const READING_POWER: u32 = 5;
const READING_CLOCK: u32 = 6;
const READING_USAGE: u32 = 7;

#[derive(Debug, Default, Clone)]
pub struct HwinfoSnapshot {
    pub cpu_temp: Option<f64>,
    pub cpu_power: Option<f64>,
    pub psu_power: Option<f64>,
    pub gpu_temp: Option<f64>,
    pub gpu_hotspot: Option<f64>,
    pub gpu_mem_temp: Option<f64>,
    pub gpu_power: Option<f64>,
    pub gpu_load: Option<f64>,
    pub gpu_core_clock: Option<f64>,
    pub gpu_mem_clock: Option<f64>,
    pub gpu_fan_rpm: Option<f64>,
    pub ram_clock: Option<f64>,
    pub ram_power: Option<f64>,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct HwinfoHeader {
    sig: u32,
    version: u32,
    revision: u32,
    poll_time: i64,
    sensor_offset: u32,
    sensor_size: u32,
    sensor_count: u32,
    reading_offset: u32,
    reading_size: u32,
    reading_count: u32,
}

pub fn try_read_hwinfo() -> Option<HwinfoSnapshot> {
    unsafe {
        let name: Vec<u16> = "Global\\HWiNFO_SENS_SM2\0".encode_utf16().collect();
        let handle = OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr());
        if handle.is_null() {
            return None;
        }
        let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            CloseHandle(handle);
            return None;
        }

        let res = parse_hwinfo_view(view.Value as *const u8);

        UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value });
        CloseHandle(handle);
        res
    }
}

unsafe fn parse_hwinfo_view(base: *const u8) -> Option<HwinfoSnapshot> {
    let hdr = ptr::read_unaligned(base as *const HwinfoHeader);
    let sig = hdr.sig;
    if sig != HWINFO_SIG || hdr.reading_size < 0x124 || hdr.reading_count == 0 {
        return None;
    }

    let sensor_count = (hdr.sensor_count as usize).min(256);
    let sensor_size = hdr.sensor_size as usize;
    let sensor_base = base.add(hdr.sensor_offset as usize);
    let mut sensor_names = Vec::with_capacity(sensor_count);
    for i in 0..sensor_count {
        if sensor_size >= 0x88 {
            let p = sensor_base.add(i * sensor_size + 0x08);
            sensor_names.push(cstr_ascii(p, 128).to_ascii_lowercase());
        } else {
            sensor_names.push(String::new());
        }
    }

    let mut snap = HwinfoSnapshot::default();
    let mut dimm_power_sum = 0.0_f64;
    let mut dimm_power_count = 0u32;
    let mut dram_power_fallback: Option<f64> = None;
    let reading_count = (hdr.reading_count as usize).min(4096);
    let reading_size = hdr.reading_size as usize;
    let reading_base = base.add(hdr.reading_offset as usize);

    for i in 0..reading_count {
        let r = reading_base.add(i * reading_size);
        let r_type = ptr::read_unaligned(r as *const u32);
        let s_idx = ptr::read_unaligned(r.add(4) as *const u32) as usize;
        let label = cstr_ascii(r.add(0x0C), 128).to_ascii_lowercase();
        let val = ptr::read_unaligned(r.add(0x11C) as *const f64);
        if !val.is_finite() {
            continue;
        }
        let sname = sensor_names.get(s_idx).map(|s| s.as_str()).unwrap_or("");

        let is_cpu_sensor = sname.contains("cpu")
            || sname.contains("ryzen")
            || sname.contains("intel")
            || sname.contains("enhanced");
        let is_gpu_sensor = sname.contains("gpu")
            || sname.contains("radeon")
            || sname.contains("geforce")
            || sname.contains("nvidia")
            || sname.contains("arc");
        let is_psu_sensor = sname.contains("psu") || sname.contains("power supply");
        let is_dimm_sensor = sname.contains("dimm") || sname.contains("spd") || sname.contains("pmic");

        match r_type {
            READING_TEMP if val > 0.0 && val < 150.0 => {
                if is_cpu_sensor
                    && (label.contains("tctl/tdie")
                        || label.contains("cpu package")
                        || label == "cpu")
                {
                    snap.cpu_temp.get_or_insert(round1(val));
                } else if is_gpu_sensor {
                    if label.contains("hot spot") || label.contains("hotspot") {
                        snap.gpu_hotspot.get_or_insert(round1(val));
                    } else if label.contains("memory") {
                        snap.gpu_mem_temp.get_or_insert(round1(val));
                    } else if label.contains("gpu temperature") || label == "gpu core" {
                        snap.gpu_temp.get_or_insert(round1(val));
                    }
                }
            }
            READING_POWER if val > 0.0 && val < 3000.0 => {
                if is_psu_sensor && (label.contains("input") || label.contains("total")) {
                    snap.psu_power.get_or_insert(round1(val));
                } else if is_cpu_sensor
                    && (label.contains("cpu package power")
                        || label == "cpu package"
                        || label.contains("package power"))
                {
                    snap.cpu_power.get_or_insert(round1(val));
                } else if is_gpu_sensor
                    && (label.contains("total board power")
                        || label.contains("gpu power")
                        || label.contains("total graphics power"))
                {
                    snap.gpu_power.get_or_insert(round1(val));
                } else if is_dimm_sensor
                    && (label.contains("total power") || label.contains("dimm") && label.contains("power"))
                    && val > 0.1
                    && val < 40.0
                {
                    dimm_power_sum += val;
                    dimm_power_count += 1;
                } else if (label.contains("dram power") || label.contains("memory power"))
                    && !is_gpu_sensor
                    && val > 0.2
                    && val < 80.0
                {
                    dram_power_fallback.get_or_insert(val);
                }
            }
            READING_USAGE if is_gpu_sensor && label.contains("gpu core load") => {
                snap.gpu_load.get_or_insert(round1(val.clamp(0.0, 100.0)));
            }
            READING_CLOCK if val > 0.0 => {
                if is_gpu_sensor && label.contains("gpu clock") {
                    snap.gpu_core_clock.get_or_insert(val.round());
                } else if is_gpu_sensor && label.contains("gpu memory clock") {
                    snap.gpu_mem_clock.get_or_insert(val.round());
                } else if sname.contains("memory") && label.contains("memory clock") {
                    snap.ram_clock.get_or_insert(val.round());
                }
            }
            READING_FAN if is_gpu_sensor && val >= 0.0 => {
                snap.gpu_fan_rpm.get_or_insert(val.round());
            }
            _ => {}
        }
    }

    if dimm_power_count > 0 && (0.2..=80.0).contains(&dimm_power_sum) {
        snap.ram_power = Some(round1(dimm_power_sum));
    } else if let Some(dp) = dram_power_fallback {
        snap.ram_power = Some(round1(dp));
    }

    Some(snap)
}

unsafe fn cstr_ascii(ptr: *const u8, max_len: usize) -> String {
    let slice = std::slice::from_raw_parts(ptr, max_len);
    let len = slice.iter().position(|&b| b == 0).unwrap_or(max_len);
    String::from_utf8_lossy(&slice[..len]).trim().to_string()
}
