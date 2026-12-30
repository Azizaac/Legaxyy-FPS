use crate::energy::EnergyTracker;
use crate::models::{
    round4, save_user_settings, AppConfig, OsdOptions, PowerPayload, RtssOsdStyle,
    TelemetryPayload, UserSettings,
};
use crate::power::PowerAggregator;
use crate::rtss::{RtssOsdWriter, RtssReader};
use crate::sensors::HardwareMonitor;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tungstenite::{accept, Message, WebSocket};

const EMBEDDED_DASHBOARD: &str = include_str!("../assets/dashboard.html");
const TASK_NAME: &str = "LegaxyyFPSStartup";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct SharedApp {
    pub cfg: AppConfig,
    pub hw: Arc<HardwareMonitor>,
    pub rtss_reader: Arc<RtssReader>,
    pub power: Arc<PowerAggregator>,
    pub energy: Arc<EnergyTracker>,
    pub rtss_writer: Arc<RtssOsdWriter>,
    pub settings: Mutex<UserSettings>,
    pub startup_enabled: AtomicBool,
    pub ws_clients_count: AtomicUsize,
}

impl SharedApp {
    pub fn build_telemetry(&self) -> TelemetryPayload {
        let hw = self.hw.snapshot();
        let fps = self.rtss_reader.snapshot();
        let pwr = self.power.compute(&hw);
        TelemetryPayload {
            device: hw.device,
            cpu: hw.cpu,
            mem: hw.mem,
            gpu: hw.gpu,
            fps,
            power: PowerPayload {
                total_w: pwr.total_w,
                is_estimate: pwr.is_estimate,
                source: pwr.source,
                today_kwh: round4(self.energy.today_kwh()),
                month_kwh: round4(self.energy.month_kwh()),
                breakdown: pwr.breakdown,
            },
        }
    }

    pub fn set_rtss_enabled(&self, enabled: bool) {
        self.rtss_writer.set_enabled(enabled);
        if let Ok(mut s) = self.settings.lock() {
            s.rtss_osd_enabled = enabled;
            save_user_settings(&s);
        }
    }

    pub fn set_rtss_style(&self, style: RtssOsdStyle) {
        self.rtss_writer.set_style(style);
        if let Ok(mut s) = self.settings.lock() {
            s.rtss_style = style.as_str().into();
            save_user_settings(&s);
        }
    }

    pub fn set_osd_options(&self, opts: OsdOptions) {
        let clean = opts.sanitized();
        self.rtss_writer.set_options(clean.clone());
        if let Ok(mut s) = self.settings.lock() {
            s.osd = clean;
            save_user_settings(&s);
        }
    }

    pub fn set_device_type(&self, dev_type: &str) {
        self.power.set_device_type(dev_type);
        if let Ok(mut s) = self.settings.lock() {
            s.device_type = dev_type.into();
            save_user_settings(&s);
        }
    }

    pub fn set_billing_day(&self, day: u32) {
        let clamped = day.clamp(1, 28);
        self.energy.update_billing_cycle_day(clamped);
        if let Ok(mut s) = self.settings.lock() {
            s.billing_cycle_start_day = clamped;
            save_user_settings(&s);
        }
    }

    pub fn update_pln(&self, rate: f64, hours: i32, days: i32, tier: String, label: String) {
        self.rtss_writer.update_pln(rate, hours, days);
        if let Ok(mut s) = self.settings.lock() {
            if rate > 0.0 {
                s.pln_rate = rate;
            }
            if hours > 0 {
                s.pln_hours = hours;
            }
            if days > 0 {
                s.pln_days = days;
            }
            if !tier.is_empty() {
                s.pln_tier = tier;
            }
            if !label.is_empty() {
                s.pln_label = label;
            }
            save_user_settings(&s);
        }
    }

    pub fn toggle_startup(&self, enable: bool) -> bool {
        let ok = set_startup_task(enable);
        if ok {
            self.startup_enabled.store(enable, Ordering::Relaxed);
        }
        ok
    }

    pub fn dashboard_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.cfg.http_port)
    }
}

pub struct ServerHandles {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl ServerHandles {
    pub fn start(app: Arc<SharedApp>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();

        // 1. WebSocket server (accept + broadcast threads)
        let ws_clients: Arc<Mutex<Vec<WebSocket<TcpStream>>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let a = Arc::clone(&app);
            let f = Arc::clone(&stop);
            let clients = Arc::clone(&ws_clients);
            if let Ok(h) = thread::Builder::new()
                .name("ws-accept".into())
                .spawn(move || run_ws_accept(a, clients, f))
            {
                threads.push(h);
            }
        }
        {
            let a = Arc::clone(&app);
            let f = Arc::clone(&stop);
            let clients = Arc::clone(&ws_clients);
            if let Ok(h) = thread::Builder::new()
                .name("ws-broadcast".into())
                .spawn(move || run_ws_broadcast(a, clients, f))
            {
                threads.push(h);
            }
        }

