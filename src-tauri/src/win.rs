//! Thin Win32 helpers. All coordinates here are physical pixels
//! (the process is per-monitor DPI aware v2, set up by tao).

use std::collections::HashMap;
use windows::core::BOOL;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO,
    MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Globalization::{GetLocaleInfoW, LOCALE_SENGLISHLANGUAGENAME, LOCALE_SISO639LANGNAME, LOCALE_SISO639LANGNAME2};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, GetKeyboardLayoutList, SendInput, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RWIN, VK_SPACE,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUERY_USER_NOTIFICATION_STATE, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EnumWindows, GetWindowTextLengthW, IsIconic, IsWindowVisible, ASFW_ANY,
    WS_EX_TRANSPARENT, WS_THICKFRAME,
    GetClassNameW, GetCursorPos, GetGUIThreadInfo, GetWindowThreadProcessId, PostMessageW, GUITHREADINFO, WM_INPUTLANGCHANGEREQUEST, GetForegroundWindow, SetForegroundWindow, GetWindowLongPtrW, GetWindowLongW,
    GetWindowRect, IsZoomed, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE,
    GWL_STYLE, HWND_TOPMOST, MONITORINFOF_PRIMARY, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, WS_CAPTION, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// GDI device name, e.g. `\\.\DISPLAY1`.
    pub device: String,
    /// EDID name, e.g. `ARZOPA`. Empty if unknown.
    pub friendly: String,
    pub primary: bool,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub scale: f64,
}

impl Monitor {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn same_rect(&self, r: &RECT) -> bool {
        self.left == r.left && self.top == r.top && self.right == r.right && self.bottom == r.bottom
    }
}

/// A NUL-terminated UTF-16 buffer as a String.
pub fn wide_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// All active monitors, sorted left to right (then top to bottom).
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn proc(hmon: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<Monitor>);
        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut info as *mut _ as *mut MONITORINFO).as_bool() {
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let r = info.monitorInfo.rcMonitor;
            list.push(Monitor {
                device: wide_to_string(&info.szDevice),
                friendly: String::new(),
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
                scale: dx as f64 / 96.0,
            });
        }
        BOOL(1)
    }

    let mut list: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(proc), LPARAM(&mut list as *mut _ as isize));
    }
    let names = friendly_names();
    for m in &mut list {
        if let Some(n) = names.get(&m.device) {
            m.friendly = n.clone();
        }
    }
    list.sort_by_key(|m| (m.left, m.top));
    list
}

/// Maps GDI device names to monitor EDID names via the DisplayConfig API.
fn friendly_names() -> HashMap<String, String> {
    let mut out = HashMap::new();
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
            return out;
        }
        let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![std::mem::zeroed(); np as usize];
        let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![std::mem::zeroed(); nm as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut np,
            paths.as_mut_ptr(),
            &mut nm,
            modes.as_mut_ptr(),
            None,
        )
        .is_err()
        {
            return out;
        }
        for path in &paths[..np as usize] {
            let mut src: DISPLAYCONFIG_SOURCE_DEVICE_NAME = std::mem::zeroed();
            src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            src.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            src.header.adapterId = path.sourceInfo.adapterId;
            src.header.id = path.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut src.header) != 0 {
                continue;
            }
            let mut tgt: DISPLAYCONFIG_TARGET_DEVICE_NAME = std::mem::zeroed();
            tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            tgt.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            tgt.header.adapterId = path.targetInfo.adapterId;
            tgt.header.id = path.targetInfo.id;
            if DisplayConfigGetDeviceInfo(&mut tgt.header) != 0 {
                continue;
            }
            out.insert(
                wide_to_string(&src.viewGdiDeviceName),
                wide_to_string(&tgt.monitorFriendlyDeviceName),
            );
        }
    }
    out
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok()? };
    Some((p.x, p.y))
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

/// Overlays allowed to take keyboard focus right now (the launcher while it's open).
static ACTIVATABLE: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());

fn activatable(h: HWND) -> bool {
    ACTIVATABLE.lock().unwrap().contains(&(h.0 as isize))
}

/// Lets an overlay take keyboard focus (`on`), or makes it non-activating again.
pub fn set_activatable(h: isize, on: bool) {
    {
        let mut list = ACTIVATABLE.lock().unwrap();
        list.retain(|&x| x != h);
        if on {
            list.push(h);
        }
    }
    apply_overlay_style(h);
}

