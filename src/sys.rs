//! Thin Win32 layer: window enumeration, icons, taskbar/appbar control, input.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rc {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}
impl From<RECT> for Rc {
    fn from(r: RECT) -> Self {
        Rc { l: r.left, t: r.top, r: r.right, b: r.bottom }
    }
}

#[derive(Clone, Debug)]
pub struct WinInfo {
    pub hwnd: isize,
    pub exe: String,
}

// ---------------------------------------------------------------- windows

pub fn enum_windows(self_hwnd: isize) -> Vec<WinInfo> {
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let v = &mut *(lp as *mut Vec<isize>);
        v.push(hwnd as isize);
        1
    }
    let mut all: Vec<isize> = Vec::new();
    unsafe {
        EnumWindows(Some(cb), &mut all as *mut _ as LPARAM);
    }
    all.into_iter()
        .filter(|&w| w != self_hwnd && !is_own(w) && unsafe { is_app_window(w as HWND) })
        .map(|w| WinInfo { hwnd: w, exe: process_path(w) })
        .collect()
}

fn is_own(hwnd: isize) -> bool {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd as HWND, &mut pid);
        pid == GetCurrentProcessId()
    }
}

unsafe fn is_app_window(hwnd: HWND) -> bool {
    if IsWindowVisible(hwnd) == 0 {
        return false;
    }
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    if ex & WS_EX_TOOLWINDOW != 0 {
        return false;
    }
    let app = ex & WS_EX_APPWINDOW != 0;
    if !GetWindow(hwnd, GW_OWNER).is_null() && !app {
        return false;
    }
    if ex & WS_EX_NOACTIVATE != 0 && !app {
        return false;
    }
    let mut cloaked: u32 = 0;
    DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED as _, &mut cloaked as *mut u32 as *mut c_void, 4);
    if cloaked != 0 {
        return false;
    }
    if GetWindowTextLengthW(hwnd) == 0 {
        return false;
    }
    !matches!(
        class_name(hwnd).as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    )
}

unsafe fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn process_path(hwnd: isize) -> String {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd as HWND, &mut pid);
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        if ok == 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

pub fn foreground() -> isize {
    unsafe { GetForegroundWindow() as isize }
}

pub fn is_minimized(hwnd: isize) -> bool {
    unsafe { IsIconic(hwnd as HWND) != 0 }
}

pub fn activate(hwnd: isize) {
    unsafe {
        let h = hwnd as HWND;
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        if SetForegroundWindow(h) == 0 {
            // Tapping Alt lifts the foreground lock for this process.
            send_keys(&[VK_MENU]);
            SetForegroundWindow(h);
        }
    }
}

pub fn minimize(hwnd: isize) {
    unsafe {
        ShowWindow(hwnd as HWND, SW_MINIMIZE);
    }
}

pub fn close(hwnd: isize) {
    unsafe {
        PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0);
    }
}

/// True when `hwnd` covers the whole monitor (games, video players, F11 browsers).
pub fn is_fullscreen(hwnd: isize, mon: Rc) -> bool {
    unsafe {
        let h = hwnd as HWND;
        if h.is_null() || matches!(class_name(h).as_str(), "Progman" | "WorkerW") {
            return false;
        }
        let mut r: RECT = zeroed();
        GetWindowRect(h, &mut r);
        r.left <= mon.l && r.top <= mon.t && r.right >= mon.r && r.bottom >= mon.b
    }
}

// ---------------------------------------------------------------- icons

