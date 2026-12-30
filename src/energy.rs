use crate::models::app_data_dir;
use crate::power::PowerAggregator;
use crate::sensors::HardwareMonitor;
use chrono::{Datelike, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct EnergyLogData {
    today_kwh: f64,
    month_kwh: f64,
    today_date: String,
    billing_period_start: String,
    billing_cycle_start_day: u32,
    last_saved: String,
}

#[derive(Debug, Clone)]
struct EnergyState {
    today_kwh: f64,
    month_kwh: f64,
    today_date: NaiveDate,
    billing_cycle_start_day: u32,
    billing_period_start: NaiveDate,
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

                    if last_save.elapsed() >= Duration::from_secs(60) {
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

    pub fn update_billing_cycle_day(&self, day: u32) {
        let clamped = day.clamp(1, 28);
        if let Ok(mut g) = self.state.lock() {
            g.billing_cycle_start_day = clamped;
            g.billing_period_start = calc_billing_period_start(Local::now().date_naive(), clamped);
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

fn accumulate(st: &mut EnergyState, today: NaiveDate, kwh: f64) {
    if today != st.today_date {
        st.today_kwh = 0.0;
        st.today_date = today;
    }
    let next_cycle = next_billing_cycle_date(st.billing_period_start, st.billing_cycle_start_day);
    if today >= next_cycle {
        st.month_kwh = 0.0;
        st.billing_period_start = calc_billing_period_start(today, st.billing_cycle_start_day);
    }
    st.today_kwh += kwh;
    st.month_kwh += kwh;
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

fn load_state(default_cycle_day: u32) -> EnergyState {
    let today = Local::now().date_naive();
    let path = log_file_path();

    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(data) = serde_json::from_str::<EnergyLogData>(&raw) {
            let cycle_day = data.billing_cycle_start_day.clamp(1, 28);
            let saved_today =
                NaiveDate::parse_from_str(&data.today_date, "%Y-%m-%d").unwrap_or(today);
            let today_kwh = if saved_today == today {
                data.today_kwh.max(0.0)
            } else {
                0.0
            };
            let billing_start = calc_billing_period_start(today, cycle_day);
            let month_kwh = match NaiveDate::parse_from_str(&data.billing_period_start, "%Y-%m-%d")
            {
                Ok(saved_bps) if saved_bps == billing_start => data.month_kwh.max(0.0),
                _ => today_kwh,
            };
            return EnergyState {
                today_kwh,
                month_kwh,
                today_date: today,
                billing_cycle_start_day: cycle_day,
                billing_period_start: billing_start,
            };
        }
    }

    EnergyState {
        today_kwh: 0.0,
        month_kwh: 0.0,
        today_date: today,
        billing_cycle_start_day: default_cycle_day,
        billing_period_start: calc_billing_period_start(today, default_cycle_day),
    }
}

fn save_state_locked(state: &Arc<Mutex<EnergyState>>) {
    let snap = match state.lock() {
        Ok(g) => g.clone(),
        Err(_) => return,
    };
    let data = EnergyLogData {
        today_kwh: (snap.today_kwh * 1_000_000.0).round() / 1_000_000.0,
        month_kwh: (snap.month_kwh * 1_000_000.0).round() / 1_000_000.0,
        today_date: snap.today_date.format("%Y-%m-%d").to_string(),
        billing_period_start: snap.billing_period_start.format("%Y-%m-%d").to_string(),
        billing_cycle_start_day: snap.billing_cycle_start_day,
        last_saved: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&data) {
        let path = log_file_path();
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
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

        let mut st = EnergyState {
            today_kwh: 1.5,
            month_kwh: 20.0,
            today_date: d1,
            billing_cycle_start_day: 15,
            billing_period_start: bps,
        };
        let d2 = NaiveDate::from_ymd_opt(2026, 3, 15).unwrap();
        accumulate(&mut st, d2, 0.25);
        assert!((st.today_kwh - 0.25).abs() < 1e-9);
        assert!((st.month_kwh - 0.25).abs() < 1e-9);
        assert_eq!(st.billing_period_start, d2);
    }
}