/// Brings an overlay to the foreground (we just got the hotkey or click, so we may).
pub fn focus(h: isize) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, PeekMessageW, MSG, PM_NOREMOVE};
    unsafe {
        let w = hwnd(h);
        // Windows only lets the app in front hand the foreground over: borrow its
        // input queue for the switch (this thread needs a message queue for that).
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let me = GetCurrentThreadId();
        let front = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let attached = front != 0 && front != me && AttachThreadInput(me, front, true).as_bool();
        let _ = SetForegroundWindow(w);
        if attached {
            let _ = AttachThreadInput(me, front, false);
        }
        if GetForegroundWindow() != w {
            use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP, VK_MENU};
            keybd_event(VK_MENU.0 as u8, 0, Default::default(), 0);
            keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_KEYUP, 0);
            let _ = SetForegroundWindow(w);
        }
    }
}

/// The window in front, to give the foreground back to.
pub fn foreground() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

/// Gives the foreground back to `h` (the app that had it before the launcher), or,
/// when that's gone or no longer an app window someone works in (hidden Search,
/// minimized...), to the front-most app window. Never to one of `ours`.
pub fn restore_foreground(h: isize, ours: &[isize]) {
    let target = Some(hwnd(h)).filter(|&w| is_app_window(w, ours)).or_else(|| top_app_window(ours));
    if let Some(w) = target {
        unsafe {
            let _ = SetForegroundWindow(w);
        }
    }
}

/// Window-frame style bits an overlay must not have (see `style_guard`).
use windows::Win32::UI::WindowsAndMessaging::{SWP_FRAMECHANGED, SWP_NOZORDER, WS_POPUP};

const FRAME_BITS: u32 = WS_CAPTION.0
    | windows::Win32::UI::WindowsAndMessaging::WS_SYSMENU.0
    | windows::Win32::UI::WindowsAndMessaging::WS_MINIMIZEBOX.0
    | windows::Win32::UI::WindowsAndMessaging::WS_MAXIMIZEBOX.0
    | WS_THICKFRAME.0;

/// Brings back an overlay something minimized anyway.
pub fn unminimize(h: isize) -> bool {
    unsafe {
        if IsIconic(hwnd(h)).as_bool() {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(
                hwnd(h),
                windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
            );
            return true;
        }
    }
    false
}

/// WebView2 flags for Kasumi's web windows (settings, setup, notes: they share one
/// browser process, so they must match). wry's defaults, plus: all pages are one
/// site, so they share one renderer process instead of one each (~70 MB each).
pub const BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --process-per-site";

/// No activation on click, no taskbar / alt-tab entry, no frame (unminimizable).
pub fn apply_overlay_style(h: isize) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd(h), GWL_STYLE);
        let bare = (style & !(FRAME_BITS as isize)) | WS_POPUP.0 as isize;
        if bare != style {
            SetWindowLongPtrW(hwnd(h), GWL_STYLE, bare);
            // Have Windows recompute the (now absent) frame.
            let _ = SetWindowPos(
                hwnd(h),
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
        let ex = GetWindowLongPtrW(hwnd(h), GWL_EXSTYLE);
        let mut want = (ex | (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0) as isize) & !(WS_EX_APPWINDOW.0 as isize);
        if activatable(hwnd(h)) {
            want &= !(WS_EX_NOACTIVATE.0 as isize);
        }
        if want != ex {
            SetWindowLongPtrW(hwnd(h), GWL_EXSTYLE, want);
        }
    }
}

pub fn allow_foreground() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

pub fn raise_topmost(h: isize) {
    unsafe {
        let _ = SetWindowPos(
            hwnd(h),
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_ASYNCWINDOWPOS,
        );
    }
}

/// Processes that host Windows shell UI rather than apps.
const SHELL_PROCESSES: &[&str] = &[
    "explorer.exe",
    "shellexperiencehost.exe",
    "startmenuexperiencehost.exe",
    "searchhost.exe",
    "searchapp.exe",
    "textinputhost.exe",
    "lockapp.exe",
    "shellhost.exe",
];

/// Lower-case executable name of the process owning `hwnd` ("" if unknown).
pub fn window_process(hwnd: HWND) -> String {
    process_path(window_pid(hwnd))
        .and_then(|p| p.rsplit(['\\', '/']).next().map(str::to_lowercase))
        .unwrap_or_default()
}

/// Screen-capture tools: their overlay covers the screen while you pick an area.
const CAPTURE_PROCESSES: &[&str] = &[
    "snippingtool.exe",
    "screenclippinghost.exe",
    "sharex.exe",
    "greenshot.exe",
    "lightshot.exe",
    "flameshot.exe",
    "powertoys.textextractor.exe",
    "powertoys.measuretoolui.exe",
    "powertoys.colorpickerui.exe",
];