pub struct Rgba {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

pub fn icon_for(exe: &str, hwnd: Option<isize>, size: i32) -> Option<Rgba> {
    let generic_host = exe.to_lowercase().ends_with("applicationframehost.exe");
    if !exe.is_empty() && !(generic_host && hwnd.is_some()) {
        if let Some(i) = exe_icon(exe, size) {
            return Some(i);
        }
    }
    hwnd.and_then(|h| unsafe { window_icon(h as HWND) }).and_then(|i| unsafe { hicon_to_rgba(i) })
}

fn exe_icon(exe: &str, size: i32) -> Option<Rgba> {
    unsafe {
        let path = wide(exe);
        let mut icon: HICON = null_mut();
        let mut id = 0u32;
        let n = PrivateExtractIconsW(path.as_ptr(), 0, size, size, &mut icon, &mut id, 1, 0);
        if n == 0 || n == u32::MAX || icon.is_null() {
            return None;
        }
        let out = hicon_to_rgba(icon);
        DestroyIcon(icon);
        out
    }
}

unsafe fn window_icon(hwnd: HWND) -> Option<HICON> {
    for kind in [ICON_BIG, ICON_SMALL2, ICON_SMALL] {
        let mut r: usize = 0;
        SendMessageTimeoutW(hwnd, WM_GETICON, kind as usize, 0, SMTO_ABORTIFHUNG | SMTO_BLOCK, 60, &mut r);
        if r != 0 {
            return Some(r as HICON);
        }
    }
    for idx in [GCLP_HICON, GCLP_HICONSM] {
        let c = GetClassLongPtrW(hwnd, idx);
        if c != 0 {
            return Some(c as HICON);
        }
    }
    None
}

unsafe fn hicon_to_rgba(icon: HICON) -> Option<Rgba> {
    let mut info: ICONINFO = zeroed();
    if GetIconInfo(icon, &mut info) == 0 {
        return None;
    }
    let cleanup = |info: &ICONINFO| {
        if !info.hbmColor.is_null() {
            DeleteObject(info.hbmColor);
        }
        if !info.hbmMask.is_null() {
            DeleteObject(info.hbmMask);
        }
    };
    if info.hbmColor.is_null() {
        cleanup(&info); // monochrome icon: not worth supporting
        return None;
    }
    let mut bm: BITMAP = zeroed();
    GetObjectW(info.hbmColor, size_of::<BITMAP>() as i32, &mut bm as *mut _ as *mut c_void);
    let (w, h) = (bm.bmWidth, bm.bmHeight);
    if w <= 0 || h <= 0 {
        cleanup(&info);
        return None;
    }
    let mut bi: BITMAPINFO = zeroed();
    bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = w;
    bi.bmiHeader.biHeight = -h;
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB;

    let n = (w * h) as usize;
    let mut px = vec![0u8; n * 4];
    let mut mask = vec![0u8; n * 4];
    let dc = GetDC(null_mut());
    GetDIBits(dc, info.hbmColor, 0, h as u32, px.as_mut_ptr() as *mut c_void, &mut bi, DIB_RGB_COLORS);
    let mut bi2 = bi;
    GetDIBits(dc, info.hbmMask, 0, h as u32, mask.as_mut_ptr() as *mut c_void, &mut bi2, DIB_RGB_COLORS);
    ReleaseDC(null_mut(), dc);
    cleanup(&info);

    let has_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
    for i in 0..n {
        let p = &mut px[i * 4..i * 4 + 4];
        p.swap(0, 2); // BGRA -> RGBA
        if !has_alpha {
            p[3] = if mask[i * 4] == 0 { 255 } else { 0 };
        }
    }
    Some(Rgba { w: w as usize, h: h as usize, px })
}

// ---------------------------------------------------------------- system state

pub fn accent_color() -> [u8; 3] {
    unsafe {
        let mut c = 0u32;
        let mut opaque = 0;
        if DwmGetColorizationColor(&mut c, &mut opaque) == 0 {
            [(c >> 16) as u8, (c >> 8) as u8, c as u8]
        } else {
            [96, 165, 250]
        }
    }
}

/// (percent, charging) or None on desktops.
pub fn battery() -> Option<(u8, bool)> {
    unsafe {
        let mut s: SYSTEM_POWER_STATUS = zeroed();
        if GetSystemPowerStatus(&mut s) == 0 || s.BatteryFlag & 128 != 0 || s.BatteryLifePercent > 100 {
            return None;
        }
        Some((s.BatteryLifePercent, s.ACLineStatus == 1))
    }
}

pub struct Monitor {
    pub rect: Rc,
    pub work: Rc,
    pub scale: f32,
}

pub fn primary_monitor() -> Monitor {
    unsafe {
        let hm = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(hm, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        GetDpiForMonitor(hm, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        Monitor { rect: mi.rcMonitor.into(), work: mi.rcWork.into(), scale: dx as f32 / 96.0 }
    }
}

// ---------------------------------------------------------------- our window

pub fn prepare_window(hwnd: isize) {
    unsafe {
        let h = hwnd as HWND;
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        let ex = (ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) & !WS_EX_APPWINDOW;
        SetWindowLongPtrW(h, GWL_EXSTYLE, ex as isize);
        // Keep the bar out of Win+Tab / Alt+Tab peeks.
        let exclude: BOOL = 1;
        DwmSetWindowAttribute(h, DWMWA_EXCLUDED_FROM_PEEK as _, &exclude as *const _ as *const c_void, 4);
    }
}

pub fn place_window(hwnd: isize, x: i32, y: i32, w: i32, h: i32, topmost: bool) {
    unsafe {
        let after = if topmost { HWND_TOPMOST } else { HWND_BOTTOM };
        SetWindowPos(hwnd as HWND, after, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
}

/// On top of everything, or (off) behind everything. Plain HWND_NOTOPMOST would
/// leave the dock at the top of the normal windows, still covering a game.
pub fn set_topmost(hwnd: isize, on: bool) {
    unsafe {
        let after = if on { HWND_TOPMOST } else { HWND_BOTTOM };
        SetWindowPos(hwnd as HWND, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

pub fn cursor_pos() -> (i32, i32) {
    unsafe {
        let mut p: POINT = zeroed();
        GetCursorPos(&mut p);
        (p.x, p.y)
    }
}

pub fn window_rect(hwnd: isize) -> Rc {
    unsafe {
        let mut r: RECT = zeroed();
        GetWindowRect(hwnd as HWND, &mut r);
        r.into()
    }
}

/// Show a native (theme-aware, rounded) popup menu centered on `x`, sitting on
/// top of `y`. Items with id 0 are separators. Returns the chosen id or 0.
/// OR into a menu item id to draw a check mark next to it.
pub const MENU_CHECKED: u32 = 1 << 31;

pub fn popup_menu(hwnd: isize, items: &[(u32, &str)], x: i32, y: i32) -> u32 {
    unsafe {
        let h = hwnd as HWND;
        let menu = CreatePopupMenu();
        for (id, text) in items {
            if *id == 0 {
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
            } else {
                let w = wide(text);
                let check = if id & MENU_CHECKED != 0 { MF_CHECKED } else { 0 };
                AppendMenuW(menu, MF_STRING | check, (*id & !MENU_CHECKED) as usize, w.as_ptr());
            }
        }
        // A menu only dismisses on outside clicks when its owner is foreground.
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        SetWindowLongPtrW(h, GWL_EXSTYLE, ex & !(WS_EX_NOACTIVATE as isize));
        SetForegroundWindow(h);
        let flags = TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_CENTERALIGN | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        let cmd = TrackPopupMenuEx(menu, flags, x, y, h, null());
        PostMessageW(h, WM_NULL, 0, 0);
        SetWindowLongPtrW(h, GWL_EXSTYLE, ex);
        DestroyMenu(menu);
        cmd.max(0) as u32
    }
}

/// Make native menus follow the light/dark theme (uxtheme's unnamed exports).
pub fn set_menu_theme(light: bool) {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        let name = wide("uxtheme.dll");
        let lib = LoadLibraryW(name.as_ptr());
        if lib.is_null() {
            return;
        }
        if let Some(f) = GetProcAddress(lib, 135 as *const u8) {
            let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set_mode(if light { 3 } else { 2 }); // ForceLight / ForceDark
        }
        if let Some(f) = GetProcAddress(lib, 136 as *const u8) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}

#[repr(C)]
struct AccentPolicy {
    state: u32,
    flags: u32,
    color: u32,
    animation: u32,
}
#[repr(C)]
struct CompositionData {
    attribute: u32,
    data: *mut c_void,
    size: usize,
}
type SetWindowCompositionAttribute = unsafe extern "system" fn(HWND, *mut CompositionData) -> BOOL;

/// Frosted acrylic blur behind the window. `tint` is 0xAABBGGRR.
pub fn set_acrylic(hwnd: isize, tint: u32) {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    unsafe {
        let h = hwnd as HWND;
        // No DWM frame decorations: the shape comes from our region.
        let none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR as _, &none as *const _ as *const c_void, 4);
        let corners: i32 = 2; // DWMWCP_ROUND
        DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE as _, &corners as *const _ as *const c_void, 4);

        let user32 = wide("user32.dll");
        let module = GetModuleHandleW(user32.as_ptr());
        let Some(proc_) = GetProcAddress(module, b"SetWindowCompositionAttribute\0".as_ptr()) else {
            return;
        };
        let set: SetWindowCompositionAttribute = std::mem::transmute(proc_);
        let mut policy = AccentPolicy { state: 4 /* ACRYLICBLURBEHIND */, flags: 2, color: tint, animation: 0 };
        let mut data = CompositionData {
            attribute: 19, // WCA_ACCENT_POLICY
            data: &mut policy as *mut _ as *mut c_void,
            size: size_of::<AccentPolicy>(),
        };
        set(h, &mut data);
    }
}

/// Whether Windows is set to the light taskbar/system theme.
pub fn light_theme() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let val = wide("SystemUsesLightTheme");
    let mut data: u32 = 0;
    let mut size = 4u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut data as *mut _ as *mut c_void,
            &mut size,
        ) == 0
            && data != 0
    }
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "GlassBar";

/// Whether GlassBar is registered to start when the user signs in.
pub fn autostart_enabled() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let (key, val) = (wide(RUN_KEY), wide(RUN_VALUE));
    let mut size = 0u32;
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), val.as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), &mut size) == 0
    }
}

