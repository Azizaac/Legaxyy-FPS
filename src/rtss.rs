use crate::energy::EnergyTracker;
use crate::models::{round1, FpsData, OsdOptions, RtssOsdStyle};
use crate::power::PowerAggregator;
use crate::sensors::HardwareMonitor;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery, FILE_MAP_READ, FILE_MAP_WRITE,
    MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const RTSS_SHM_NAME: &str = "RTSSSharedMemoryV2";
const RTSS_SIG: u32 = 0x5254_5353; // 'RTSS'
const OSD_OWNER: &[u8] = b"LegaxyyFPS";

// Header offsets (RTSSSharedMemory.h v2.x)
const H_SIG: usize = 0x00;
const H_VER: usize = 0x04;
const H_ESIZ: usize = 0x08;
const H_AOFF: usize = 0x0C;
const H_ACNT: usize = 0x10;
const H_OSD_ESIZ: usize = 0x14;
const H_OSD_AOFF: usize = 0x18;
const H_OSD_ACNT: usize = 0x1C;
const H_OSD_FRAME: usize = 0x20;
const H_BUSY: usize = 0x24;
const H_LAST_FG_APP: usize = 0x40; // v2.16+ dwLastForegroundApp

// AppEntry offsets (verified against RTSSSharedMemory.h v2.21, ESIZ = 12416)
const F_PID: usize = 0x000;
const F_FLAGS: usize = 0x108;
const F_T0: usize = 0x10C;
const F_T1: usize = 0x110;
const F_FRM: usize = 0x114;
const F_FT: usize = 0x118;
const F_STAT_COUNT: usize = 0x12C;
const F_FT_BUF: usize = 0x039C; // v2.5+ dwStatFrameTimeBuf[1024] (us)
const F_FT_BUF_FPS: usize = 0x13A0; // v2.5+ dwStatFrameTimeBufFramerate (0.1 FPS)
const F_STAT_1PCT_LOW: usize = 0x23D8; // v2.13+ dwStatFramerate1Dot0PercentLow (0.1 FPS)
const F_STAT_01PCT_LOW: usize = 0x23DC; // v2.13+ dwStatFramerate0Dot1PercentLow (0.1 FPS)

const APPFLAG_API_USAGE_MASK: u32 = 0x0000_FFFF;
const RTSS_FT_BUF_LEN: usize = 1024;
const ENTRY_STALE_MS: u32 = 2000;
const FT_BUF_LEN: usize = 500;

struct MappedShm {
    handle: windows_sys::Win32::Foundation::HANDLE,
    ptr: *mut u8,
    len: usize,
}

impl MappedShm {
    fn open(writable: bool) -> Option<Self> {
        unsafe {
            let name: Vec<u16> = RTSS_SHM_NAME
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let access = if writable {
                FILE_MAP_READ | FILE_MAP_WRITE
            } else {
                FILE_MAP_READ
            };
            let handle = OpenFileMappingW(access, 0, name.as_ptr());
            if handle.is_null() {
                return None;
            }
            let view = MapViewOfFile(handle, access, 0, 0, 0);
            if view.Value.is_null() {
                CloseHandle(handle);
                return None;
            }
            let mut mbi: MEMORY_BASIC_INFORMATION = zeroed();
            let queried = VirtualQuery(view.Value, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>());
            if queried == 0 || mbi.RegionSize < 0x28 {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value });
                CloseHandle(handle);
                return None;
            }
            Some(Self {
                handle,
                ptr: view.Value as *mut u8,
                len: mbi.RegionSize,
            })
        }
    }

    #[inline]
    fn read_u32(&self, offset: usize) -> Option<u32> {
        if offset + 4 > self.len {
            return None;
        }
        unsafe { Some(ptr::read_unaligned(self.ptr.add(offset) as *const u32)) }
    }

    #[inline]
    fn write_u32(&self, offset: usize, val: u32) {
        if offset + 4 <= self.len {
            unsafe { ptr::write_unaligned(self.ptr.add(offset) as *mut u32, val) };
        }
    }

    fn read_bytes(&self, offset: usize, dst: &mut [u8]) -> bool {
        if offset + dst.len() > self.len {
            return false;
        }
        unsafe {
            ptr::copy_nonoverlapping(self.ptr.add(offset), dst.as_mut_ptr(), dst.len());
        }
        true
    }

    fn write_bytes(&self, offset: usize, src: &[u8]) {
        if offset + src.len() <= self.len {
            unsafe {
                ptr::copy_nonoverlapping(src.as_ptr(), self.ptr.add(offset), src.len());
            }
        }
    }

    fn zero_bytes(&self, offset: usize, count: usize) {
        let n = count.min(self.len.saturating_sub(offset));
        if n > 0 {
            unsafe {
                ptr::write_bytes(self.ptr.add(offset), 0, n);
            }
        }
    }
}

impl Drop for MappedShm {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.ptr as *mut _,
            });
            CloseHandle(self.handle);
        }
    }
}

// ─── RTSS FPS Reader ──────────────────────────────────────────────────────────