/// While a screen-capture tool's overlay is in front (Snipping Tool's Win+Shift+S...):
/// the monitors it covers (one window over them all, or one per monitor). Only the
/// area picker counts: a frameless window that takes the clicks, not the tool's own
/// window (even maximized) or the click-through border it draws while recording.
pub fn capture_overlay() -> Vec<RECT> {
    unsafe extern "system" fn proc(h: HWND, data: LPARAM) -> BOOL {
        let (pid, list) = &mut *(data.0 as *mut (u32, Vec<RECT>));
        let picker = || {
            let style = GetWindowLongW(h, GWL_STYLE) as u32;
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            !IsZoomed(h).as_bool()
                && style & (WS_CAPTION.0 | WS_THICKFRAME.0) == 0
                && ex & WS_EX_TRANSPARENT.0 == 0
        };
        if window_pid(h) == *pid && IsWindowVisible(h).as_bool() && picker() {
            let mut r = RECT::default();
            if GetWindowRect(h, &mut r).is_ok() {
                list.push(r);
            }
        }
        BOOL(1)
    }
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() || !CAPTURE_PROCESSES.contains(&window_process(fg).as_str()) {
        return Vec::new();
    }
    let mut state: (u32, Vec<RECT>) = (window_pid(fg), Vec::new());
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut state as *mut _ as isize));
    }
    monitors()
        .into_iter()
        .filter(|m| state.1.iter().any(|r| r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom))
        .map(|m| RECT { left: m.left, top: m.top, right: m.right, bottom: m.bottom })
        .collect()
}

/// The rect of the monitor a window is (mostly) on.
fn monitor_rect(h: HWND) -> Option<RECT> {
    unsafe {
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool().then_some(mi.rcMonitor)
    }
}

fn is_desktop_class(class: &str) -> bool {
    matches!(class, "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// The monitors a fullscreen app fills, with why. The foreground window decides for
/// its own monitor; every other monitor goes by its front-most app window, so an app
/// fullscreen there counts too while you work on another screen.
pub fn fullscreen_monitors(ours: &[isize]) -> Vec<(RECT, String)> {
    let fg = unsafe { GetForegroundWindow() };
    let mut out = Vec::new();
    // The desktop and taskbar span or belong to no one screen: they decide for none.
    let decided = (!fg.is_invalid() && !is_desktop_class(&class_name(fg))).then(|| monitor_rect(fg)).flatten();
    if let Some(r) = fullscreen_foreground(fg, ours) {
        out.push(r);
    }
    for (mr, h) in front_windows(ours) {
        if Some(mr) == decided || out.iter().any(|(r, _)| *r == mr) {
            continue;
        }
        if let Some(why) = fills_monitor(h, &mr, None) {
            out.push((mr, format!("{why} (not in front)")));
        }
    }
    out
}

/// Per monitor, the front-most window someone could be using there (z-order): not
/// ours, the shell, a tool / click-through / owned window, or an always-on-top one
/// that doesn't cover the monitor (a picture-in-picture video, an overlay).
fn front_windows(ours: &[isize]) -> Vec<(RECT, HWND)> {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindow, GW_OWNER, WS_EX_TOPMOST};
    unsafe extern "system" fn proc(h: HWND, data: LPARAM) -> BOOL {
        (*(data.0 as *mut Vec<HWND>)).push(h);
        BOOL(1)
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut all as *mut _ as isize));
    }
    // Kasumi's other windows too (the notification centre's veil covers a monitor).
    let own = std::process::id();
    let mut out: Vec<(RECT, HWND)> = Vec::new();
    for h in all {
        unsafe {
            if ours.contains(&(h.0 as isize)) || !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() || window_pid(h) == own {
                continue;
            }
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0) != 0 {
                continue;
            }
            if GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) && ex & WS_EX_APPWINDOW.0 == 0 {
                continue;
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
            if cloaked != 0 || is_desktop_class(&class_name(h)) {
                continue;
            }
            let Some(mr) = monitor_rect(h) else { continue };
            if out.iter().any(|(r, _)| *r == mr) {
                continue; // that monitor has its front window already
            }
            let mut wr = RECT::default();
            if GetWindowRect(h, &mut wr).is_err() || wr.right <= wr.left || wr.bottom <= wr.top {
                continue;
            }
            let covers = wr.left <= mr.left && wr.top <= mr.top && wr.right >= mr.right && wr.bottom >= mr.bottom;
            if ex & WS_EX_TOPMOST.0 != 0 && !covers {
                continue;
            }
            if SHELL_PROCESSES.contains(&window_process(h).as_str()) {
                continue;
            }
            out.push((mr, h));
        }
    }
    out
}