/// Register (or unregister) the running exe to start at sign-in.
pub fn set_autostart(on: bool) {
    use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    let (key, val) = (wide(RUN_KEY), wide(RUN_VALUE));
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let cmd = wide(&format!("\"{}\"", exe.display()));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                val.as_ptr(),
                REG_SZ,
                cmd.as_ptr() as *const c_void,
                (cmd.len() * 2) as u32,
            );
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), val.as_ptr());
        }
    }
}

// ---------------------------------------------------------------- native taskbar + appbar

const APPBAR_CALLBACK: u32 = WM_APP + 0x47;

fn tray() -> HWND {
    let class = wide("Shell_TrayWnd");
    unsafe { FindWindowW(class.as_ptr(), null()) }
}

fn tray_abd() -> APPBARDATA {
    let mut abd: APPBARDATA = unsafe { zeroed() };
    abd.cbSize = size_of::<APPBARDATA>() as u32;
    abd.hWnd = tray();
    abd
}

pub fn tray_autohide() -> bool {
    let mut abd = tray_abd();
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32 & ABS_AUTOHIDE != 0 }
}

pub fn set_tray_autohide(on: bool) {
    let mut abd = tray_abd();
    abd.lParam = if on { ABS_AUTOHIDE } else { ABS_ALWAYSONTOP } as isize;
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut abd);
    }
}

