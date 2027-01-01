use crate::models::app_data_dir;
use crate::power::PowerAggregator;
use crate::sensors::HardwareMonitor;
use chrono::{Datelike, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MIN_VALID_YEAR: i32 = 2024;
const MAX_LEDGER_DAYS: usize = 120;
const SAVE_INTERVAL_SECS: u64 = 15;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct EnergyLogData {
    today_kwh: f64,
    month_kwh: f64,
    today_date: String,
    billing_period_start: String,
    billing_cycle_start_day: u32,
    #[serde(default)]
    daily_kwh: BTreeMap<String, f64>,
    last_saved: String,
}

#[derive(Debug, Clone)]
struct EnergyState {
    daily_kwh: BTreeMap<NaiveDate, f64>,
    today_kwh: f64,
    month_kwh: f64,
    today_date: NaiveDate,
    last_valid_date: NaiveDate,
    billing_cycle_start_day: u32,
    billing_period_start: NaiveDate,
}

impl EnergyState {
    fn recompute_totals(&mut self) {
        self.billing_period_start =
            calc_billing_period_start(self.today_date, self.billing_cycle_start_day);
        let next_cycle =
            next_billing_cycle_date(self.billing_period_start, self.billing_cycle_start_day);
        self.today_kwh = self
            .daily_kwh
            .get(&self.today_date)
            .copied()
            .unwrap_or(0.0)
            .max(0.0);
        self.month_kwh = self
            .daily_kwh
            .range(self.billing_period_start..next_cycle)
            .map(|(_, &v)| v.max(0.0))
            .sum();
    }

    fn prune_old_entries(&mut self) {
        if self.daily_kwh.len() <= MAX_LEDGER_DAYS {
            return;
        }
        let excess = self.daily_kwh.len() - MAX_LEDGER_DAYS;
        let to_remove: Vec<NaiveDate> = self
            .daily_kwh
            .keys()
            .copied()
            .filter(|&d| d < self.billing_period_start && d != self.today_date)
            .take(excess)
            .collect();
        for d in to_remove {
            self.daily_kwh.remove(&d);
        }
    }
}

pub struct EnergyTracker {
    state: Arc<Mutex<EnergyState>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl EnergyTracker {
    pub fn start(
        hw: Arc<HardwareMonitor>,
        power: Arc<PowerAggregator>,
        billing_cycle_start_day: u32,
    ) -> Self {
        let initial = load_state(billing_cycle_start_day.clamp(1, 28));
        let state = Arc::new(Mutex::new(initial));
        let stop = Arc::new(AtomicBool::new(false));

        let st = Arc::clone(&state);
        let flag = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("energy-tracker".into())
            .spawn(move || {
                let mut last_tick = Instant::now();
                let mut last_save = Instant::now();

                while !flag.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_secs(1));
                    if flag.load(Ordering::Relaxed) {
                        break;
                    }

                    let dt_secs = last_tick.elapsed().as_secs_f64().clamp(0.1, 10.0);
                    last_tick = Instant::now();

                    let snap = hw.snapshot();
                    let pwr = power.compute(&snap);
                    if let Some(watts) = pwr.total_w.filter(|&w| w > 0.0) {
                        let kwh = (watts * dt_secs) / 3_600_000.0;
                        let today = Local::now().date_naive();
                        if let Ok(mut g) = st.lock() {
                            accumulate(&mut g, today, kwh);
                        }
                    }

                    if last_save.elapsed() >= Duration::from_secs(SAVE_INTERVAL_SECS) {
                        save_state_locked(&st);
                        last_save = Instant::now();
                    }
                }
                save_state_locked(&st);
            })
            .ok();

        Self {
            state,
            stop,
            handle,
        }
    }

    pub fn today_kwh(&self) -> f64 {
        self.state.lock().map(|g| g.today_kwh).unwrap_or(0.0)
    }

    pub fn month_kwh(&self) -> f64 {
        self.state.lock().map(|g| g.month_kwh).unwrap_or(0.0)
    }

    pub fn flush(&self) {
        save_state_locked(&self.state);
    }

    pub fn update_billing_cycle_day(&self, day: u32) {
        let clamped = day.clamp(1, 28);
        if let Ok(mut g) = self.state.lock() {
            g.billing_cycle_start_day = clamped;
            g.recompute_totals();
        }
        save_state_locked(&self.state);
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        save_state_locked(&self.state);
    }
}

impl Drop for EnergyTracker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn effective_date(system_today: NaiveDate, last_valid_date: NaiveDate) -> NaiveDate {
    // Guard against uninitialized BIOS/CMOS dates (e.g. 2000-01-01 / 2019-01-01) before NTP syncs.
    if system_today.year() < MIN_VALID_YEAR && last_valid_date.year() >= MIN_VALID_YEAR {
        last_valid_date
    } else {
        system_today
    }
}

