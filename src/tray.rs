//! Pure Win32 system tray icon & context menu (zero UI framework / WebView2 overhead).

use crate::models::RtssOsdStyle;
use crate::server::SharedApp;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DispatchMessageW, GetCursorPos, GetMessageW, KillTimer,
    LoadIconW, LookupIconIdFromDirectoryEx, PostQuitMessage, RegisterClassW, SetForegroundWindow,
    SetTimer, TrackPopupMenu, TranslateMessage, HICON, IDI_APPLICATION, LR_DEFAULTCOLOR,
    MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SW_SHOWNORMAL,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_APP, WM_COMMAND, WM_DESTROY, WM_ENDSESSION,
    WM_LBUTTONDBLCLK, WM_QUERYENDSESSION, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
};

const EMBEDDED_ICO: &[u8] = include_bytes!("../assets/AppIcon.ico");

const WM_TRAYICON: u32 = WM_APP + 1;
const TIMER_STATUS_ID: usize = 1;

const ID_OPEN_DASHBOARD: usize = 1001;
const ID_OPEN_STREAM: usize = 1005;
const ID_OPEN_PORTRAIT: usize = 1004;
const ID_OPEN_BROWSER: usize = 1003;
const ID_TOGGLE_RTSS: usize = 1002;
const ID_STYLE_FULL: usize = 1010;
const ID_STYLE_HBAR: usize = 1011;
const ID_STYLE_STACKED: usize = 1012;
const ID_STYLE_MINIMAL: usize = 1013;
const ID_STYLE_VERTICAL: usize = 1014;
const ID_TOGGLE_STARTUP: usize = 1020;
const ID_EXIT: usize = 1099;

static TRAY_APP: OnceLock<Arc<SharedApp>> = OnceLock::new();