pub fn tray_visible() -> bool {
    unsafe { IsWindowVisible(tray()) != 0 }
}

pub fn show_tray(show: bool) {
    unsafe {
        let t = tray();
        if !t.is_null() {
            ShowWindow(t, if show { SW_SHOW } else { SW_HIDE });
        }
    }
}

pub fn appbar_register(hwnd: isize, mon: Rc, reserved_px: i32) {
    unsafe {
        let mut abd: APPBARDATA = zeroed();
        abd.cbSize = size_of::<APPBARDATA>() as u32;
        abd.hWnd = hwnd as HWND;
        abd.uCallbackMessage = APPBAR_CALLBACK;
        SHAppBarMessage(ABM_NEW, &mut abd);
        abd.uEdge = ABE_BOTTOM;
        abd.rc = RECT { left: mon.l, top: mon.b - reserved_px, right: mon.r, bottom: mon.b };
        SHAppBarMessage(ABM_QUERYPOS, &mut abd);
        abd.rc.top = abd.rc.bottom - reserved_px;
        SHAppBarMessage(ABM_SETPOS, &mut abd);
    }
}

pub fn appbar_remove(hwnd: isize) {
    unsafe {
        let mut abd: APPBARDATA = zeroed();
        abd.cbSize = size_of::<APPBARDATA>() as u32;
        abd.hWnd = hwnd as HWND;
        SHAppBarMessage(ABM_REMOVE, &mut abd);
    }
}