/// If the foreground window is fullscreen (or a D3D exclusive / presentation app
/// is running), the rect of the monitor it occupies.
fn fullscreen_foreground(fg: HWND, ours: &[isize]) -> Option<(RECT, String)> {
    unsafe {
        if fg.is_invalid() || ours.contains(&(fg.0 as isize)) {
            return None;
        }
        let class = class_name(fg);
        if is_desktop_class(&class) {
            return None;
        }
        // Windows' own shell surfaces (Alt+Tab switcher, Start, Search, flyouts,
        // notification center) cover the screen without being fullscreen apps.
        if SHELL_PROCESSES.contains(&window_process(fg).as_str()) {
            return None;
        }
        let mr = monitor_rect(fg)?;

        // Windows' own view (what hides its taskbar): this asks Explorer, so poll it
        // gently (the rect check below is local).
        static LAST: std::sync::Mutex<Option<(std::time::Instant, Option<QUERY_USER_NOTIFICATION_STATE>)>> =
            std::sync::Mutex::new(None);
        let state = {
            let mut last = LAST.lock().unwrap();
            match *last {
                Some((at, s)) if at.elapsed() < std::time::Duration::from_secs(1) => s,
                _ => {
                    let s = SHQueryUserNotificationState().ok();
                    *last = Some((std::time::Instant::now(), s));
                    s
                }
            }
        };
        if state == Some(QUNS_RUNNING_D3D_FULL_SCREEN) || state == Some(QUNS_PRESENTATION_MODE) {
            return Some((mr, format!("exclusive fullscreen / presentation ({class})")));
        }
        fills_monitor(fg, &mr, state).map(|why| (mr, why))
    }
}

/// Whether a window fills monitor `mr` the way a fullscreen app does (`state`:
/// Windows' notification state, known for the foreground window only).
fn fills_monitor(h: HWND, mr: &RECT, state: Option<QUERY_USER_NOTIFICATION_STATE>) -> Option<String> {
    unsafe {
        let mr = *mr;
        let class = class_name(h);
        let style = GetWindowLongW(h, GWL_STYLE) as u32;
        let mut wr = RECT::default();
        GetWindowRect(h, &mut wr).ok()?;
        // A maximized normal window can cover the monitor when the taskbar is hidden;
        // that is not fullscreen: it overhangs the monitor by its frame. A browser's
        // fullscreen (Firefox / Zen, F11 or a video) stays "maximized" but drops its
        // title bar and fits the monitor exactly; Windows may also say so (busy), though
        // not while Explorer's taskbar is hidden.
        let fits = wr.left == mr.left && wr.top == mr.top && wr.right == mr.right && wr.bottom == mr.bottom;
        let zoomed = IsZoomed(h).as_bool();
        if zoomed && state != Some(QUNS_BUSY) && !(fits && style & WS_CAPTION.0 != WS_CAPTION.0) {
            return None;
        }
        // Apps that draw their own title bar (FL Studio...) have no caption either, but
        // keep the resizing frame; going fullscreen drops it (browsers, players, games).
        if style & WS_CAPTION.0 == WS_CAPTION.0 || style & WS_THICKFRAME.0 != 0 {
            return None;
        }
        let covers = wr.left <= mr.left && wr.top <= mr.top && wr.right >= mr.right && wr.bottom >= mr.bottom;
        covers.then(|| {
            format!(
                "{class} ({}) covers monitor ({},{},{},{}), style {style:08X}{}",
                window_process(h),
                wr.left,
                wr.top,
                wr.right,
                wr.bottom,
                if zoomed { ", maximized" } else { "" }
            )
        })
    }
}

/// A window's class name.
pub fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(h, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// An application window someone could be working in: visible, not minimized or
/// cloaked, with a title bar or resizable frame and a title; not a tool / overlay
/// window, the shell (desktop, taskbar) or one of `ours`.
fn is_app_window(h: HWND, ours: &[isize]) -> bool {
    unsafe {
        if h.is_invalid() || ours.contains(&(h.0 as isize)) || !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return false;
        }
        let style = GetWindowLongW(h, GWL_STYLE) as u32;
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        if style & (WS_CAPTION.0 | WS_THICKFRAME.0) == 0
            || ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0) != 0
            || GetWindowTextLengthW(h) == 0
        {
            return false;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        cloaked == 0 && !matches!(class_name(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
    }
}

/// The front-most application window (z-order), if any.
fn top_app_window(ours: &[isize]) -> Option<HWND> {
    unsafe extern "system" fn proc(h: HWND, data: LPARAM) -> BOOL {
        let (ours, found) = &mut *(data.0 as *mut (&[isize], Option<HWND>));
        if is_app_window(h, ours) {
            *found = Some(h);
            return BOOL(0); // stop: EnumWindows goes front to back
        }
        BOOL(1)
    }
    let mut state: (&[isize], Option<HWND>) = (ours, None);
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut state as *mut _ as isize));
    }
    state.1
}