fn accumulate(st: &mut EnergyState, system_today: NaiveDate, kwh: f64) {
    let eff = effective_date(system_today, st.last_valid_date);
    if eff.year() >= MIN_VALID_YEAR {
        st.last_valid_date = eff;
    }
    st.today_date = eff;
    *st.daily_kwh.entry(eff).or_insert(0.0) += kwh.max(0.0);
    st.recompute_totals();
    st.prune_old_entries();
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let next_first = NaiveDate::from_ymd_opt(ny, nm, 1).unwrap();
    let this_first = NaiveDate::from_ymd_opt(year, month, 1).unwrap();
    (next_first - this_first).num_days() as u32
}

fn calc_billing_period_start(today: NaiveDate, cycle_day: u32) -> NaiveDate {
    let d = cycle_day.min(days_in_month(today.year(), today.month()));
    let cur = NaiveDate::from_ymd_opt(today.year(), today.month(), d).unwrap();
    if today < cur {
        let (py, pm) = if today.month() == 1 {
            (today.year() - 1, 12)
        } else {
            (today.year(), today.month() - 1)
        };
        let pd = cycle_day.min(days_in_month(py, pm));
        NaiveDate::from_ymd_opt(py, pm, pd).unwrap()
    } else {
        cur
    }
}

fn next_billing_cycle_date(period_start: NaiveDate, cycle_day: u32) -> NaiveDate {
    let (ny, nm) = if period_start.month() == 12 {
        (period_start.year() + 1, 1)
    } else {
        (period_start.year(), period_start.month() + 1)
    };
    let d = cycle_day.min(days_in_month(ny, nm));
    NaiveDate::from_ymd_opt(ny, nm, d).unwrap()
}

fn log_file_path() -> PathBuf {
    app_data_dir().join("energy_log.json")
}

fn backup_file_path(primary: &Path) -> PathBuf {
    primary.with_extension("json.bak")
}

fn parse_log_data(data: EnergyLogData, system_today: NaiveDate) -> EnergyState {
    let cycle_day = data.billing_cycle_start_day.clamp(1, 28);
    let mut daily_kwh = BTreeMap::new();

    for (k, v) in data.daily_kwh {
        if v.is_finite() && v > 0.0 {
            if let Ok(d) = NaiveDate::parse_from_str(&k, "%Y-%m-%d") {
                daily_kwh.insert(d, v);
            }
        }
    }

    // Seamless migration from v1.3.3 files that only stored scalar TodayKwh + MonthKwh.
    if daily_kwh.is_empty() {
        let saved_today = NaiveDate::parse_from_str(&data.today_date, "%Y-%m-%d").ok();
        let saved_bps = NaiveDate::parse_from_str(&data.billing_period_start, "%Y-%m-%d").ok();
        let t_kwh = if data.today_kwh.is_finite() {
            data.today_kwh.max(0.0)
        } else {
            0.0
        };
        let m_kwh = if data.month_kwh.is_finite() {
            data.month_kwh.max(0.0)
        } else {
            0.0
        };
        if let Some(td) = saved_today {
            if t_kwh > 0.0 {
                daily_kwh.insert(td, t_kwh);
            }
            let remainder = (m_kwh - t_kwh).max(0.0);
            if remainder > 1e-6 {
                let anchor = saved_bps.unwrap_or(td);
                *daily_kwh.entry(anchor).or_insert(0.0) += remainder;
            }
        } else if let Some(bps) = saved_bps {
            if m_kwh > 0.0 {
                daily_kwh.insert(bps, m_kwh);
            }
        }
    }

    let last_valid_date = NaiveDate::parse_from_str(&data.today_date, "%Y-%m-%d")
        .ok()
        .filter(|d| d.year() >= MIN_VALID_YEAR)
        .or_else(|| daily_kwh.keys().rev().copied().find(|d| d.year() >= MIN_VALID_YEAR))
        .unwrap_or(system_today);

    let eff_today = effective_date(system_today, last_valid_date);

    let mut st = EnergyState {
        daily_kwh,
        today_kwh: 0.0,
        month_kwh: 0.0,
        today_date: eff_today,
        last_valid_date,
        billing_cycle_start_day: cycle_day,
        billing_period_start: calc_billing_period_start(eff_today, cycle_day),
    };
    st.recompute_totals();
    st
}