struct Restore {
    hwnd: isize,
    autohide_was: bool,
}
static RESTORE: Mutex<Option<Restore>> = Mutex::new(None);

/// Hide the Windows taskbar and remember how to bring it back.
pub fn take_over(hwnd: isize) {
    let autohide_was = tray_autohide();
    *RESTORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Restore { hwnd, autohide_was });
    set_tray_autohide(true);
    show_tray(false);
}

/// Give the desktop back to the Windows taskbar. Safe to call more than once.
pub fn restore_taskbar() {
    if let Some(r) = RESTORE.lock().unwrap_or_else(|e| e.into_inner()).take() {
        appbar_remove(r.hwnd);
        set_tray_autohide(r.autohide_was);
        show_tray(true);
    }
}

/// Recovery for when GlassBar was killed without cleaning up.
pub fn force_restore() {
    set_tray_autohide(false);
    show_tray(true);
}

/// Returns false if another GlassBar is already running.
pub fn single_instance() -> bool {
    let name = wide("Local\\GlassBar.SingleInstance");
    unsafe {
        let h = CreateMutexW(null(), 0, name.as_ptr());
        !h.is_null() && GetLastError() != ERROR_ALREADY_EXISTS
    }
}

// ---------------------------------------------------------------- input + launching

pub fn send_keys(keys: &[u16]) {
    let mk = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: 0 },
        },
    };
    let mut v: Vec<INPUT> = keys.iter().map(|&k| mk(k, false)).collect();
    v.extend(keys.iter().rev().map(|&k| mk(k, true)));
    unsafe {
        SendInput(v.len() as u32, v.as_ptr(), size_of::<INPUT>() as i32);
    }
}

pub const KEY_WIN: u16 = VK_LWIN;

pub fn launch(target: &str) {
    let file = wide(target);
    // We never take focus ourselves, so hand our right to it to whatever we start.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    // ShellExecute wants an STA thread for protocol links (ms-settings:, ...).
    std::thread::spawn(move || unsafe {
        use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let op = wide("open");
        ShellExecuteW(null_mut(), op.as_ptr(), file.as_ptr(), null(), null(), SW_SHOWNORMAL);
        CoUninitialize();
    });
}

// ---------------------------------------------------------------- change notifications

static ON_CHANGE: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

/// Watch for window events (focus, open/close, minimize, title changes) on a
/// background thread so the UI can sleep instead of polling.
pub fn watch_windows(on_change: impl Fn() + Send + Sync + 'static) {
    use windows_sys::Win32::UI::Accessibility::*;

    unsafe extern "system" fn hook(
        _: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        id_object: i32,
        id_child: i32,
        _: u32,
        _: u32,
    ) {
        if id_object != OBJID_WINDOW || id_child != CHILDID_SELF as i32 || hwnd.is_null() {
            return;
        }
        // Ignore child controls, except on destroy (the window is already gone).
        if event != EVENT_OBJECT_DESTROY && GetAncestor(hwnd, GA_ROOT) != hwnd {
            return;
        }
        match event {
            EVENT_SYSTEM_FOREGROUND => track_flyout(hwnd),
            EVENT_OBJECT_HIDE | EVENT_OBJECT_CLOAKED | EVENT_OBJECT_DESTROY => flyout_gone(hwnd, event),
            EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED => flyout_shown(hwnd, event),
            _ => {}
        }
        if let Some(f) = ON_CHANGE.get() {
            f();
        }
    }

    if ON_CHANGE.set(Box::new(on_change)).is_err() {
        return;
    }
    std::thread::spawn(|| unsafe {
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        for (a, b) in [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
        ] {
            SetWinEventHook(a, b, null_mut(), Some(hook), 0, 0, flags);
        }
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }
    });
}