/// Visible application windows (see `is_app_window`), as (class, rect) in physical px.
pub fn app_windows(ours: &[isize]) -> Vec<(String, RECT)> {
    unsafe extern "system" fn proc(h: HWND, data: LPARAM) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<HWND>);
        list.push(h);
        BOOL(1)
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut all as *mut _ as isize));
    }
    let mut out = Vec::new();
    for h in all {
        unsafe {
            if !is_app_window(h, ours) {
                continue;
            }
            let class = class_name(h);
            // Visible bounds: GetWindowRect includes invisible resize borders, which on a
            // maximized window reach ~8px into the neighbouring monitor.
            let mut r = RECT::default();
            let visible = DwmGetWindowAttribute(
                h,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut r as *mut _ as *mut _,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok();
            if (visible || GetWindowRect(h, &mut r).is_ok()) && r.right > r.left && r.bottom > r.top {
                // Apps that draw their own frame (Illustrator, Photoshop) report it maximized
                // ~8px past their screen, into the next one, whose notch then moved aside
                // for nothing. A few px over its own screen's edge is cut off; a window
                // really dragged across two screens still counts on both.
                const SLACK: i32 = 16;
                if let Some(m) = monitor_rect(h) {
                    if (1..=SLACK).contains(&(m.left - r.left)) {
                        r.left = m.left;
                    }
                    if (1..=SLACK).contains(&(m.top - r.top)) {
                        r.top = m.top;
                    }
                    if (1..=SLACK).contains(&(r.right - m.right)) {
                        r.right = m.right;
                    }
                    if (1..=SLACK).contains(&(r.bottom - m.bottom)) {
                        r.bottom = m.bottom;
                    }
                }
                out.push((class, r));
            }
        }
    }
    out
}

/// The foreground window and the language of its keyboard layout (a LANGID).
pub fn foreground_layout() -> Option<(isize, u16)> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return None;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        let hkl = GetKeyboardLayout(tid);
        Some((fg.0 as isize, (hkl.0 as usize & 0xffff) as u16))
    }
}

/// Short code and display name for a LANGID, e.g. ("ENG", "English") or ("LIT", "Lithuanian").
pub fn language_names(langid: u16) -> (String, String, String) {
    let get = |kind: u32| -> String {
        let mut buf = [0u16; 128];
        let n = unsafe { GetLocaleInfoW(langid as u32, kind, Some(&mut buf)) } as usize;
        String::from_utf16_lossy(&buf[..n.saturating_sub(1)])
    };
    let code = get(LOCALE_SISO639LANGNAME2).to_uppercase();
    let code2 = get(LOCALE_SISO639LANGNAME).to_uppercase();
    let name = get(LOCALE_SENGLISHLANGUAGENAME);
    let fallback = || format!("{langid:04X}");
    (if code.is_empty() { fallback() } else { code }, if code2.is_empty() { fallback() } else { code2 }, name)
}

/// Presses the user's layout-switch hotkey (Settings > Typing > Advanced keyboard
/// settings > Input language hot keys): Alt+Shift by default, Ctrl+Shift, or
/// Win+Space when the classic hotkey is disabled. Works whatever has focus.
fn press_layout_hotkey() {
    let value = reg_string(HKEY_CURRENT_USER, r"Keyboard Layout\Toggle", "Language Hotkey").unwrap_or_else(|| "1".into());
    let (modifier, key) = match value.as_str() {
        "2" => (VK_LCONTROL, VK_LSHIFT),
        "3" | "4" => (VK_LWIN, VK_SPACE),
        _ => (VK_LMENU, VK_LSHIFT),
    };
    send_keys(&[KeyEvent::key(modifier, false), KeyEvent::key(key, false), KeyEvent::key(key, true), KeyEvent::key(modifier, true)], 0);
}

/// A string value from the registry.
pub fn reg_string(root: windows::Win32::System::Registry::HKEY, path: &str, name: &str) -> Option<String> {
    let (path, name) = (wide(path), wide(name));
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(root, PCWSTR(path.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
            .ok()
            .ok()?;
    }
    Some(String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]))
}

/// The names of a registry key's subkeys (none when it can't be opened).
pub fn reg_subkeys(root: windows::Win32::System::Registry::HKEY, path: &str) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let mut key = windows::Win32::System::Registry::HKEY::default();
        let p = wide(path);
        if windows::Win32::System::Registry::RegOpenKeyExW(root, PCWSTR(p.as_ptr()), None, windows::Win32::System::Registry::KEY_READ, &mut key).is_err() {
            return out;
        }
        let mut i = 0;
        loop {
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            if windows::Win32::System::Registry::RegEnumKeyExW(key, i, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None).is_err() {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
            i += 1;
        }
        let _ = windows::Win32::System::Registry::RegCloseKey(key);
    }
    out
}