fn load_state(default_cycle_day: u32) -> EnergyState {
    let today = Local::now().date_naive();
    let path = log_file_path();
    let candidates = [
        path.clone(),
        backup_file_path(&path),
        path.with_extension("json.tmp"),
    ];

    for p in candidates {
        if let Ok(raw) = std::fs::read_to_string(&p) {
            if let Ok(data) = serde_json::from_str::<EnergyLogData>(&raw) {
                return parse_log_data(data, today);
            }
        }
    }

    EnergyState {
        daily_kwh: BTreeMap::new(),
        today_kwh: 0.0,
        month_kwh: 0.0,
        today_date: today,
        last_valid_date: today,
        billing_cycle_start_day: default_cycle_day,
        billing_period_start: calc_billing_period_start(today, default_cycle_day),
    }
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

fn save_state_locked(state: &Arc<Mutex<EnergyState>>) {
    let snap = match state.lock() {
        Ok(g) => g.clone(),
        Err(_) => return,
    };
    let daily_map: BTreeMap<String, f64> = snap
        .daily_kwh
        .iter()
        .filter(|(_, &v)| v.is_finite() && v > 0.0)
        .map(|(d, &v)| (d.format("%Y-%m-%d").to_string(), round6(v)))
        .collect();

    let data = EnergyLogData {
        today_kwh: round6(snap.today_kwh),
        month_kwh: round6(snap.month_kwh),
        today_date: snap.today_date.format("%Y-%m-%d").to_string(),
        billing_period_start: snap.billing_period_start.format("%Y-%m-%d").to_string(),
        billing_cycle_start_day: snap.billing_cycle_start_day,
        daily_kwh: daily_map,
        last_saved: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
    };
    let Ok(json) = serde_json::to_string_pretty(&data) else {
        return;
    };

    let path = log_file_path();
    let tmp = path.with_extension("json.tmp");
    let bak = backup_file_path(&path);

    let write_ok = std::fs::File::create(&tmp)
        .and_then(|mut f| {
            f.write_all(json.as_bytes())?;
            f.sync_all()
        })
        .is_ok();
    if !write_ok {
        return;
    }

    // Keep a verified backup of the previous file before replacing it.
    if let Ok(prev_raw) = std::fs::read_to_string(&path) {
        if serde_json::from_str::<EnergyLogData>(&prev_raw).is_ok() {
            let _ = std::fs::copy(&path, &bak);
        }
    }

    // Retry atomic rename briefly in case AV/indexer holds a transient lock on Windows.
    let mut replaced = false;
    for _ in 0..3 {
        if std::fs::rename(&tmp, &path).is_ok() {
            replaced = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    if !replaced {
        if std::fs::copy(&tmp, &path).is_ok() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn billing_period_rolls_over_correctly() {
        let d1 = NaiveDate::from_ymd_opt(2026, 3, 14).unwrap();
        let bps = calc_billing_period_start(d1, 15);
        assert_eq!(bps, NaiveDate::from_ymd_opt(2026, 2, 15).unwrap());

        let mut daily = BTreeMap::new();
        daily.insert(bps, 18.5);
        daily.insert(d1, 1.5);
        let mut st = EnergyState {
            daily_kwh: daily,
            today_kwh: 1.5,
            month_kwh: 20.0,
            today_date: d1,
            last_valid_date: d1,
            billing_cycle_start_day: 15,
            billing_period_start: bps,
        };
        let d2 = NaiveDate::from_ymd_opt(2026, 3, 15).unwrap();
        accumulate(&mut st, d2, 0.25);
        assert!((st.today_kwh - 0.25).abs() < 1e-9);
        assert!((st.month_kwh - 0.25).abs() < 1e-9);
        assert_eq!(st.billing_period_start, d2);
        // Old billing-period entries remain preserved in the ledger.
        assert!((st.daily_kwh[&d1] - 1.5).abs() < 1e-9);
    }

    #[test]
    fn survives_bios_clock_jump_and_ntp_recovery() {
        let real_day = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let dec1 = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let legacy = EnergyLogData {
            today_kwh: 2.0,
            month_kwh: 15.0,
            today_date: "2026-12-22".into(),
            billing_period_start: "2026-12-01".into(),
            billing_cycle_start_day: 1,
            daily_kwh: BTreeMap::new(),
            last_saved: "2026-12-22 12:00:00".into(),
        };

        // Case 1: BIOS resets CMOS date to 2019-01-01 -> stays on last valid date, zero loss.
        let bios_epoch = NaiveDate::from_ymd_opt(2019, 1, 1).unwrap();
        let mut st = parse_log_data(legacy, bios_epoch);
        assert_eq!(st.today_date, real_day);
        assert!((st.month_kwh - 15.0).abs() < 1e-9);
        accumulate(&mut st, bios_epoch, 0.5);
        assert!((st.month_kwh - 15.5).abs() < 1e-9);

        // Case 2: Temporary jump to 2027-01-01, then NTP restores real_day -> Dec total comes right back!
        let future_jump = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        accumulate(&mut st, future_jump, 0.1);
        assert!((st.month_kwh - 0.1).abs() < 1e-9);

        accumulate(&mut st, real_day, 0.2);
        assert!((st.month_kwh - 15.7).abs() < 1e-9);
        assert!((st.daily_kwh[&dec1] - 13.0).abs() < 1e-9);
    }
}