        // 2. HTTP server
        {
            let a = Arc::clone(&app);
            let f = Arc::clone(&stop);
            if let Ok(h) = thread::Builder::new()
                .name("http-server".into())
                .spawn(move || run_http_server(a, f))
            {
                threads.push(h);
            }
        }

        Self { stop, threads }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
    }
}

impl Drop for ServerHandles {
    fn drop(&mut self) {
        self.stop();
    }
}

// ─── WebSocket Server ─────────────────────────────────────────────────────────

fn run_ws_accept(
    app: Arc<SharedApp>,
    clients: Arc<Mutex<Vec<WebSocket<TcpStream>>>>,
    stop: Arc<AtomicBool>,
) {
    let bind = format!("{}:{}", app.cfg.ws_bind_address, app.cfg.web_socket_port);
    let Ok(listener) = TcpListener::bind(&bind) else {
        return;
    };
    let _ = listener.set_nonblocking(true);

    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_nodelay(true);
                if let Ok(ws) = accept(stream) {
                    if let Ok(mut list) = clients.lock() {
                        list.push(ws);
                        app.ws_clients_count.store(list.len(), Ordering::Relaxed);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(80));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn run_ws_broadcast(
    app: Arc<SharedApp>,
    clients: Arc<Mutex<Vec<WebSocket<TcpStream>>>>,
    stop: Arc<AtomicBool>,
) {
    let interval = Duration::from_millis(app.cfg.broadcast_interval_ms.max(150));
    while !stop.load(Ordering::Relaxed) {
        thread::sleep(interval);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if app.ws_clients_count.load(Ordering::Relaxed) == 0 {
            continue;
        }
        let payload = app.build_telemetry();
        let Ok(json) = serde_json::to_string(&payload) else {
            continue;
        };
        if let Ok(mut list) = clients.lock() {
            list.retain_mut(|ws| ws.send(Message::Text(json.clone())).is_ok());
            app.ws_clients_count.store(list.len(), Ordering::Relaxed);
        }
    }

    if let Ok(mut list) = clients.lock() {
        for ws in list.iter_mut() {
            let _ = ws.close(None);
        }
        list.clear();
        app.ws_clients_count.store(0, Ordering::Relaxed);
    }
}

// ─── Minimal HTTP/1.1 Server ──────────────────────────────────────────────────

fn run_http_server(app: Arc<SharedApp>, stop: Arc<AtomicBool>) {
    let bind = format!("127.0.0.1:{}", app.cfg.http_port);
    let Ok(listener) = TcpListener::bind(&bind) else {
        return;
    };
    let _ = listener.set_nonblocking(true);

    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let a = Arc::clone(&app);
                thread::spawn(move || handle_http_conn(stream, a));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn handle_http_conn(mut stream: TcpStream, app: Arc<SharedApp>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    let mut req_buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let mut header_end = None;

    while req_buf.len() < 65_536 {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                req_buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = find_header_end(&req_buf) {
                    header_end = Some(pos);
                    break;
                }
            }
            Err(_) => return,
        }
    }

    let Some(hdr_end) = header_end else {
        return;
    };
    let hdr_str = String::from_utf8_lossy(&req_buf[..hdr_end]);
    let mut lines = hdr_str.lines();
    let Some(req_line) = lines.next() else {
        return;
    };
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let raw_path = parts.next().unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or("/");

    let mut content_len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0).min(65_536);
            }
        }
    }

    let body_start = hdr_end + 4;
    let mut body = req_buf[body_start..].to_vec();
    while body.len() < content_len {
        let to_read = (content_len - body.len()).min(chunk.len());
        match stream.read(&mut chunk[..to_read]) {
            Ok(0) | Err(_) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(content_len);

    if method == "OPTIONS" {
        write_response(&mut stream, "204 No Content", "text/plain", b"");
        return;
    }

    match (method, path) {
        ("GET", "/api/telemetry") => {
            let payload = app.build_telemetry();
            let json = serde_json::to_vec(&payload).unwrap_or_else(|_| b"{}".to_vec());
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &json);
        }
        ("GET", "/api/pln") => {
            let s = app.settings.lock().map(|g| g.clone()).unwrap_or_default();
            let json = serde_json::to_vec(&json!({
                "rate": s.pln_rate,
                "hours": s.pln_hours,
                "days": s.pln_days,
                "tier": s.pln_tier,
                "label": s.pln_label,
            }))
            .unwrap_or_default();
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &json);
        }
        ("POST", "/api/pln") => {
            if let Ok(v) = serde_json::from_slice::<Value>(&body) {
                let rate = v.get("rate").and_then(|x| x.as_f64()).unwrap_or(1352.0);
                let hours = v.get("hours").and_then(|x| x.as_i64()).unwrap_or(8) as i32;
                let days = v.get("days").and_then(|x| x.as_i64()).unwrap_or(30) as i32;
                let tier = v
                    .get("tier")
                    .and_then(|x| x.as_str())
                    .unwrap_or("custom")
                    .to_string();
                let label = v
                    .get("label")
                    .and_then(|x| x.as_str())
                    .unwrap_or("Custom")
                    .to_string();
                app.update_pln(rate, hours, days, tier, label);
                write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
            } else {
                write_response(&mut stream, "400 Bad Request", "application/json", br#"{"ok":false}"#);
            }
        }
        ("GET", "/api/settings") => {
            let s = app.settings.lock().map(|g| g.clone()).unwrap_or_default();
            let json = serde_json::to_vec(&json!({
                "mode": s.mode,
                "rtssOsdEnabled": s.rtss_osd_enabled,
                "rtssStyle": s.rtss_style,
                "startupEnabled": app.startup_enabled.load(Ordering::Relaxed),
                "billingCycleStartDay": s.billing_cycle_start_day,
                "wsClientCount": app.ws_clients_count.load(Ordering::Relaxed),
                "deviceType": s.device_type,
                "osd": s.osd,
            }))
            .unwrap_or_default();
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &json);
        }
        ("POST", "/api/settings") => {
            if let Ok(v) = serde_json::from_slice::<Value>(&body) {
                let action = v.get("action").and_then(|x| x.as_str()).unwrap_or("");
                match action {
                    "setMode" => {
                        if let Some(m) = v.get("value").and_then(|x| x.as_str()) {
                            if let Ok(mut s) = app.settings.lock() {
                                s.mode = m.to_string();
                                save_user_settings(&s);
                            }
                        }
                    }
                    "toggleRtssOsd" => {
                        let en = v.get("value").and_then(|x| x.as_bool()).unwrap_or(true);
                        app.set_rtss_enabled(en);
                    }
                    "setRtssStyle" => {
                        let st = v
                            .get("value")
                            .and_then(|x| x.as_str())
                            .unwrap_or("FullAllInOne");
                        app.set_rtss_style(RtssOsdStyle::parse(st));
                    }
                    "toggleStartup" => {
                        let en = v.get("value").and_then(|x| x.as_bool()).unwrap_or(false);
                        let _ = app.toggle_startup(en);
                    }
                    "setBillingCycleDay" => {
                        let d = v.get("value").and_then(|x| x.as_u64()).unwrap_or(1) as u32;
                        app.set_billing_day(d);
                    }
                    "setDeviceType" => {
                        let dt = v.get("value").and_then(|x| x.as_str()).unwrap_or("Auto");
                        app.set_device_type(dt);
                    }
                    "setOsdOptions" => {
                        if let Some(val) = v.get("value") {
                            if let Ok(opts) = serde_json::from_value::<OsdOptions>(val.clone()) {
                                app.set_osd_options(opts);
                            }
                        }
                    }
                    _ => {}
                }
                write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
            } else {
                write_response(&mut stream, "400 Bad Request", "application/json", br#"{"ok":false}"#);
            }
        }
        _ => {
            let s = app.settings.lock().map(|g| g.clone()).unwrap_or_default();
            let pln_json = serde_json::to_string(&json!({
                "rate": s.pln_rate,
                "hours": s.pln_hours,
                "days": s.pln_days,
                "tier": s.pln_tier,
                "label": s.pln_label,
                "billingDay": s.billing_cycle_start_day,
            }))
            .unwrap_or_else(|_| "{}".into())
            .replace('\'', "\\'");

            let ws_port = app.cfg.web_socket_port.to_string();
            let html = EMBEDDED_DASHBOARD
                .replace("{{{plnJson}}}", &pln_json)
                .replace("{{{_wsPort}}}", &ws_port)
                .replace("{{_wsPort}}", &ws_port);
            write_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                html.as_bytes(),
            );
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

// ─── Windows Task Scheduler Startup Helper ────────────────────────────────────

pub fn is_startup_task_enabled() -> bool {
    Command::new("schtasks.exe")
        .args(["/Query", "/TN", TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn set_startup_task(enable: bool) -> bool {
    if enable {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let tr = format!("\"{}\"", exe.display());
        // Try HIGHEST first (if elevated), fall back to LIMITED for non-admin users.
        let ok = Command::new("schtasks.exe")
            .args([
                "/Create", "/SC", "ONLOGON", "/TN", TASK_NAME, "/TR", &tr, "/RL", "HIGHEST", "/F",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            return true;
        }
        Command::new("schtasks.exe")
            .args(["/Create", "/SC", "ONLOGON", "/TN", TASK_NAME, "/TR", &tr, "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    } else {
        Command::new("schtasks.exe")
            .args(["/Delete", "/TN", TASK_NAME, "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
}