/// A DWORD value from the registry.
pub fn reg_dword(root: windows::Win32::System::Registry::HKEY, path: &str, name: &str) -> Option<u32> {
    use windows::Win32::System::Registry::RRF_RT_REG_DWORD;
    let (path, name) = (wide(path), wide(name));
    let mut value = 0u32;
    let mut len = 4u32;
    unsafe {
        RegGetValueW(root, PCWSTR(path.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_DWORD, None, Some((&mut value as *mut u32).cast()), Some(&mut len))
            .ok()
            .ok()?;
    }
    Some(value)
}

/// Windows' accent colour as "#rrggbb" (DWM's AccentColor: 0xAABBGGRR).
pub fn system_accent() -> Option<String> {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    let v = reg_dword(HKEY_CURRENT_USER, r"Software\Microsoft\Windows\DWM", "AccentColor")?;
    Some(format!("#{:02x}{:02x}{:02x}", v & 0xff, (v >> 8) & 0xff, (v >> 16) & 0xff))
}

/// Installed font families, sorted (vertical "@" variants left out).
pub fn font_families() -> Vec<String> {
    use windows::Win32::Graphics::Gdi::{EnumFontFamiliesExW, GetDC, ReleaseDC, DEFAULT_CHARSET, LOGFONTW, TEXTMETRICW};
    unsafe extern "system" fn add(lf: *const LOGFONTW, _: *const TEXTMETRICW, _: u32, data: LPARAM) -> i32 {
        let list = &mut *(data.0 as *mut Vec<String>);
        let name = &(*lf).lfFaceName;
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        let name = String::from_utf16_lossy(&name[..len]);
        if !name.is_empty() && !name.starts_with('@') {
            list.push(name);
        }
        1
    }
    let mut list: Vec<String> = Vec::new();
    unsafe {
        let hdc = GetDC(None);
        let lf = LOGFONTW { lfCharSet: DEFAULT_CHARSET, ..Default::default() };
        EnumFontFamiliesExW(hdc, &lf, Some(add), LPARAM(&mut list as *mut _ as isize), 0);
        ReleaseDC(None, hdc);
    }
    list.sort_by_key(|n| n.to_lowercase());
    list.dedup();
    list
}

/// The signed-in user's SID ("S-1-5-21-..."), e.g. for per-user registry keys.
pub fn user_sid() -> Option<String> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u8; len as usize];
        let got = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len);
        let _ = CloseHandle(token);
        got.ok()?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut s).ok()?;
        let out = s.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        out
    }
}

/// One key event to send. `scan` 0 lets Windows derive it from `vk`.
#[derive(Clone, Copy)]
pub struct KeyEvent {
    pub vk: u16,
    pub scan: u16,
    pub up: bool,
    pub extended: bool,
}

impl KeyEvent {
    /// A press (`up` false) or release of `vk`; the Windows keys are extended keys.
    pub fn key(vk: VIRTUAL_KEY, up: bool) -> Self {
        Self { vk: vk.0, scan: 0, up, extended: vk == VK_LWIN || vk == VK_RWIN }
    }
}

/// Sends key events, tagged with `mark` (a keyboard hook can recognise our own
/// keys by it; keep its low bits clear, PowerToys tags its own keys with those).
pub fn send_keys(keys: &[KeyEvent], mark: usize) {
    let inputs: Vec<INPUT> = keys
        .iter()
        .map(|k| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(k.vk),
                    wScan: k.scan,
                    dwFlags: (if k.up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) })
                        | (if k.extended { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) }),
                    dwExtraInfo: mark,
                    ..Default::default()
                },
            },
        })
        .collect();
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Switches the foreground window to the next installed keyboard layout (like Alt+Shift).
pub fn next_keyboard_layout() -> Result<(), String> {
    if keyboard_layouts().len() < 2 {
        return Err("only one keyboard layout installed".into());
    }
    step_keyboard_layout(false);
    Ok(())
}

/// The keyboard layouts loaded (HKLs): the user's, and any an app loaded on its own.
fn loaded_layouts() -> Vec<isize> {
    unsafe {
        let count = GetKeyboardLayoutList(None).max(0) as usize;
        let mut list = vec![HKL::default(); count];
        let n = GetKeyboardLayoutList(Some(&mut list)).max(0) as usize;
        list.truncate(n);
        list.into_iter().map(|h| h.0 as isize).collect()
    }
}