pub struct RtssReader {
    data: Arc<RwLock<FpsData>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl RtssReader {
    pub fn start(interval_ms: u64) -> Self {
        let data = Arc::new(RwLock::new(FpsData::default()));
        let stop = Arc::new(AtomicBool::new(false));

        let shared = Arc::clone(&data);
        let flag = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("rtss-reader".into())
            .spawn(move || {
                let mut tracker = FpsTracker::new();
                let sleep = Duration::from_millis(interval_ms.max(100));
                while !flag.load(Ordering::Relaxed) {
                    let next = tracker.poll_shm();
                    if let Ok(mut w) = shared.write() {
                        *w = next;
                    }
                    thread::sleep(sleep);
                }
            })
            .ok();

        Self { data, stop, handle }
    }

    pub fn snapshot(&self) -> FpsData {
        self.data.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for RtssReader {
    fn drop(&mut self) {
        self.stop();
    }
}

struct FpsTracker {
    ft_buf: [f32; FT_BUF_LEN],
    head: usize,
    count: usize,
    last_pid: u32,
    self_pid: u32,
}

#[derive(Debug, Clone, Copy)]
struct AppEntrySample {
    idx: usize,
    pid: u32,
    has_api: bool,
    age_ms: u32,
    frames: u32,
    fps: f64,
    ft_ms: f64,
    raw_ft_us: u32,
}

fn foreground_window_pid() -> u32 {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return 0;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        pid
    }
}

/// Canonical RTSS framerate calculation (matches RTSS OverlayEditor & MSI Afterburner).
/// Never derives primary FPS from a single raw `dwFrameTime` delta, which spikes wildly
/// under Frame Generation (FSR 3 / DLSS FG) or uneven Present pacing.
fn compute_entry_fps(t0: u32, t1: u32, frames: u32, buf_fps_x10: u32) -> Option<f64> {
    if buf_fps_x10 > 0 {
        let fps = buf_fps_x10 as f64 / 10.0;
        if (0.5..=2000.0).contains(&fps) {
            return Some(fps);
        }
    }
    let dt_ms = t1.wrapping_sub(t0);
    if (1..=10_000).contains(&dt_ms) && frames > 0 {
        let fps = (1000.0 * frames as f64) / dt_ms as f64;
        if (0.5..=2000.0).contains(&fps) {
            return Some(fps);
        }
    }
    None
}

impl FpsTracker {
    fn new() -> Self {
        Self {
            ft_buf: [0.0; FT_BUF_LEN],
            head: 0,
            count: 0,
            last_pid: 0,
            self_pid: unsafe { GetCurrentProcessId() },
        }
    }

    fn reset(&mut self) {
        self.head = 0;
        self.count = 0;
        self.last_pid = 0;
    }

    fn read_entry(
        shm: &MappedShm,
        ver: u32,
        esiz: usize,
        aoff: usize,
        idx: usize,
        now_tick: u32,
        self_pid: u32,
    ) -> Option<AppEntrySample> {
        let base = aoff.checked_add(idx.checked_mul(esiz)?)?;
        if base + F_FT + 4 > shm.len {
            return None;
        }
        let pid = shm.read_u32(base + F_PID)?;
        if pid == 0 || pid == self_pid {
            return None;
        }
        let t1 = shm.read_u32(base + F_T1)?;
        if t1 == 0 {
            return None;
        }
        let age_ms = now_tick.wrapping_sub(t1);
        if age_ms > ENTRY_STALE_MS {
            return None;
        }

        let flags = shm.read_u32(base + F_FLAGS).unwrap_or(0);
        let t0 = shm.read_u32(base + F_T0).unwrap_or(0);
        let frames = shm.read_u32(base + F_FRM).unwrap_or(0);
        let raw_ft_us = shm.read_u32(base + F_FT).unwrap_or(0);
        let buf_fps_x10 = if ver >= 0x0002_0005 && esiz >= F_FT_BUF_FPS + 4 {
            shm.read_u32(base + F_FT_BUF_FPS).unwrap_or(0)
        } else {
            0
        };

        let fps = compute_entry_fps(t0, t1, frames, buf_fps_x10)?;
        Some(AppEntrySample {
            idx,
            pid,
            has_api: (flags & APPFLAG_API_USAGE_MASK) != 0,
            age_ms,
            frames,
            fps,
            ft_ms: 1000.0 / fps,
            raw_ft_us,
        })
    }

    fn read_rtss_lows(
        shm: &MappedShm,
        ver: u32,
        esiz: usize,
        base: usize,
    ) -> Option<(Option<f64>, Option<f64>)> {
        // 1. If RTSS benchmark statistics are recording, use its exact 1% / 0.1% low values.
        if ver >= 0x0002_000D && esiz >= F_STAT_01PCT_LOW + 4 {
            let stat_count = shm.read_u32(base + F_STAT_COUNT).unwrap_or(0);
            if stat_count > 0 {
                let l1 = shm.read_u32(base + F_STAT_1PCT_LOW).unwrap_or(0);
                let l01 = shm.read_u32(base + F_STAT_01PCT_LOW).unwrap_or(0);
                if l1 > 0 || l01 > 0 {
                    return Some((
                        (l1 > 0).then(|| (l1 as f64 / 10.0).round()),
                        (l01 > 0).then(|| (l01 as f64 / 10.0).round()),
                    ));
                }
            }
        }

        // 2. Otherwise read RTSS's live 1024-frame per-frame ring buffer (dwStatFrameTimeBuf).
        if ver >= 0x0002_0005 && esiz >= F_FT_BUF + RTSS_FT_BUF_LEN * 4 {
            let mut raw = [0u8; RTSS_FT_BUF_LEN * 4];
            if shm.read_bytes(base + F_FT_BUF, &mut raw) {
                let mut samples = Vec::with_capacity(RTSS_FT_BUF_LEN);
                for &chunk in raw.as_chunks::<4>().0 {
                    let ft_us = u32::from_le_bytes(chunk);
                    if ft_us > 0 && ft_us < 2_000_000 {
                        samples.push(ft_us as f32 / 1000.0);
                    }
                }
                if samples.len() >= 10 {
                    return Some(compute_lows_from_vec(samples));
                }
            }
        }
        None
    }

    fn poll_shm(&mut self) -> FpsData {
        let Some(shm) = MappedShm::open(false) else {
            self.reset();
            return FpsData::default();
        };
        let sig = shm.read_u32(H_SIG).unwrap_or(0);
        let ver = shm.read_u32(H_VER).unwrap_or(0);
        let esiz = shm.read_u32(H_ESIZ).unwrap_or(0) as usize;
        let aoff = shm.read_u32(H_AOFF).unwrap_or(0) as usize;
        let acnt = (shm.read_u32(H_ACNT).unwrap_or(0) as usize).min(256);
        if sig != RTSS_SIG || esiz == 0 || acnt == 0 {
            self.reset();
            return FpsData::default();
        }

        let now_tick = unsafe { GetTickCount() };
        let fg_pid = foreground_window_pid();
        let mut chosen: Option<AppEntrySample> = None;

        // Priority 1: Active Windows foreground window process.
        if fg_pid != 0 && fg_pid != self.self_pid {
            for i in 0..acnt {
                let Some(entry) = Self::read_entry(&shm, ver, esiz, aoff, i, now_tick, self.self_pid)
                else {
                    continue;
                };
                if entry.pid == fg_pid {
                    let better = match chosen {
                        None => true,
                        Some(cur) => {
                            (entry.has_api && !cur.has_api)
                                || (entry.has_api == cur.has_api && entry.age_ms < cur.age_ms)
                        }
                    };
                    if better {
                        chosen = Some(entry);
                    }
                }
            }
        }

        // Priority 2: RTSS's own tracked foreground 3D app (v2.16+ dwLastForegroundApp).
        if chosen.is_none() && ver >= 0x0002_0010 {
            if let Some(fg_idx) = shm.read_u32(H_LAST_FG_APP).map(|v| v as usize) {
                if fg_idx < acnt {
                    chosen = Self::read_entry(&shm, ver, esiz, aoff, fg_idx, now_tick, self.self_pid);
                }
            }
        }

        // Priority 3: Freshest active 3D hooked app in arrApp.
        if chosen.is_none() {
            for i in 0..acnt {
                let Some(entry) = Self::read_entry(&shm, ver, esiz, aoff, i, now_tick, self.self_pid)
                else {
                    continue;
                };
                let better = match chosen {
                    None => true,
                    Some(cur) => {
                        (entry.has_api && !cur.has_api)
                            || (entry.has_api == cur.has_api
                                && (entry.age_ms < cur.age_ms
                                    || (entry.age_ms == cur.age_ms && entry.frames > cur.frames)))
                    }
                };
                if better {
                    chosen = Some(entry);
                }
            }
        }

        let Some(entry) = chosen else {
            self.reset();
            return FpsData::default();
        };

        if entry.pid != self.last_pid {
            self.reset();
            self.last_pid = entry.pid;
        }

        let base = aoff + entry.idx * esiz;
        let (low1, low01) = match Self::read_rtss_lows(&shm, ver, esiz, base) {
            Some(lows) => lows,
            None => {
                // Fallback for RTSS < v2.5: accumulate polled frametime samples.
                let sample_ms = if entry.raw_ft_us > 0 && entry.raw_ft_us < 2_000_000 {
                    entry.raw_ft_us as f64 / 1000.0
                } else {
                    entry.ft_ms
                };
                self.push_fallback_ft(sample_ms);
                compute_lows(&self.ft_buf, self.head, self.count)
            }
        };

        FpsData {
            current: Some(entry.fps.round()),
            frametime_ms: Some(round1(entry.ft_ms)),
            low1pct: low1,
            low01pct: low01,
        }
    }

    fn push_fallback_ft(&mut self, ft_ms: f64) {
        if ft_ms > 0.0 && ft_ms < 2000.0 {
            self.ft_buf[self.head] = ft_ms as f32;
            self.head = (self.head + 1) % FT_BUF_LEN;
            if self.count < FT_BUF_LEN {
                self.count += 1;
            }
        }
    }
}

fn compute_lows_from_vec(mut samples: Vec<f32>) -> (Option<f64>, Option<f64>) {
    let count = samples.len();
    if count < 10 {
        return (None, None);
    }
    samples.sort_by(|a, b| a.total_cmp(b));

    let n1 = ((count as f64 * 0.01).ceil() as usize).max(1);
    let n01 = ((count as f64 * 0.001).ceil() as usize).max(1);
    let avg1 = samples[count - n1..].iter().map(|&x| x as f64).sum::<f64>() / n1 as f64;
    let avg01 = samples[count - n01..].iter().map(|&x| x as f64).sum::<f64>() / n01 as f64;

    let l1 = (avg1 > 0.0).then(|| (1000.0 / avg1).round());
    let l01 = (avg01 > 0.0).then(|| (1000.0 / avg01).round());
    (l1, l01)
}

fn compute_lows(buf: &[f32; FT_BUF_LEN], head: usize, count: usize) -> (Option<f64>, Option<f64>) {
    if count < 10 {
        return (None, None);
    }
    let mut samples = Vec::with_capacity(count);
    for i in 0..count {
        samples.push(buf[(head + FT_BUF_LEN - 1 - i) % FT_BUF_LEN]);
    }
    compute_lows_from_vec(samples)
}

// ─── RTSS OSD Writer ──────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct OsdConfig {
    pub enabled: bool,
    pub style: RtssOsdStyle,
    pub tariff_per_kwh: f64,
    pub hours_per_day: i32,
    pub days_per_month: i32,
    pub options: OsdOptions,
}

pub struct RtssOsdWriter {
    cfg: Arc<Mutex<OsdConfig>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl RtssOsdWriter {
    pub fn start(
        hw: Arc<HardwareMonitor>,
        fps: Arc<RtssReader>,
        power: Arc<PowerAggregator>,
        energy: Arc<EnergyTracker>,
        initial: OsdConfig,
    ) -> Self {
        let cfg = Arc::new(Mutex::new(initial));
        let stop = Arc::new(AtomicBool::new(false));

        let c = Arc::clone(&cfg);
        let flag = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("rtss-osd-writer".into())
            .spawn(move || {
                let mut was_enabled = false;
                while !flag.load(Ordering::Relaxed) {
                    let snapshot_cfg = c.lock().map(|g| g.clone()).ok();
                    if let Some(sc) = snapshot_cfg {
                        if sc.enabled {
                            let h = hw.snapshot();
                            let f = fps.snapshot();
                            let p = power.compute(&h);
                            let text = format_osd(
                                sc.style,
                                &sc.options,
                                &h,
                                &f,
                                &p,
                                energy.today_kwh(),
                                energy.month_kwh(),
                                sc.tariff_per_kwh,
                                sc.hours_per_day,
                                sc.days_per_month,
                            );
                            write_osd_text(&text);
                            was_enabled = true;
                        } else if was_enabled {
                            clear_osd();
                            was_enabled = false;
                        }
                    }
                    thread::sleep(Duration::from_millis(300));
                }
                clear_osd();
            })
            .ok();

        Self { cfg, stop, handle }
    }

    pub fn set_enabled(&self, enabled: bool) {
        if let Ok(mut g) = self.cfg.lock() {
            g.enabled = enabled;
        }
        if !enabled {
            clear_osd();
        }
    }

    pub fn set_style(&self, style: RtssOsdStyle) {
        if let Ok(mut g) = self.cfg.lock() {
            g.style = style;
        }
    }

    pub fn set_options(&self, options: OsdOptions) {
        if let Ok(mut g) = self.cfg.lock() {
            g.options = options.sanitized();
        }
    }

    pub fn update_pln(&self, tariff: f64, hours: i32, days: i32) {
        if let Ok(mut g) = self.cfg.lock() {
            if tariff > 0.0 {
                g.tariff_per_kwh = tariff;
            }
            if hours > 0 {
                g.hours_per_day = hours;
            }
            if days > 0 {
                g.days_per_month = days;
            }
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        clear_osd();
    }
}

impl Drop for RtssOsdWriter {
    fn drop(&mut self) {
        self.stop();
    }
}

fn owner_matches(buf: &[u8; 256]) -> bool {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(256);
    &buf[..end] == OSD_OWNER
}

fn owner_empty(buf: &[u8; 256]) -> bool {
    buf[0] == 0
}

fn write_osd_text(text: &str) {
    let Some(shm) = MappedShm::open(true) else {
        return;
    };
    if shm.read_u32(H_SIG).unwrap_or(0) != RTSS_SIG {
        return;
    }
    let ver = shm.read_u32(H_VER).unwrap_or(0);
    let esiz = shm.read_u32(H_OSD_ESIZ).unwrap_or(0) as usize;
    let aoff = shm.read_u32(H_OSD_AOFF).unwrap_or(0) as usize;
    let acnt = shm.read_u32(H_OSD_ACNT).unwrap_or(0) as usize;
    if esiz < 512 || acnt == 0 {
        return;
    }

    let mut target: Option<usize> = None;
    let mut empty: Option<usize> = None;
    let mut owner_buf = [0u8; 256];

    for i in 0..acnt.min(8) {
        let entry = aoff + i * esiz;
        if !shm.read_bytes(entry + 256, &mut owner_buf) {
            break;
        }
        if owner_matches(&owner_buf) {
            if target.is_none() {
                target = Some(entry);
            } else {
                shm.zero_bytes(entry, esiz.min(4608));
            }
        } else if empty.is_none() && owner_empty(&owner_buf) {
            empty = Some(entry);
        }
    }

    let Some(write_off) = target.or(empty) else {
        return;
    };

    let mut owner_bytes = [0u8; 256];
    owner_bytes[..OSD_OWNER.len()].copy_from_slice(OSD_OWNER);

    let encoded = to_rtss_latin1(text);

    if ver >= 0x0002_000E {
        shm.write_u32(H_BUSY, 1);
    }

    if esiz > 512 && ver >= 0x0002_0007 {
        let mut ex = [0u8; 4096];
        let n = encoded.len().min(4095);
        ex[..n].copy_from_slice(&encoded[..n]);
        shm.zero_bytes(write_off, 256);
        shm.write_bytes(write_off + 256, &owner_bytes);
        shm.write_bytes(write_off + 512, &ex);
    } else {
        let mut legacy = [0u8; 256];
        let n = encoded.len().min(255);
        legacy[..n].copy_from_slice(&encoded[..n]);
        shm.write_bytes(write_off, &legacy);
        shm.write_bytes(write_off + 256, &owner_bytes);
    }

    if ver >= 0x0002_000E {
        shm.write_u32(H_BUSY, 0);
    }

    if let Some(frame) = shm.read_u32(H_OSD_FRAME) {
        shm.write_u32(H_OSD_FRAME, frame.wrapping_add(1));
    }
}

pub fn clear_osd() {
    let Some(shm) = MappedShm::open(true) else {
        return;
    };
    if shm.read_u32(H_SIG).unwrap_or(0) != RTSS_SIG {
        return;
    }
    let esiz = shm.read_u32(H_OSD_ESIZ).unwrap_or(0) as usize;
    let aoff = shm.read_u32(H_OSD_AOFF).unwrap_or(0) as usize;
    let acnt = shm.read_u32(H_OSD_ACNT).unwrap_or(0) as usize;
    if esiz < 512 || acnt == 0 {
        return;
    }

    let mut owner_buf = [0u8; 256];
    for i in 0..acnt.min(8) {
        let entry = aoff + i * esiz;
        if !shm.read_bytes(entry + 256, &mut owner_buf) {
            break;
        }
        if owner_matches(&owner_buf) {
            shm.zero_bytes(entry, esiz.min(32768));
        }
    }
    if let Some(frame) = shm.read_u32(H_OSD_FRAME) {
        shm.write_u32(H_OSD_FRAME, frame.wrapping_add(1));
    }
}

fn to_rtss_latin1(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| match c {
            '•' => 0xB7, // middle dot renders cleanly in RTSS Latin-1 fonts
            '—' => b'-',
            c if (c as u32) <= 0xFF => c as u8,
            _ => b'?',
        })
        .collect()
}

pub fn format_id_int(val: f64) -> String {
    let rounded = val.round().max(0.0) as u64;
    let s = rounded.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        let rem = s.len() - i;
        if i > 0 && rem % 3 == 0 {
            out.push('.');
        }
        out.push(ch);
    }
    out
}

fn short_hw_name(raw: Option<&str>, fallback: &str) -> String {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback.to_string();
    };
    let mut out = s.replace(['<', '>'], "");
    for pat in [
        "AMD Radeon(TM) ",
        "AMD Radeon ",
        "NVIDIA GeForce ",
        "14th Gen ",
        "13th Gen ",
        "12th Gen ",
        "11th Gen ",
        "Intel(R) Core(TM) ",
        "Intel(R) ",
        "(TM)",
        "(R)",
        " w/ Radeon Graphics",
        " with Radeon Graphics",
        " Graphics",
    ] {
        out = out.replace(pat, "");
    }
    if let Some(rest) = out.strip_prefix("AMD Ryzen ") {
        out = format!("Ryzen {rest}");
    }
    // Strip trailing "<N>-Core Processor" (e.g. "6-Core Processor", "16-Core Processor")
    if let Some(idx) = out.find("-Core Processor") {
        let prefix = out[..idx].trim_end_matches(|c: char| c.is_ascii_digit());
        out = prefix.trim().to_string();
    } else if let Some(idx) = out.find(" Processor") {
        out = out[..idx].trim().to_string();
    }
    // Collapse double spaces
    let cleaned: String = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

fn osd_position_prefix(opts: &OsdOptions) -> String {
    let sticky = match opts.position.as_str() {
        "top_left" => Some(0),
        "top_center" => Some(1),
        "top_right" => Some(2),
        "mid_left" => Some(3),
        "center" => Some(4),
        "mid_right" => Some(5),
        "bottom_left" => Some(6),
        "bottom_center" => Some(7),
        "bottom_right" => Some(8),
        _ => None,
    };
    let mut prefix = String::new();
    if let Some(p) = sticky {
        prefix.push_str(&format!("<P{p}><M=8,8,8,8><L0>"));
    } else if opts.position == "custom" {
        prefix.push_str(&format!("<P={},{pos_y}><L0>", opts.pos_x, pos_y = opts.pos_y));
    } else if opts.show_bg {
        // Backdrop <B=0,0>\b draws behind the active layer bounding box.
        prefix.push_str("<P0><M=8,8,8,8><L0>");
    }
    if opts.show_bg {
        prefix.push_str("<C=B00B1120><B=0,0>\x08<C>");
    }
    prefix
}

#[allow(clippy::too_many_arguments)]
pub fn format_osd(
    style: RtssOsdStyle,
    opts: &OsdOptions,
    hw: &crate::sensors::HardwareSnapshot,
    fps: &FpsData,
    pwr: &crate::models::PowerData,
    today_kwh: f64,
    month_kwh: f64,
    tariff: f64,
    hours: i32,
    days: i32,
) -> String {
    let base_sz = opts.font_size.clamp(60, 220);
    let sub_sz = ((base_sz as u32 * 78) / 100).clamp(45, 200) as u16;
    let sub_open = format!("<S={sub_sz}>");
    let sub_close = if base_sz == 100 {
        "<S>".to_string()
    } else {
        format!("<S={base_sz}>")
    };
    let sub = |color: &str, text: &str| format!("{sub_open}<C={color}>{text}<C>{sub_close}");
    let sep = " <C=475569>|<C> ";
    let dot = " <C=475569>·<C> ";

    let watts = pwr.total_w.unwrap_or(0.0);
    let month_cost = if month_kwh > 0.0 {
        month_kwh * tariff
    } else {
        (watts / 1000.0) * hours as f64 * days as f64 * tariff
    };
    let today_cost = today_kwh * tariff;

    let mark = if pwr.is_estimate { "~" } else { "" };
    let cost_str = format!("{mark}{}", format_id_int(month_cost));
    let today_cost_str = format!("{mark}{}", format_id_int(today_cost));
    let month_kwh_str = format!("{mark}{month_kwh:.2}");
    let pwr_str = if watts > 0.0 {
        format!("{mark}{watts:.1}")
    } else {
        "-".into()
    };

    // Separate CPU & GPU power (prefer measured hardware sensor; fall back to estimated breakdown)
    let cpu_w_str = if let Some(w) = hw.cpu.power.filter(|&v| v > 0.0) {
        Some(format!("{w:.0}W"))
    } else {
        pwr.breakdown
            .as_ref()
            .filter(|b| b.cpu_w > 0.0)
            .map(|b| format!("~{:.0}W", b.cpu_w))
    };
    let gpu_w_str = if let Some(w) = hw.gpu.power.filter(|&v| v > 0.0) {
        Some(format!("{w:.0}W"))
    } else {
        pwr.breakdown
            .as_ref()
            .filter(|b| b.gpu_w > 0.0)
            .map(|b| format!("~{:.0}W", b.gpu_w))
    };

    let cpu_label = if opts.show_hw_names {
        short_hw_name(hw.device.cpu_name.as_deref(), "CPU")
    } else {
        "CPU".into()
    };
    let gpu_label = if opts.show_hw_names {
        short_hw_name(hw.device.gpu_name.as_deref(), "GPU")
    } else {
        "GPU".into()
    };

    // Build modular CPU segment
    let mut cpu_seg = String::new();
    if opts.show_cpu || opts.show_cpu_clock || opts.show_cpu_power {
        let mut parts = Vec::new();
        if opts.show_cpu {
            let ct = hw.cpu.temp.map(|v| format!("{v:.0}°C")).unwrap_or_else(|| "-".into());
            let cl = hw.cpu.load.map(|v| format!(" {v:.0}%")).unwrap_or_default();
            parts.push(format!("<C=FFFFFF>{ct}<C>{}", sub("94A3B8", &cl)));
        }
        if opts.show_cpu_clock {
            if let Some(clk) = hw.cpu.clock.filter(|&v| v > 0.0) {
                parts.push(sub("94A3B8", &format!("{:.2}GHz", clk / 1000.0)));
            }
        }
        if opts.show_cpu_power {
            if let Some(ref w) = cpu_w_str {
                parts.push(format!("<C=FDBA74>{w}<C>"));
            }
        }
        if !parts.is_empty() {
            cpu_seg = format!("<C=38BDF8>{cpu_label}<C> {}", parts.join(" "));
        }
    }

    // Build modular GPU segment
    let mut gpu_seg = String::new();
    if opts.show_gpu || opts.show_gpu_clock || opts.show_gpu_power || opts.show_gpu_fan {
        let mut parts = Vec::new();
        if opts.show_gpu {
            let gt = hw.gpu.temp.map(|v| format!("{v:.0}°C")).unwrap_or_else(|| "-".into());
            let gl = hw.gpu.load.map(|v| format!(" {v:.0}%")).unwrap_or_default();
            parts.push(format!("<C=FFFFFF>{gt}<C>{}", sub("94A3B8", &gl)));
        }
        if opts.show_gpu_clock {
            if let Some(clk) = hw.gpu.core_clock.filter(|&v| v > 0.0) {
                parts.push(sub("94A3B8", &format!("{clk:.0}MHz")));
            }
        }
        if opts.show_gpu_power {
            if let Some(ref w) = gpu_w_str {
                parts.push(format!("<C=F472B6>{w}<C>"));
            }
        }
        if opts.show_gpu_fan {
            if let Some(rpm) = hw.gpu.fan_rpm.filter(|&v| v > 0.0) {
                parts.push(sub("94A3B8", &format!("{rpm:.0}RPM")));
            }
        }
        if !parts.is_empty() {
            gpu_seg = format!("<C=C084FC>{gpu_label}<C> {}", parts.join(" "));
        }
    }

    let hs_seg = if opts.show_gpu_hotspot {
        hw.gpu
            .hot_spot_temp
            .map(|v| format!("<C=F43F5E>HS<C> <C=FFFFFF>{v:.0}°C<C>"))
            .unwrap_or_default()
    } else {
        String::new()
    };

    let vram_seg = if opts.show_vram {
        hw.gpu
            .vram_used_gb
            .map(|u| {
                let vs = match hw.gpu.vram_total_gb {
                    Some(t) => format!("{u:.1}/{t:.0}GB"),
                    None => format!("{u:.1}GB"),
                };
                let mt = hw
                    .gpu
                    .mem_temp
                    .map(|t| sub("94A3B8", &format!(" {t:.0}°C")))
                    .unwrap_or_default();
                format!("<C=818CF8>VRAM<C> <C=FFFFFF>{vs}<C>{mt}")
            })
            .unwrap_or_default()
    } else {
        String::new()
    };

    let ram_seg = if opts.show_ram {
        hw.mem
            .used_gb
            .map(|u| {
                let rs = match hw.mem.total_gb {
                    Some(t) => format!("{u:.1}/{t:.0}GB"),
                    None => format!("{u:.1}GB"),
                };
                format!("<C=34D399>RAM<C> <C=FFFFFF>{rs}<C>")
            })
            .unwrap_or_default()
    } else {
        String::new()
    };

    let fps_str = fps
        .current
        .map(|v| format!("{}", v.round() as i64))
        .unwrap_or_else(|| "-".into());
    let low1_str = fps
        .low1pct
        .map(|v| format!("{}", v.round() as i64))
        .unwrap_or_else(|| "-".into());
    let low01_str = fps
        .low01pct
        .map(|v| format!("{}", v.round() as i64))
        .unwrap_or_else(|| "-".into());
    let ft_part = match fps.frametime_ms {
        Some(ft) if ft > 0.0 => sub("94A3B8", &format!(" ({ft:.1}ms)")),
        _ => String::new(),
    };

    let fps_seg = if opts.show_fps {
        format!("<C=22D3EE>FPS<C> <C=FFFFFF>{fps_str}<C>{ft_part}")
    } else {
        String::new()
    };
    let low1_seg = if opts.show_low1 {
        format!("<C=FB923C>1%<C> <C=FFFFFF>{low1_str}<C>")
    } else {
        String::new()
    };
    let low01_seg = if opts.show_low01 {
        format!("<C=F87171>0.1%<C> <C=FFFFFF>{low01_str}<C>")
    } else {
        String::new()
    };
    let total_pwr_seg = if opts.show_total_power {
        format!("<C=F472B6>SYS<C> <C=FFFFFF>{pwr_str}W<C>")
    } else {
        String::new()
    };
    let pln_full_seg = if opts.show_pln {
        format!(
            "<C=4ADE80>PLN<C> <C=FFFFFF>Rp {cost_str}<C>{}",
            sub("86EFAC", &format!(" /bln ({month_kwh_str} kWh) · hari ini Rp {today_cost_str}"))
        )
    } else {
        String::new()
    };
    let pln_short_seg = if opts.show_pln {
        format!(
            "<C=4ADE80>PLN<C> <C=FFFFFF>Rp {cost_str}<C>{}",
            sub("86EFAC", &format!(" /bln ({month_kwh_str} kWh)"))
        )
    } else {
        String::new()
    };

    let join_non_empty = |items: &[&str], delim: &str| -> String {
        items
            .iter()
            .copied()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(delim)
    };

    let body = match style {
        RtssOsdStyle::FullAllInOne => {
            let line1 = join_non_empty(&[&cpu_seg, &ram_seg], sep);
            let line2 = join_non_empty(&[&gpu_seg, &hs_seg, &vram_seg], sep);
            let line3 = join_non_empty(
                &[&fps_seg, &low1_seg, &low01_seg, &total_pwr_seg, &pln_full_seg],
                sep,
            );
            join_non_empty(&[&line1, &line2, &line3], "\n")
        }
        RtssOsdStyle::VerticalList => {
            let l_gpu_ext = join_non_empty(&[&hs_seg, &vram_seg], sep);
            let l_fps = join_non_empty(&[&fps_seg, &low1_seg, &low01_seg], dot);
            let l_pwr = join_non_empty(&[&total_pwr_seg, &pln_short_seg], dot);
            join_non_empty(&[&cpu_seg, &gpu_seg, &l_gpu_ext, &ram_seg, &l_fps, &l_pwr], "\n")
        }
        RtssOsdStyle::StackedBlock => {
            let line1 = join_non_empty(&[&fps_seg, &low1_seg, &low01_seg, &gpu_seg, &vram_seg], sep);
            let line2 = join_non_empty(&[&cpu_seg, &ram_seg, &total_pwr_seg, &pln_short_seg], sep);
            join_non_empty(&[&line1, &line2], "\n")
        }
        RtssOsdStyle::HorizontalBar => join_non_empty(
            &[
                &fps_seg,
                &low1_seg,
                &low01_seg,
                &cpu_seg,
                &gpu_seg,
                &hs_seg,
                &vram_seg,
                &ram_seg,
                &total_pwr_seg,
                &pln_short_seg,
            ],
            sep,
        ),
        RtssOsdStyle::Minimal => {
            let pln_min = if opts.show_pln {
                format!("<C=4ADE80>Rp {cost_str}<C>")
            } else {
                String::new()
            };
            join_non_empty(
                &[&fps_seg, &low1_seg, &low01_seg, &total_pwr_seg, &pln_min],
                dot,
            )
        }
    };

    if body.is_empty() {
        return String::new();
    }

    let prefix = osd_position_prefix(opts);
    if base_sz != 100 {
        format!("{prefix}<S={base_sz}>{body}<S>")
    } else {
        format!("{prefix}{body}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indonesian_rupiah_grouping() {
        assert_eq!(format_id_int(0.0), "0");
        assert_eq!(format_id_int(999.0), "999");
        assert_eq!(format_id_int(1352.0), "1.352");
        assert_eq!(format_id_int(1234567.4), "1.234.567");
    }

    #[test]
    fn fps_lows_percentile_math() {
        // 99 fast frames (10ms = 100 FPS) + 1 slow spike (50ms = 20 FPS)
        let mut samples = vec![10.0f32; 99];
        samples.push(50.0);
        let (low1, low01) = compute_lows_from_vec(samples);
        assert_eq!(low1, Some(20.0));
        assert_eq!(low01, Some(20.0));
    }

    #[test]
    fn fps_prefers_rtss_buffer_and_window_over_single_frame() {
        // Frame Gen scenario: 112 output FPS (buf_fps_x10 = 1120)
        assert_eq!(compute_entry_fps(1000, 2000, 112, 1120), Some(112.0));
        // Fallback to 1s window when buf_fps_x10 == 0
        assert_eq!(compute_entry_fps(1000, 2000, 56, 0), Some(56.0));
        // Handles GetTickCount() 32-bit wrap-around cleanly
        assert_eq!(compute_entry_fps(u32::MAX - 499, 500, 60, 0), Some(60.0));
        // Rejects empty/invalid measurements
        assert_eq!(compute_entry_fps(1000, 1000, 0, 0), None);
    }

    #[test]
    fn frame_gen_alternating_frametimes_lows() {
        // Simulated 56 native / 112 FG output: alternating 14ms + 3.9ms frames with ~30ms hitches
        let mut samples = Vec::with_capacity(1000);
        for i in 0..990 {
            samples.push(if i % 2 == 0 { 14.0 } else { 3.9 });
        }
        samples.resize(1000, 30.0);
        let (low1, low01) = compute_lows_from_vec(samples);
        assert_eq!(low1, Some(33.0)); // 1000 / 30ms = 33.3 -> 33 FPS
        assert_eq!(low01, Some(33.0));
    }

    #[test]
    fn short_hardware_names_for_osd() {
        assert_eq!(
            short_hw_name(Some("AMD Ryzen 5 7500F 6-Core Processor"), "CPU"),
            "Ryzen 5 7500F"
        );
        assert_eq!(
            short_hw_name(Some("AMD Radeon RX 9070 XT"), "GPU"),
            "RX 9070 XT"
        );
        assert_eq!(
            short_hw_name(Some("NVIDIA GeForce RTX 4070 Ti SUPER"), "GPU"),
            "RTX 4070 Ti SUPER"
        );
        assert_eq!(
            short_hw_name(Some("13th Gen Intel(R) Core(TM) i7-13700K"), "CPU"),
            "i7-13700K"
        );
        assert_eq!(short_hw_name(None, "CPU"), "CPU");
    }

    #[test]
    fn osd_formats_position_font_size_and_separate_powers() {
        let mut hw = crate::sensors::HardwareSnapshot::default();
        hw.device.cpu_name = Some("AMD Ryzen 5 7500F 6-Core Processor".into());
        hw.device.gpu_name = Some("AMD Radeon RX 9070 XT".into());
        hw.cpu.temp = Some(62.0);
        hw.cpu.load = Some(35.0);
        hw.cpu.clock = Some(4850.0);
        hw.cpu.power = Some(54.0);
        hw.gpu.temp = Some(51.0);
        hw.gpu.load = Some(98.0);
        hw.gpu.core_clock = Some(2950.0);
        hw.gpu.power = Some(285.0);
        hw.gpu.hot_spot_temp = Some(72.0);
        hw.gpu.vram_used_gb = Some(13.2);
        hw.gpu.vram_total_gb = Some(16.0);
        hw.mem.used_gb = Some(24.5);
        hw.mem.total_gb = Some(32.0);

        let fps = FpsData {
            current: Some(112.0),
            frametime_ms: Some(8.9),
            low1pct: Some(64.0),
            low01pct: Some(48.0),
        };
        let pwr = crate::models::PowerData {
            total_w: Some(395.0),
            ..Default::default()
        };
        let opts = OsdOptions {
            position: "top_right".into(),
            font_size: 130,
            show_bg: true,
            ..OsdOptions::default()
        };

        let out = format_osd(
            RtssOsdStyle::FullAllInOne,
            &opts,
            &hw,
            &fps,
            &pwr,
            0.2,
            5.0,
            1352.0,
            8,
            30,
        );
        assert!(out.starts_with("<P2><M=8,8,8,8><L0><C=B00B1120><B=0,0>\x08<C><S=130>"));
        assert!(out.ends_with("<S>"));
        assert!(out.contains("Ryzen 5 7500F"));
        assert!(out.contains("54W")); // Separate CPU power
        assert!(out.contains("RX 9070 XT"));
        assert!(out.contains("285W")); // Separate GPU power
        assert!(out.contains("SYS<C> <C=FFFFFF>395.0W"));
    }
}