pub fn open_url_in_browser(url: &str) {
    unsafe {
        let op = to_wide("open");
        let target = to_wide(url);
        ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Opens the dashboard in a clean chromeless Edge/Chrome `--app` window (no tabs/URL bar)
/// with an isolated profile so closing the window reclaims 100% of browser RAM.
pub fn open_dashboard_app_window(url: &str) {
    open_app_window_sized(url, 1280, 720, "AppWindow");
}

pub fn open_stream_app_window(url: &str) {
    open_app_window_sized(&format!("{url}/stream"), 1080, 520, "AppWindowStream");
}

pub fn open_portrait_app_window(url: &str) {
    open_app_window_sized(&format!("{url}/portrait"), 540, 960, "AppWindowPortrait");
}

fn open_app_window_sized(url: &str, width: u32, height: u32, profile_name: &str) {
    let candidates = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ];
    let profile_dir = crate::models::app_data_dir().join(profile_name);
    let app_arg = format!("--app={url}");
    let size_arg = format!("--window-size={width},{height}");
    let profile_arg = format!("--user-data-dir={}", profile_dir.display());

    for bin in candidates {
        if std::path::Path::new(bin).exists() {
            let spawned = std::process::Command::new(bin)
                .args([
                    &app_arg,
                    &size_arg,
                    &profile_arg,
                    "--force-dark-mode",
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--disable-background-timer-throttling",
                    "--disable-backgrounding-occluded-windows",
                    "--disable-renderer-backgrounding",
                    "--disable-features=CalculateNativeWinOcclusion",
                ])
                .spawn();
            if spawned.is_ok() {
                return;
            }
        }
    }
    open_url_in_browser(url);
}

pub fn run_tray_loop(app: Arc<SharedApp>) {
    let _ = TRAY_APP.set(Arc::clone(&app));

    unsafe {
        let hinstance = GetModuleHandleW(ptr::null());
        let class_name = to_wide("LegaxyyFpsRustTray");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name.as_ptr(),
            ..zeroed()
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            hinstance,
            ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }

        let icon = load_embedded_icon().unwrap_or_else(|| LoadIconW(ptr::null_mut(), IDI_APPLICATION));

        let mut nid: NOTIFYICONDATAW = zeroed();
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAYICON;
        nid.hIcon = icon;
        write_tip(&mut nid.szTip, "LegaxyyFPS (Rust) — Starting...");
        Shell_NotifyIconW(NIM_ADD, &nid);

        SetTimer(hwnd, TIMER_STATUS_ID, 2000, None);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        KillTimer(hwnd, TIMER_STATUS_ID);
        Shell_NotifyIconW(NIM_DELETE, &nid);
        if !icon.is_null() {
            DestroyIcon(icon);
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAYICON => {
            let ev = (lparam as u32) & 0xFFFF;
            if ev == WM_LBUTTONDBLCLK {
                if let Some(app) = TRAY_APP.get() {
                    open_dashboard_app_window(&app.dashboard_url());
                }
            } else if ev == WM_RBUTTONUP {
                show_context_menu(hwnd);
            }
            0
        }
        WM_TIMER if wparam == TIMER_STATUS_ID => {
            update_tooltip(hwnd);
            0
        }
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            if let Some(app) = TRAY_APP.get() {
                match id {
                    ID_OPEN_DASHBOARD => open_dashboard_app_window(&app.dashboard_url()),
                    ID_OPEN_STREAM => open_stream_app_window(&app.dashboard_url()),
                    ID_OPEN_PORTRAIT => open_portrait_app_window(&app.dashboard_url()),
                    ID_OPEN_BROWSER => open_url_in_browser(&app.dashboard_url()),
                    ID_TOGGLE_RTSS => {
                        let cur = app
                            .settings
                            .lock()
                            .map(|s| s.rtss_osd_enabled)
                            .unwrap_or(true);
                        app.set_rtss_enabled(!cur);
                    }
                    ID_STYLE_FULL => app.set_rtss_style(RtssOsdStyle::FullAllInOne),
                    ID_STYLE_VERTICAL => app.set_rtss_style(RtssOsdStyle::VerticalList),
                    ID_STYLE_HBAR => app.set_rtss_style(RtssOsdStyle::HorizontalBar),
                    ID_STYLE_STACKED => app.set_rtss_style(RtssOsdStyle::StackedBlock),
                    ID_STYLE_MINIMAL => app.set_rtss_style(RtssOsdStyle::Minimal),
                    ID_TOGGLE_STARTUP => {
                        let cur = app.startup_enabled.load(Ordering::Relaxed);
                        let _ = app.toggle_startup(!cur);
                    }
                    ID_EXIT => {
                        app.energy.flush();
                        PostQuitMessage(0);
                    }
                    _ => {}
                }
            }
            0
        }
        WM_QUERYENDSESSION => {
            if let Some(app) = TRAY_APP.get() {
                app.energy.flush();
            }
            1
        }
        WM_ENDSESSION => {
            if wparam != 0 {
                if let Some(app) = TRAY_APP.get() {
                    app.energy.flush();
                }
                crate::rtss::clear_osd();
                PostQuitMessage(0);
            }
            0
        }
        WM_DESTROY => {
            if let Some(app) = TRAY_APP.get() {
                app.energy.flush();
            }
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn update_tooltip(hwnd: HWND) {
    let Some(app) = TRAY_APP.get() else { return };
    let hw = app.hw.snapshot();
    let pwr = app.power.compute(&hw);
    let w = pwr.total_w.unwrap_or(0.0);
    let mark = if pwr.is_estimate { "~" } else { "" };
    let clients = app.ws_clients_count.load(Ordering::Relaxed);
    let tip = format!("LegaxyyFPS • {mark}{w:.1}W | {clients} client(s)");

    let mut nid: NOTIFYICONDATAW = zeroed();
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_TIP;
    write_tip(&mut nid.szTip, &tip);
    Shell_NotifyIconW(NIM_MODIFY, &nid);
}

unsafe fn show_context_menu(hwnd: HWND) {
    let Some(app) = TRAY_APP.get() else { return };
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }

    let hw = app.hw.snapshot();
    let pwr = app.power.compute(&hw);
    let w = pwr.total_w.unwrap_or(0.0);
    let mark = if pwr.is_estimate { "~" } else { "" };
    let clients = app.ws_clients_count.load(Ordering::Relaxed);
    let s = app.settings.lock().map(|g| g.clone()).unwrap_or_default();
    let startup = app.startup_enabled.load(Ordering::Relaxed);
    let cur_style = RtssOsdStyle::parse(&s.rtss_style);

    let status_txt = format!(
        "Running ({}) • {mark}{w:.1} W | {clients} client(s)",
        hw.gpu_backend
    );
    append_item(menu, MF_STRING | MF_GRAYED, 0, &status_txt);
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    append_item(menu, MF_STRING, ID_OPEN_DASHBOARD, "Buka Dashboard 16:9 (App Window)");
    append_item(menu, MF_STRING, ID_OPEN_STREAM, "Buka Mode Stream Big-Font (TikTok Top)");
    append_item(menu, MF_STRING, ID_OPEN_PORTRAIT, "Buka Portrait 9:16 Penuh");
    append_item(menu, MF_STRING, ID_OPEN_BROWSER, "Buka di Browser Biasa");
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    append_item(
        menu,
        MF_STRING | check_flag(s.rtss_osd_enabled),
        ID_TOGGLE_RTSS,
        "RTSS In-Game OSD",
    );
    append_item(
        menu,
        MF_STRING | check_flag(cur_style == RtssOsdStyle::FullAllInOne),
        ID_STYLE_FULL,
        "  Gaya: Lengkap (All-In-One)",
    );
    append_item(
        menu,
        MF_STRING | check_flag(cur_style == RtssOsdStyle::VerticalList),
        ID_STYLE_VERTICAL,
        "  Gaya: Vertikal (ala Afterburner)",
    );
    append_item(
        menu,
        MF_STRING | check_flag(cur_style == RtssOsdStyle::HorizontalBar),
        ID_STYLE_HBAR,
        "  Gaya: Baris Horizontal",
    );
    append_item(
        menu,
        MF_STRING | check_flag(cur_style == RtssOsdStyle::StackedBlock),
        ID_STYLE_STACKED,
        "  Gaya: Kotak Bertumpuk",
    );
    append_item(
        menu,
        MF_STRING | check_flag(cur_style == RtssOsdStyle::Minimal),
        ID_STYLE_MINIMAL,
        "  Gaya: Minimalis",
    );
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    append_item(
        menu,
        MF_STRING | check_flag(startup),
        ID_TOGGLE_STARTUP,
        "Jalankan saat Startup",
    );
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    append_item(menu, MF_STRING, ID_EXIT, "Keluar");

    let mut pt: POINT = zeroed();
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, 0, hwnd, ptr::null());
    DestroyMenu(menu);
}

#[inline]
fn check_flag(b: bool) -> u32 {
    if b { MF_CHECKED } else { MF_UNCHECKED }
}

unsafe fn append_item(menu: windows_sys::Win32::UI::WindowsAndMessaging::HMENU, flags: u32, id: usize, text: &str) {
    let w = to_wide(text);
    AppendMenuW(menu, flags, id, w.as_ptr());
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn write_tip(dst: &mut [u16; 128], text: &str) {
    dst.fill(0);
    for (i, u) in text.encode_utf16().take(127).enumerate() {
        dst[i] = u;
    }
}

/// Decodes the embedded .ico bytes directly into a 32x32 Win32 HICON without external files.
unsafe fn load_embedded_icon() -> Option<HICON> {
    if EMBEDDED_ICO.len() < 22 {
        return None;
    }
    let count = u16::from_le_bytes([EMBEDDED_ICO[4], EMBEDDED_ICO[5]]) as usize;
    if count == 0 || EMBEDDED_ICO.len() < 6 + count * 16 {
        return None;
    }
    // Find best 32x32 (or largest <= 48x48) entry from the ICO directory.
    let mut best: Option<(usize, usize, u32)> = None;
    for i in 0..count {
        let base = 6 + i * 16;
        let w = if EMBEDDED_ICO[base] == 0 { 256 } else { EMBEDDED_ICO[base] as u32 };
        let size = u32::from_le_bytes([
            EMBEDDED_ICO[base + 8],
            EMBEDDED_ICO[base + 9],
            EMBEDDED_ICO[base + 10],
            EMBEDDED_ICO[base + 11],
        ]) as usize;
        let off = u32::from_le_bytes([
            EMBEDDED_ICO[base + 12],
            EMBEDDED_ICO[base + 13],
            EMBEDDED_ICO[base + 14],
            EMBEDDED_ICO[base + 15],
        ]) as usize;
        if off + size > EMBEDDED_ICO.len() {
            continue;
        }
        let score = if w == 32 { 1000 } else if w <= 48 { w } else { 10 };
        if best.map(|b| score > b.2).unwrap_or(true) {
            best = Some((off, size, score));
        }
    }
    let _ = LookupIconIdFromDirectoryEx; // referenced only if resource-backed
    let (off, size, _) = best?;
    let hicon = CreateIconFromResourceEx(
        EMBEDDED_ICO.as_ptr().add(off),
        size as u32,
        1,
        0x0003_0000,
        32,
        32,
        LR_DEFAULTCOLOR,
    );
    if hicon.is_null() { None } else { Some(hicon) }
}