/// The user's keyboards (Settings > Time & language > Language), in their order, as
/// HKLs (low 32 bits): Keyboard Layout\Preload, its substitutes, and a variant
/// layout's id ("Layout Id": HKL F0xx).
fn user_layouts() -> Vec<u32> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let mut out = Vec::new();
    for i in 1..32 {
        let Some(pre) = reg_string(HKEY_CURRENT_USER, r"Keyboard Layout\Preload", &i.to_string()) else { break };
        let klid_s = reg_string(HKEY_CURRENT_USER, r"Keyboard Layout\Substitutes", &pre).unwrap_or_else(|| pre.clone());
        let (Ok(pre), Ok(klid)) = (u32::from_str_radix(&pre, 16), u32::from_str_radix(&klid_s, 16)) else { continue };
        let hkl = if klid & 0xF000_0000 == 0xE000_0000 {
            klid // an IME: its HKL is its id
        } else if klid >> 16 == 0 {
            (klid & 0xFFFF) << 16 | (pre & 0xFFFF)
        } else {
            let id = reg_string(HKEY_LOCAL_MACHINE, &format!(r"SYSTEM\CurrentControlSet\Control\Keyboard Layouts\{klid_s}"), "Layout Id")
                .and_then(|v| u32::from_str_radix(&v, 16).ok());
            match id {
                Some(id) => (0xF000 | (id & 0x0FFF)) << 16 | (pre & 0xFFFF),
                None => continue,
            }
        };
        out.push(hkl);
    }
    out
}

/// The user's keyboard layouts (HKLs) in their order: the loaded ones they set up
/// (not "ghost" layouts an app loaded, which Windows' picker hides too). All loaded
/// ones if that can't be told.
pub fn keyboard_layouts() -> Vec<isize> {
    let loaded = loaded_layouts();
    let mine: Vec<isize> = user_layouts().into_iter().filter_map(|u| loaded.iter().copied().find(|&h| h as u32 == u)).collect();
    if mine.is_empty() {
        loaded
    } else {
        mine
    }
}

/// Switches the window in front to the next keyboard layout (or the previous).
pub fn step_keyboard_layout(back: bool) {
    let list = keyboard_layouts();
    let n = list.len();
    if n < 2 {
        return;
    }
    let i = foreground_hkl().and_then(|c| list.iter().position(|&h| h as u32 == c as u32)).unwrap_or(0);
    set_keyboard_layout(list[if back { (i + n - 1) % n } else { (i + 1) % n }]);
}

/// The window in front's keyboard layout (HKL).
pub fn foreground_hkl() -> Option<isize> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return None;
        }
        Some(GetKeyboardLayout(GetWindowThreadProcessId(fg, None)).0 as isize)
    }
}

/// A language's English display name, e.g. "English (United States)".
pub fn language_display_name(langid: u16) -> String {
    const LOCALE_SENGLISHDISPLAYNAME: u32 = 0x72;
    let mut buf = [0u16; 128];
    let n = unsafe { GetLocaleInfoW(langid as u32, LOCALE_SENGLISHDISPLAYNAME, Some(&mut buf)) } as usize;
    let name = String::from_utf16_lossy(&buf[..n.saturating_sub(1)]);
    if name.is_empty() {
        language_names(langid).2
    } else {
        name
    }
}

/// Switches the window in front to this keyboard layout (HKL): asks its focused
/// control; if nothing there takes it, presses the layout hotkey until it's there.
pub fn set_keyboard_layout(target: isize) {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        let current = GetKeyboardLayout(tid);
        if current.0 as u32 == target as u32 {
            return;
        }
        let mut gui = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let to = if GetGUIThreadInfo(tid, &mut gui).is_ok() && !gui.hwndFocus.is_invalid() { gui.hwndFocus } else { fg };
        let _ = PostMessageW(Some(to), WM_INPUTLANGCHANGEREQUEST, WPARAM(0), LPARAM(target));
        std::thread::sleep(std::time::Duration::from_millis(150));
        if GetKeyboardLayout(tid) == current {
            let list = keyboard_layouts();
            let n = list.len();
            let (Some(i), Some(j)) = (list.iter().position(|&h| h as u32 == current.0 as u32), list.iter().position(|&h| h as u32 == target as u32)) else { return };
            for _ in 0..(j + n - i) % n {
                press_layout_hotkey();
                std::thread::sleep(std::time::Duration::from_millis(60));
            }
        }
    }
}

/// Windows 11 rounded corners for a frameless window.
pub fn round_corners(h: isize) {
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
    unsafe {
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd(h),
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const _,
            std::mem::size_of_val(&pref) as u32,
        );
    }
}