// ---------------------------------------------------------------- clock

pub struct LocalTime {
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub month: u16,
    pub day: u16,
    pub weekday: u16,
    pub year: u16,
}

pub fn local_time() -> LocalTime {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut t = unsafe { zeroed() };
    unsafe { GetLocalTime(&mut t) };
    LocalTime {
        hour: t.wHour,
        minute: t.wMinute,
        second: t.wSecond,
        month: t.wMonth,
        day: t.wDay,
        weekday: t.wDayOfWeek,
        year: t.wYear,
    }
}

// ---------------------------------------------------------------- network

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Net {
    #[default]
    None,
    Ethernet,
    Wifi,
}

/// The kind of connection that is up and has a default gateway.
pub fn network() -> Net {
    use windows_sys::Win32::NetworkManagement::IpHelper::*;
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 16 * 1024u32;
    let mut buf: Vec<u64> = Vec::new();
    for _ in 0..3 {
        buf.resize(size as usize / 8 + 1, 0);
        let p = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        let rc = unsafe { GetAdaptersAddresses(0, flags, null(), p, &mut size) };
        if rc == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if rc != 0 {
            return Net::None;
        }
        let mut best = Net::None;
        let mut cur = p as *const IP_ADAPTER_ADDRESSES_LH;
        while !cur.is_null() {
            let a = unsafe { &*cur };
            if a.OperStatus == 1 && !a.FirstGatewayAddress.is_null() {
                match a.IfType {
                    6 => return Net::Ethernet, // wired wins, like Windows shows it
                    71 => best = Net::Wifi,
                    _ => {}
                }
            }
            cur = a.Next;
        }
        return best;
    }
    Net::None
}

// ---------------------------------------------------------------- tray overflow

/// Open the hidden-icons flyout of the (hidden) Windows tray.
pub fn open_tray_overflow() {
    // Win+B focuses the tray chevron, Enter opens it. Off the UI thread.
    std::thread::spawn(|| {
        send_keys(&[KEY_WIN, b'B' as u16]);
        // Only press Enter once the taskbar really has focus: anywhere else
        // (an open Quick Settings, say) it would activate the wrong thing.
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(15));
            if unsafe { class_name(GetForegroundWindow()) } == "Shell_TrayWnd" {
                std::thread::sleep(std::time::Duration::from_millis(150));
                if unsafe { class_name(GetForegroundWindow()) } == "Shell_TrayWnd" {
                    send_keys(&[VK_RETURN]);
                }
                return;
            }
        }
    });
}

/// The Windows panels the dock buttons open.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Flyout {
    None = 0,
    Start,
    Search,
    QuickSettings,
    Tray,
    Other, // notification center and other shell popups
}

// Flyout bookkeeping, shared by the dock (clicks) and the event hook.
// A button records what it asked for (PENDING); the next shell window to take
// the foreground is that flyout (OPEN). When it loses the foreground it is
// recorded as CLOSED, with the time, so a click that caused it is not a reopen.
static PENDING_KIND: AtomicU8 = AtomicU8::new(0);
static PENDING_AT: AtomicU64 = AtomicU64::new(0);
static OPEN_KIND: AtomicU8 = AtomicU8::new(0);
static OPEN_HWND: AtomicIsize = AtomicIsize::new(0);
static CLOSED_KIND: AtomicU8 = AtomicU8::new(0);
static CLOSED_AT: AtomicU64 = AtomicU64::new(0);

/// Called by the event hook on every foreground change.
unsafe fn track_flyout(hwnd: HWND) {
    log(|| format!("foreground {:?} {} {}", hwnd, class_name(hwnd), process_path(hwnd as isize)));
    let open = OPEN_HWND.load(Ordering::Relaxed);
    if open != 0 && open != hwnd as isize {
        mark_closed("lost foreground");
    }
    claim(hwnd);
    let by_class = flyout_kind(hwnd);
    if by_class != Flyout::None {
        center_flyout(hwnd, by_class);
    }
}