/// The user's short time format (Settings > Time & language > Region) converted
/// to the clock widget's strftime subset: "HH:mm" -> "%H:%M", "h:mm tt" -> "%I:%M %p".
pub fn short_time_pattern() -> String {
    use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SSHORTTIME};
    let mut buf = [0u16; 80];
    let n = unsafe { GetLocaleInfoEx(windows::core::PCWSTR::null(), LOCALE_SSHORTTIME, Some(&mut buf)) } as usize;
    let pattern = String::from_utf16_lossy(&buf[..n.saturating_sub(1)]);
    if pattern.is_empty() {
        return "%H:%M".into();
    }
    let mut out = String::new();
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let mut run = 1;
        while i + run < chars.len() && chars[i + run] == c {
            run += 1;
        }
        match c {
            'H' => out.push_str("%H"),
            'h' => out.push_str("%I"),
            'm' => out.push_str("%M"),
            's' => out.push_str("%S"),
            't' => out.push_str("%p"),
            '\'' => {}
            _ => (0..run).for_each(|_| out.push(c)),
        }
        i += run;
    }
    out
}

/// A process's program name (its exe file name without ".exe").
pub fn process_name(pid: u32) -> Option<String> {
    let path = process_path(pid)?;
    std::path::Path::new(&path).file_stem().map(|s| s.to_string_lossy().into_owned())
}

/// The process that owns a window.
pub fn window_pid(h: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

/// A window's title (any length).
pub fn window_title(h: HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};
    unsafe {
        let len = GetWindowTextLengthW(h);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(h, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

/// A NUL-terminated UTF-16 copy of `s`, for Win32 calls.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A process's program file (full path).
pub fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(p);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// A program file's own name for itself (its version info's FileDescription:
/// "Steam", "NVIDIA app"); None when it has none.
pub fn file_description(path: &str) -> Option<String> {
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    let file = wide(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(file.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(file.as_ptr()), None, size, data.as_mut_ptr() as *mut _).ok()?;
        // The first language and code page it lists.
        let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
        let langs = wide("\\VarFileInfo\\Translation");
        if !VerQueryValueW(data.as_ptr() as *const _, PCWSTR(langs.as_ptr()), &mut ptr, &mut len).as_bool() || len < 4 {
            return None;
        }
        let pair = *(ptr as *const [u16; 2]);
        let key = wide(&format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", pair[0], pair[1]));
        if !VerQueryValueW(data.as_ptr() as *const _, PCWSTR(key.as_ptr()), &mut ptr, &mut len).as_bool() || len == 0 {
            return None;
        }
        let text = std::slice::from_raw_parts(ptr as *const u16, len as usize);
        let s = String::from_utf16_lossy(text).trim_end_matches('\0').trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// A bitmap's pixels as 32-bit BGRA rows, top-down (as GetDIBits gives them);
/// None for empty or implausibly large ones. Callers fix up alpha their own way
/// (shell images are premultiplied, old icons have a separate mask).
pub fn bitmap_bgra(bmp: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
    };
    unsafe {
        let mut bm = BITMAP::default();
        GetObjectW(HGDIOBJ(bmp.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
        let (w, h) = (bm.bmWidth.max(0) as u32, bm.bmHeight.unsigned_abs());
        if w == 0 || h == 0 || w > 512 || h > 512 {
            return None;
        }
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = CreateCompatibleDC(None);
        let lines = GetDIBits(dc, bmp, 0, h, Some(px.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        (lines != 0).then_some((w, h, px))
    }
}

/// Shows the desktop, or brings the windows back, as Win + D does (providers/tasks.rs).
pub fn toggle_desktop() {
    crate::providers::tasks::toggle_desktop();
}

/// Puts text on the clipboard.
pub fn set_clipboard_text(text: &str) {
    const CF_UNICODETEXT: u32 = 13;
    let bytes: Vec<u8> = text.encode_utf16().chain(std::iter::once(0)).flat_map(|c| c.to_le_bytes()).collect();
    set_clipboard_bytes(CF_UNICODETEXT, &bytes);
}

/// Puts `bytes` on the clipboard in one format (CF_UNICODETEXT, CF_DIB...), replacing what's there.
pub fn set_clipboard_bytes(format: u32, bytes: &[u8]) {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    unsafe {
        // Another app may hold it for a moment.
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if !opened {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) {
            let p = GlobalLock(g) as *mut u8;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
                let _ = GlobalUnlock(g);
                if SetClipboardData(format, Some(HANDLE(g.0))).is_err() {
                    let _ = GlobalFree(Some(g));
                }
            }
        }
        let _ = CloseClipboard();
    }
}

/// Writes a DWORD under HKEY_CURRENT_USER.
pub fn reg_set_dword(path: &str, name: &str, value: u32) {
    use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD};
    let (path, name) = (wide(path), wide(name));
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), PCWSTR(name.as_ptr()), REG_DWORD.0, Some(&value as *const u32 as *const _), 4);
    }
}

/// Tells windows a setting changed (WM_SETTINGCHANGE with its name, e.g. "ShellState").
pub fn broadcast_setting(name: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE};
    let name = wide(name);
    unsafe {
        let _ = SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(name.as_ptr() as isize), SMTO_ABORTIFHUNG, 200, None);
    }
}