/// A shell window appeared: if a button just asked for a flyout, this is it.
unsafe fn flyout_shown(hwnd: HWND, event: u32) {
    if PENDING_KIND.load(Ordering::Relaxed) != 0 && is_shell_window(hwnd) {
        log(|| format!("shown ev={event:#x} {:?} {}", hwnd, class_name(hwnd)));
        claim(hwnd);
    }
}

/// The open flyout was hidden, cloaked or destroyed.
unsafe fn flyout_gone(hwnd: HWND, event: u32) {
    if OPEN_HWND.load(Ordering::Relaxed) == hwnd as isize {
        log(|| format!("gone ev={event:#x} {:?}", hwnd));
        mark_closed("hidden");
    }
}

/// Link the window to the button that just asked for a flyout, or recognise it by class.
unsafe fn claim(hwnd: HWND) {
    let pending = PENDING_KIND.load(Ordering::Relaxed);
    let fresh = GetTickCount64().saturating_sub(PENDING_AT.load(Ordering::Relaxed)) < 2000;
    let kind = if pending != 0 && fresh && is_shell_window(hwnd) {
        PENDING_KIND.store(0, Ordering::Relaxed);
        pending
    } else {
        flyout_kind(hwnd) as u8
    };
    if kind != 0 && OPEN_HWND.load(Ordering::Relaxed) != hwnd as isize {
        log(|| format!("open kind={kind} {:?} {}", hwnd, class_name(hwnd)));
        OPEN_KIND.store(kind, Ordering::Relaxed);
        OPEN_HWND.store(hwnd as isize, Ordering::Relaxed);
    }
}

fn mark_closed(why: &str) {
    let kind = OPEN_KIND.swap(0, Ordering::Relaxed);
    OPEN_HWND.store(0, Ordering::Relaxed);
    if kind != 0 {
        log(|| format!("closed kind={kind} ({why})"));
        CLOSED_KIND.store(kind, Ordering::Relaxed);
        CLOSED_AT.store(unsafe { GetTickCount64() }, Ordering::Relaxed);
    }
}

/// Debug trace to %TEMP%\glassbar.log, only when GLASSBAR_LOG is set.
pub fn log(msg: impl FnOnce() -> String) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("GLASSBAR_LOG").is_some()) {
        return;
    }
    use std::io::Write;
    let path = std::env::temp_dir().join("glassbar.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} {}", unsafe { GetTickCount64() }, msg());
    }
}

/// A Windows shell window (Start, Search, Quick Settings, tray...), but not
/// the hidden taskbar itself, which takes focus briefly on Win+B.
unsafe fn is_shell_window(hwnd: HWND) -> bool {
    if class_name(hwnd) == "Shell_TrayWnd" {
        return false;
    }
    process_path(hwnd as isize).to_lowercase().starts_with(r"c:\windows\")
}

unsafe fn flyout_kind(hwnd: HWND) -> Flyout {
    match class_name(hwnd).as_str() {
        "TopLevelWindowForOverflowXamlIsland" | "NotifyIconOverflowWindow" => Flyout::Tray,
        "ControlCenterWindow" => Flyout::QuickSettings,
        "Windows.UI.Core.CoreWindow" | "Xaml_WindowedPopupClass" => {
            let exe = process_path(hwnd as isize).to_lowercase();
            if exe.ends_with("startmenuexperiencehost.exe") {
                Flyout::Start
            } else if exe.ends_with("searchhost.exe") {
                Flyout::Search
            } else if exe.ends_with("shellexperiencehost.exe") || exe.ends_with("shellhost.exe") {
                Flyout::Other
            } else {
                Flyout::None
            }
        }
        _ => Flyout::None,
    }
}

pub enum Toggle {
    Open,
    Close,
    Nothing,
}

/// What a dock button for `kind` should do. Windows closes its flyouts on
/// mouse-down outside them, so by the time our click lands the flyout may
/// have just closed: that click was meant to close it, not reopen it.
pub fn flyout_toggle(kind: Flyout) -> Toggle {
    let decision = unsafe { decide(kind) };
    log(|| {
        let d = match decision {
            Toggle::Open => "open",
            Toggle::Close => "close",
            Toggle::Nothing => "nothing (it just closed)",
        };
        format!("click kind={} -> {d}", kind as u8)
    });
    if matches!(decision, Toggle::Open) {
        PENDING_KIND.store(kind as u8, Ordering::Relaxed);
        PENDING_AT.store(unsafe { GetTickCount64() }, Ordering::Relaxed);
    }
    decision
}

unsafe fn decide(kind: Flyout) -> Toggle {
    let fg = GetForegroundWindow();
    let open_hwnd = OPEN_HWND.load(Ordering::Relaxed);
    if open_hwnd != 0 && OPEN_KIND.load(Ordering::Relaxed) == kind as u8 {
        let h = open_hwnd as HWND;
        if h == fg && is_showing(h) {
            return Toggle::Close;
        }
        // It was open and no event said it closed: the mouse-down of this click did.
        mark_closed("closed by this click");
        return Toggle::Nothing;
    }
    if flyout_kind(fg) == kind {
        return Toggle::Close;
    }
    let ago = GetTickCount64().saturating_sub(CLOSED_AT.load(Ordering::Relaxed));
    if CLOSED_KIND.load(Ordering::Relaxed) == kind as u8 && ago < 600 {
        return Toggle::Nothing;
    }
    Toggle::Open
}

/// Visible and not cloaked by DWM.
unsafe fn is_showing(h: HWND) -> bool {
    let mut cloaked = 0u32;
    DwmGetWindowAttribute(h, DWMWA_CLOAKED as u32, &mut cloaked as *mut _ as *mut c_void, 4);
    IsWindowVisible(h) != 0 && cloaked == 0
}

/// Close the flyout that has the foreground.
pub fn close_flyout() {
    send_keys(&[VK_ESCAPE]);
}

/// Windows anchors its flyouts to the right corner; move them over the dock.
unsafe fn center_flyout(hwnd: HWND, kind: Flyout) {
    let overflow = kind == Flyout::Tray;
    let mon = primary_monitor().rect;
    let mut r: RECT = zeroed();
    GetWindowRect(hwnd, &mut r);
    let w = r.right - r.left;
    if w <= 0 || w >= mon.r - mon.l {
        return;
    }
    let x = mon.l + (mon.r - mon.l - w) / 2;
    // The overflow anchors to the hidden taskbar and would cover the dock:
    // sit it on the work area instead, like the other panels.
    let y = if overflow { primary_monitor().work.b - (r.bottom - r.top) } else { r.top };
    if (x - r.left).abs() > 2 || y != r.top {
        SetWindowPos(hwnd, null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
    if overflow {
        // Opened from the keyboard, it draws a focus ring on the first icon.
        // A click on its empty padding switches it to pointer mode.
        let (cx, cy) = (x + 6, y + (r.bottom - r.top) - 6);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            click_at(cx, cy);
        });
    }
}

/// Click at a screen point without visibly moving the cursor.
fn click_at(x: i32, y: i32) {
    unsafe {
        let mut old: POINT = zeroed();
        GetCursorPos(&mut old);
        SetCursorPos(x, y);
        let input = |flags| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        };
        let inputs = [input(MOUSEEVENTF_LEFTDOWN), input(MOUSEEVENTF_LEFTUP)];
        SendInput(2, inputs.as_ptr(), size_of::<INPUT>() as i32);
        SetCursorPos(old.x, old.y);
    }
}

pub fn find_window(title: &str) -> isize {
    let t = wide(title);
    unsafe { FindWindowW(null(), t.as_ptr()) as isize }
}

pub fn focus(hwnd: isize) {
    unsafe {
        SetForegroundWindow(hwnd as HWND);
    }
}
