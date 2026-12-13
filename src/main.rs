#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod sys;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Id, Painter,
    Pos2, Rect, Response, Sense, Stroke, TextureHandle, TextureOptions, ViewportBuilder, ViewportId,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use sys::WinInfo;

// Layout, in logical points. The window is exactly the dock.
const BAR_H: f32 = 46.0;
const GAP: f32 = 8.0; // space between dock and screen edge
const RESERVED: f32 = BAR_H + 2.0 * GAP; // strip kept free of maximized windows
const PAD: f32 = 5.0;
const BTN: f32 = 36.0;
const SLOT: f32 = 40.0;
const ICON: f32 = 22.0;
const DIV: f32 = 11.0;
const TRAY_W: f32 = 24.0;
const CLOCK_W: f32 = 58.0;
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const MONTHS_LONG: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MIN_FRAME: Duration = Duration::from_millis(16); // cap animations at ~60 fps

// Calendar panel.
const CAL_TITLE: &str = "GlassBar Calendar";
const CAL_PAD: f32 = 18.0;
const CELL: f32 = 40.0;
const CAL_W: f32 = 7.0 * CELL + 2.0 * CAL_PAD;
const CAL_H: f32 = 486.0;
const CAL_GAP: f32 = 8.0; // between panel and dock
const CAL_SLIDE: f32 = 28.0; // how far it rises while opening

/// Set by the window-event hook; tells the UI to re-read the window list.
static DIRTY: AtomicBool = AtomicBool::new(true);

// Auto-hide over fullscreen apps. While the dock is tucked away, a small
// background thread watches for the cursor touching the bottom edge under it.
const HIDE_DELAY: Duration = Duration::from_millis(700); // grace period after the cursor leaves
const REVEAL_MARGIN: f32 = 40.0; // how far above the dock the cursor may stray
static EDGE_WATCH: AtomicBool = AtomicBool::new(false);
static EDGE_HIT: AtomicBool = AtomicBool::new(false);
static ZONE_L: AtomicI32 = AtomicI32::new(0);
static ZONE_R: AtomicI32 = AtomicI32::new(0);
static ZONE_B: AtomicI32 = AtomicI32::new(0);

fn spawn_edge_watcher(ctx: egui::Context) -> std::thread::Thread {
    std::thread::spawn(move || {
        let mut streak = 0;
        loop {
            if !EDGE_WATCH.load(Ordering::Relaxed) {
                streak = 0;
                std::thread::park();
                continue;
            }
            std::thread::sleep(Duration::from_millis(40));
            let (x, y) = sys::cursor_pos();
            let at_edge = y >= ZONE_B.load(Ordering::Relaxed) - 2
                && x >= ZONE_L.load(Ordering::Relaxed)
                && x <= ZONE_R.load(Ordering::Relaxed);
            streak = if at_edge { streak + 1 } else { 0 };
            // Two ticks in a row, so a cursor merely swept past doesn't pop it up.
            if streak >= 2 {
                streak = 0;
                EDGE_WATCH.store(false, Ordering::Relaxed);
                EDGE_HIT.store(true, Ordering::Relaxed);
                ctx.request_repaint();
            }
        }
    })
    .thread()
    .clone()
}

#[derive(Clone, Copy, PartialEq)]
struct Theme {
    light: bool,
    fill: Color32,
    text: Color32,
    dim: Color32,
    hover: Color32,
    divider: Color32,
    acrylic_tint: u32, // 0xAABBGGRR
}

impl Theme {
    fn new(light: bool) -> Self {
        if light {
            Theme {
                light,
                fill: Color32::TRANSPARENT,
                text: Color32::from_rgb(24, 24, 32),
                dim: Color32::from_rgb(86, 88, 102),
                hover: Color32::from_black_alpha(14),
                divider: Color32::from_black_alpha(22),
                acrylic_tint: 0xE0F3F3F3,
            }
        } else {
            Theme {
                light,
                fill: Color32::TRANSPARENT,
                text: Color32::from_rgb(242, 242, 248),
                dim: Color32::from_rgb(168, 170, 186),
                hover: Color32::from_white_alpha(18),
                divider: Color32::from_white_alpha(26),
                acrylic_tint: 0xE0202020,
            }
        }
    }
}

fn main() -> eframe::Result<()> {
    if std::env::args().any(|a| a == "--restore") {
        sys::force_restore();
        return Ok(());
    }
    if !sys::single_instance() {
        return Ok(());
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        sys::restore_taskbar();
        prev(info);
    }));

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("GlassBar")
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_taskbar(false)
            .with_resizable(false)
            .with_position([0.0, 0.0])
            .with_inner_size([400.0, BAR_H]),
        persist_window: false,
        ..Default::default()
    };
    let result = eframe::run_native("GlassBar", options, Box::new(|cc| Ok(Box::new(GlassBar::new(&cc.egui_ctx)))));
    sys::restore_taskbar();
    result
}

// ---------------------------------------------------------------- model

struct Group {
    key: String,
    exe: String,
    windows: Vec<WinInfo>,
    pinned: bool,
}

impl Group {
    fn name(&self) -> String {
        std::path::Path::new(&self.exe)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "App".into())
    }
}

enum MenuRequest {
    App { key: String, exe: String, pinned: bool, has_windows: bool, x: f32 },
    Bar { x: f32 },
}

struct GlassBar {
    hwnd: isize,
    ready: bool,
    monitor: Option<sys::Rc>,
    placed: Option<(i32, i32, i32, i32)>,
    scale: f32,
    theme: Theme,
    windows: Vec<WinInfo>,
    order: Vec<String>,
    pinned: Vec<String>,
    icons: HashMap<String, Option<TextureHandle>>,
    foreground: isize,
    battery: Option<(u8, bool)>,
    net: sys::Net,
    accent: Color32,
    topmost: bool,
    last_health: Instant,
    last_frame: Instant,
    cal: Calendar,
    fullscreen: bool,    // the foreground app covers the whole monitor
    revealed: bool,      // shown over it because the cursor hit the bottom edge
    last_inside: Instant, // last time the cursor was over the revealed dock
    slide: f32,          // 0 = in place, 1 = fully below the screen
    watcher: std::thread::Thread,
}

#[derive(Default)]
struct Calendar {
    open: bool,
    opened_at: Option<Instant>,
    hwnd: isize,
    year: i32,
    month: u32, // 1..=12
    nav_at: Option<Instant>,
    nav_dir: i32,
    closed_at: Option<Instant>,
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// 0 = Sunday.
fn weekday(y: i32, m: u32, d: u32) -> u32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    ((y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d as i32).rem_euclid(7)) as u32
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

fn group_key(w: &WinInfo) -> String {
    let exe = w.exe.to_lowercase();
    if exe.is_empty() || exe.ends_with("applicationframehost.exe") {
        format!("hwnd:{}", w.hwnd)
    } else {
        exe
    }
}

fn pinned_file() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| ".".into());
    base.join("GlassBar").join("pinned.txt")
}

impl GlassBar {
    fn new(ctx: &egui::Context) -> Self {
        setup_fonts(ctx);
        let waker = ctx.clone();
        sys::watch_windows(move || {
            if !DIRTY.swap(true, Ordering::Relaxed) {
                waker.request_repaint_after(Duration::from_millis(50));
            }
        });
        let light = sys::light_theme();
        sys::set_menu_theme(light);
        let [r, g, b] = sys::accent_color();
        let pinned = std::fs::read_to_string(pinned_file())
            .map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
            .unwrap_or_default();
        Self {
            hwnd: 0,
            ready: false,
            monitor: None,
            placed: None,
            scale: 1.0,
            theme: Theme::new(light),
            windows: Vec::new(),
            order: Vec::new(),
            pinned,
            icons: HashMap::new(),
            foreground: 0,
            battery: None,
            net: sys::Net::None,
            accent: Color32::from_rgb(r, g, b),
            topmost: true,
            last_health: Instant::now(),
            last_frame: Instant::now(),
            cal: Calendar::default(),
            fullscreen: false,
            revealed: false,
            last_inside: Instant::now(),
            slide: 0.0,
            watcher: spawn_edge_watcher(ctx.clone()),
        }
    }

    fn save_pins(&self) {
        let path = pinned_file();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, self.pinned.join("\n"));
    }

    fn attach(&mut self, frame: &eframe::Frame) {
        if let Ok(handle) = frame.window_handle() {
            if let RawWindowHandle::Win32(h) = handle.as_raw() {
                self.hwnd = h.hwnd.get();
            }
        }
        if self.hwnd == 0 {
            return;
        }
        sys::prepare_window(self.hwnd);
        sys::set_acrylic(self.hwnd, self.theme.acrylic_tint);
        sys::take_over(self.hwnd);
        self.reserve();
        self.ready = true;
    }

    /// Reserve a strip at the bottom of the primary monitor for the dock.
    fn reserve(&mut self) {
        let m = sys::primary_monitor();
        sys::appbar_remove(self.hwnd);
        sys::appbar_register(self.hwnd, m.rect, (RESERVED * m.scale).round() as i32);
        self.monitor = Some(m.rect);
        self.scale = m.scale;
        self.placed = None;
    }

    /// Size the window to the dock and center it above the bottom edge.
    fn place(&mut self, width_pts: f32) {
        let Some(mon) = self.monitor else { return };
        let w = (width_pts * self.scale).round() as i32;
        let h = (BAR_H * self.scale).round() as i32;
        let x = mon.l + (mon.r - mon.l - w) / 2;
        let gap = (GAP * self.scale).round() as i32;
        let y = mon.b - gap - h + (self.slide * (h + gap) as f32).round() as i32;
        if self.placed != Some((x, y, w, h)) {
            sys::place_window(self.hwnd, x, y, w, h, self.topmost);
            self.placed = Some((x, y, w, h));
        }
        ZONE_L.store(x, Ordering::Relaxed);
        ZONE_R.store(x + w, Ordering::Relaxed);
        ZONE_B.store(mon.b, Ordering::Relaxed);
    }

    /// Over a fullscreen app the dock slides off the bottom of the screen and
    /// comes back while the cursor rests on the bottom edge beneath it.
    fn autohide(&mut self, ctx: &egui::Context) {
        let Some(mon) = self.monitor else { return };
        let fs = sys::is_fullscreen(self.foreground, mon) && !self.cal.open;
        if fs != self.fullscreen {
            self.fullscreen = fs;
            self.revealed = false;
        }
        if self.fullscreen {
            if EDGE_HIT.swap(false, Ordering::Relaxed) {
                self.revealed = true;
                self.last_inside = Instant::now();
            }
            if self.revealed {
                if let Some((x, y, w, _)) = self.placed {
                    let m = (REVEAL_MARGIN * self.scale) as i32;
                    let (cx, cy) = sys::cursor_pos();
                    if cx >= x - m && cx <= x + w + m && cy >= y - m {
                        self.last_inside = Instant::now();
                    } else if self.last_inside.elapsed() > HIDE_DELAY {
                        self.revealed = false;
                    }
                }
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        } else {
            EDGE_HIT.store(false, Ordering::Relaxed);
        }

        let shown = !self.fullscreen || self.revealed;
        let watch = !shown;
        if EDGE_WATCH.swap(watch, Ordering::Relaxed) != watch && watch {
            self.watcher.unpark();
        }
        let t = ctx.animate_bool_with_time(Id::new("dock-shown"), shown, 0.22);
        self.slide = 1.0 - ease_out(t);
        // Stay on top while any of the dock is on screen, so it can slide
        // over the game; once gone, drop behind everything.
        let want_top = t > 0.0;
        if want_top != self.topmost {
            sys::set_topmost(self.hwnd, want_top);
            self.topmost = want_top;
        }
    }

    fn poll(&mut self) {
        self.windows = sys::enum_windows(self.hwnd);
        let fg = sys::foreground();
        if fg != self.hwnd {
            self.foreground = fg;
        }

        let keys: Vec<String> = self.windows.iter().map(group_key).collect();
        self.order.retain(|k| keys.contains(k));
        for k in keys {
            if !self.order.contains(&k) {
                self.order.push(k);
            }
        }
        let pinned: Vec<String> = self.pinned.iter().map(|p| p.to_lowercase()).collect();
        let order = &self.order;
        self.icons.retain(|k, _| order.contains(k) || pinned.contains(k));
    }

    /// Explorer likes to undo our changes (restarts, resolution changes).
    fn health_check(&mut self) {
        if sys::tray_visible() {
            sys::show_tray(false);
        }
        if !sys::tray_autohide() {
            sys::set_tray_autohide(true);
        }
        let m = sys::primary_monitor();
        let reserved = (RESERVED * m.scale).round() as i32;
        if Some(m.rect) != self.monitor || (m.work.b - (m.rect.b - reserved)).abs() > 1 {
            self.reserve();
        }
        let light = sys::light_theme();
        if light != self.theme.light {
            self.theme = Theme::new(light);
            sys::set_acrylic(self.hwnd, self.theme.acrylic_tint);
            if self.cal.hwnd != 0 {
                sys::set_acrylic(self.cal.hwnd, self.theme.acrylic_tint);
            }
            sys::set_menu_theme(light);
        }
        let [r, g, b] = sys::accent_color();
        self.accent = Color32::from_rgb(r, g, b);
        self.battery = sys::battery();
        self.net = sys::network();
    }

    fn groups(&self) -> Vec<Group> {
        let mut groups: Vec<Group> = self
            .pinned
            .iter()
            .map(|p| Group { key: p.to_lowercase(), exe: p.clone(), windows: Vec::new(), pinned: true })
            .collect();
        let pinned_count = groups.len();
        for w in &self.windows {
            let key = group_key(w);
            match groups.iter_mut().find(|g| g.key == key) {
                Some(g) => g.windows.push(w.clone()),
                None => groups.push(Group { key, exe: w.exe.clone(), windows: vec![w.clone()], pinned: false }),
            }
        }
        let pos = |k: &str| self.order.iter().position(|o| o == k).unwrap_or(usize::MAX);
        groups[pinned_count..].sort_by_key(|g| pos(&g.key));
        groups
    }

    fn icon(&mut self, ctx: &egui::Context, g: &Group) -> Option<TextureHandle> {
        if let Some(t) = self.icons.get(&g.key) {
            return t.clone();
        }
        let size = (ICON * 1.25 * ctx.pixels_per_point()).round() as i32;
        let tex = sys::icon_for(&g.exe, g.windows.first().map(|w| w.hwnd), size).map(|img| {
            let image = egui::ColorImage::from_rgba_unmultiplied([img.w, img.h], &img.px);
            ctx.load_texture(&g.key, image, TextureOptions::LINEAR)
        });
        self.icons.insert(g.key.clone(), tex.clone());
        tex
    }

    fn click_group(&self, g: &Group) {
        let Some(first) = g.windows.first() else {
            sys::launch(&g.exe);
            return;
        };
        match g.windows.iter().position(|w| w.hwnd == self.foreground) {
            Some(i) if g.windows.len() == 1 => {
                if sys::is_minimized(g.windows[i].hwnd) {
                    sys::activate(g.windows[i].hwnd)
                } else {
                    sys::minimize(g.windows[i].hwnd)
                }
            }
            Some(i) => sys::activate(g.windows[(i + 1) % g.windows.len()].hwnd),
            None => sys::activate(first.hwnd),
        }
    }

    fn show_menu(&mut self, req: MenuRequest, ctx: &egui::Context) {
        const NEW: u32 = 1;
        const PIN: u32 = 2;
        const UNPIN: u32 = 3;
        const CLOSE: u32 = 4;
        const TASKMGR: u32 = 10;
        const SETTINGS: u32 = 11;
        const QUIT: u32 = 12;
        const AUTOSTART: u32 = 13;

        let mut items: Vec<(u32, &str)> = Vec::new();
        let x = match &req {
            MenuRequest::App { key, exe, pinned, has_windows, x } => {
                if !exe.is_empty() && !key.starts_with("hwnd:") {
                    items.push((NEW, "New window"));
                    items.push(if *pinned { (UNPIN, "Unpin from dock") } else { (PIN, "Pin to dock") });
                }
                if *has_windows {
                    if !items.is_empty() {
                        items.push((0, ""));
                    }
                    items.push((CLOSE, "Close window"));
                }
                *x
            }
            MenuRequest::Bar { x } => {
                let auto = if sys::autostart_enabled() { AUTOSTART | sys::MENU_CHECKED } else { AUTOSTART };
                items.extend([
                    (TASKMGR, "Task Manager"),
                    (SETTINGS, "Personalization"),
                    (0, ""),
                    (auto, "Start with Windows"),
                    (QUIT, "Quit GlassBar"),
                ]);
                *x
            }
        };
        if items.is_empty() {
            return;
        }
        let win = sys::window_rect(self.hwnd);
        let ppp = ctx.pixels_per_point();
        let cmd = sys::popup_menu(self.hwnd, &items, win.l + (x * ppp) as i32, win.t - (6.0 * ppp) as i32);

        match (cmd, req) {
            (NEW, MenuRequest::App { exe, .. }) => sys::launch(&exe),
            (PIN, MenuRequest::App { exe, .. }) => {
                if !self.pinned.iter().any(|p| p.eq_ignore_ascii_case(&exe)) {
                    self.pinned.push(exe);
                    self.save_pins();
                }
            }
            (UNPIN, MenuRequest::App { exe, .. }) => {
                self.pinned.retain(|p| !p.eq_ignore_ascii_case(&exe));
                self.save_pins();
            }
            (CLOSE, MenuRequest::App { key, .. }) => {
                for w in self.windows.iter().filter(|w| group_key(w) == key) {
                    sys::close(w.hwnd);
                }
            }
            (TASKMGR, _) => sys::launch("taskmgr.exe"),
            (SETTINGS, _) => sys::launch("ms-settings:personalization"),
            (AUTOSTART, _) => sys::set_autostart(!sys::autostart_enabled()),
            (QUIT, _) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }

    // ------------------------------------------------------------ drawing

    fn status_w(&self) -> f32 {
        if self.battery.is_some() {
            78.0
        } else {
            52.0
        }
    }

    fn dock_width(&self, apps: usize) -> f32 {
        PAD + 2.0 * BTN + DIV + apps as f32 * SLOT + DIV + TRAY_W + self.status_w() + CLOCK_W + PAD
    }

    fn draw(&mut self, ui: &mut egui::Ui, groups: &[Group]) -> Option<MenuRequest> {
        let ctx = ui.ctx().clone();
        let th = self.theme;
        let accent = self.accent;
        let dock = ui.max_rect();
        let painter = ui.painter().clone();
        let mut menu = None;

        painter.rect_filled(dock, CornerRadius::ZERO, th.fill); // DWM rounds the corners
        if ui.interact(dock, Id::new("dock-bg"), Sense::click()).secondary_clicked() {
            menu = Some(MenuRequest::Bar { x: dock.center().x });
        }

        let item = |x: f32, w: f32| Rect::from_min_size(pos2(x, dock.top() + 4.0), vec2(w, BAR_H - 8.0));
        let mut x = dock.left() + PAD;

        // Launcher + search.
        for id in ["start", "search"] {
            let r = item(x, BTN);
            let resp = ui.interact(r, Id::new(id), Sense::click());
            let t = hover_fx(&ctx, &painter, &resp, r, &th);
            if id == "start" {
                draw_launcher_glyph(&painter, r.center(), accent, t);
                if resp.clicked() {
                    flyout_button(sys::Flyout::Start, || sys::send_keys(&[sys::KEY_WIN]));
                }
            } else {
                glyph(&painter, r.center(), '\u{E721}', 14.0, th.text);
                if resp.clicked() {
                    flyout_button(sys::Flyout::Search, || sys::send_keys(&[sys::KEY_WIN, b'S' as u16]));
                }
            }
            if resp.secondary_clicked() {
                menu = Some(MenuRequest::Bar { x: r.center().x });
            }
            x += BTN;
        }
        divider(&painter, x + DIV / 2.0, &dock, &th);
        x += DIV;

        // Apps.
        for g in groups {
            let slot = item(x, SLOT);
            x += SLOT;
            let resp = ui.interact(slot, Id::new(("app", &g.key)), Sense::click());
            let t = hover_fx(&ctx, &painter, &resp, slot, &th);
            let press = ctx.animate_bool_with_time(Id::new(("press", &g.key)), resp.is_pointer_button_down_on(), 0.08);
            let scale = 1.0 + 0.1 * t - 0.1 * press;
            let c = slot.center() + vec2(0.0, -1.0);
            let icon_rect = Rect::from_center_size(c, vec2(ICON * scale, ICON * scale));
            match self.icon(&ctx, g) {
                Some(tex) => {
                    painter.image(tex.id(), icon_rect, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
                }
                None => {
                    painter.rect_filled(icon_rect, CornerRadius::same(6), accent.gamma_multiply(0.7));
                    let letter = g.name().chars().next().unwrap_or('?').to_uppercase().to_string();
                    painter.text(c, Align2::CENTER_CENTER, letter, FontId::new(12.0, semibold()), Color32::WHITE);
                }
            }

            // Indicator: accent pill when focused, a soft dot when merely running.
            let focused = g.windows.iter().any(|w| w.hwnd == self.foreground);
            let target = if focused { 12.0 } else if g.windows.is_empty() { 0.0 } else { 4.0 };
            let width = ctx.animate_value_with_time(Id::new(("ind", &g.key)), target, 0.18);
            if width > 0.5 {
                let color = if focused { accent } else { th.dim.gamma_multiply(0.8) };
                painter.rect_filled(
                    Rect::from_center_size(pos2(slot.center().x, dock.bottom() - 3.5), vec2(width, 2.5)),
                    CornerRadius::same(2),
                    color,
                );
            }

            if resp.clicked() {
                self.click_group(g);
            }
            if resp.middle_clicked() && !g.exe.is_empty() {
                sys::launch(&g.exe);
            }
            if resp.secondary_clicked() {
                menu = Some(MenuRequest::App {
                    key: g.key.clone(),
                    exe: g.exe.clone(),
                    pinned: g.pinned,
                    has_windows: !g.windows.is_empty(),
                    x: slot.center().x,
                });
            }
        }
        divider(&painter, x + DIV / 2.0, &dock, &th);
        x += DIV;

        // Hidden tray icons.
        let tray = item(x, TRAY_W);
        let resp = ui.interact(tray, Id::new("tray"), Sense::click());
        hover_fx(&ctx, &painter, &resp, tray, &th);
        glyph(&painter, tray.center(), '\u{E70E}', 10.0, th.text);
        if resp.clicked() {
            flyout_button(sys::Flyout::Tray, sys::open_tray_overflow);
        }
        x += TRAY_W;

        // Network / volume / battery → Quick Settings.
        let status = item(x, self.status_w());
        let resp = ui.interact(status, Id::new("status"), Sense::click());
        hover_fx(&ctx, &painter, &resp, status, &th);
        let cy = status.center().y;
        let mut gx = status.left() + 14.0;
        let net = match self.net {
            sys::Net::Ethernet => '\u{E839}',
            sys::Net::Wifi => '\u{E701}',
            sys::Net::None => '\u{E774}', // globe = no internet, as in Windows
        };
        glyph(&painter, pos2(gx, cy), net, 13.0, th.text);
        gx += 24.0;
        glyph(&painter, pos2(gx, cy), '\u{E767}', 13.0, th.text);
        if let Some((pct, charging)) = self.battery {
            gx += 26.0;
            let level = (pct as u32 + 5) / 10;
            let code = match (charging, level) {
                (false, 10..) => 0xE83F,
                (false, l) => 0xE850 + l,
                (true, 10..) => 0xE83E,
                (true, l) => 0xE85A + l,
            };
            glyph(&painter, pos2(gx, cy), char::from_u32(code).unwrap_or('?'), 13.0, th.text);
        }
        if resp.clicked() {
            flyout_button(sys::Flyout::QuickSettings, || sys::send_keys(&[sys::KEY_WIN, b'A' as u16]));
        }
        x += self.status_w();

        // Clock → calendar & notifications.
        let now = sys::local_time();
        let h12 = if now.hour % 12 == 0 { 12 } else { now.hour % 12 };
        let clock = item(x, CLOCK_W);
        let resp = ui.interact(clock, Id::new("clock"), Sense::click());
        hover_fx(&ctx, &painter, &resp, clock, &th);
        let cc = clock.center();
        painter.text(
            pos2(cc.x, cc.y + 0.5),
            Align2::CENTER_BOTTOM,
            format!("{h12}:{:02}", now.minute),
            FontId::new(12.5, semibold()),
            th.text,
        );
        let month = MONTHS[(now.month.clamp(1, 12) - 1) as usize];
        painter.text(pos2(cc.x, cc.y + 1.5), Align2::CENTER_TOP, format!("{month} {}", now.day), FontId::proportional(10.0), th.dim);
        if resp.clicked() {
            self.toggle_calendar();
        }
        menu
    }

    fn toggle_calendar(&mut self) {
        if self.cal.open {
            self.cal.open = false;
            return;
        }
        // Clicking the clock first takes focus from the calendar, which closes
        // it; that same click must not open it again.
        if self.cal.closed_at.is_some_and(|t| t.elapsed() < Duration::from_millis(400)) {
            return;
        }
        let now = sys::local_time();
        self.cal.open = true;
        self.cal.opened_at = Some(Instant::now());
        self.cal.year = now.year as i32;
        self.cal.month = now.month as u32;
        self.cal.nav_at = None;
    }

    /// The calendar lives in its own small window, created only while shown.
    fn calendar(&mut self, ctx: &egui::Context) {
        let t = ctx.animate_bool_with_time(Id::new("cal-anim"), self.cal.open, 0.2);
        if t <= 0.0 && !self.cal.open {
            self.cal.hwnd = 0;
            return;
        }
        let Some(mon) = self.monitor else { return };
        let s = self.scale;
        let x = (mon.l as f32 + (mon.r - mon.l) as f32 / 2.0) / s - CAL_W / 2.0;
        let bottom = mon.b as f32 / s - GAP - BAR_H - CAL_GAP;
        let y = bottom - CAL_H + (1.0 - ease_out(t)) * CAL_SLIDE;

        let builder = ViewportBuilder::default()
            .with_title(CAL_TITLE)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_taskbar(false)
            .with_resizable(false)
            .with_inner_size([CAL_W, CAL_H])
            .with_position([x, y]);
        let th = self.theme;
        let accent = self.accent;
        let opened_at = self.cal.opened_at;
        let mut close = false;
        let mut act = CalAction::default();
        let slide = match self.cal.nav_at {
            Some(at) => (self.cal.nav_dir, (at.elapsed().as_secs_f32() / 0.18).min(1.0)),
            None => (0, 1.0),
        };
        if slide.1 < 1.0 {
            ctx.request_repaint();
        }
        let (year, month) = (self.cal.year, self.cal.month);
        let mut new_hwnd = None;
        let cal_hwnd = self.cal.hwnd;

        ctx.show_viewport_immediate(ViewportId::from_hash_of("calendar"), builder, |cctx, _| {
            if cal_hwnd == 0 {
                let h = sys::find_window(CAL_TITLE);
                if h != 0 {
                    sys::set_acrylic(h, th.acrylic_tint);
                    sys::focus(h);
                    new_hwnd = Some(h);
                }
            }
            if t < 1.0 {
                cctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos2(x, y)));
            }
            let lost_focus = cctx.input(|i| i.viewport().focused == Some(false));
            let settled = opened_at.is_some_and(|o| o.elapsed() > Duration::from_millis(300));
            if (lost_focus && settled) || cctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                close = true;
            }
            egui::CentralPanel::default().frame(egui::Frame::default()).show(cctx, |ui| {
                ui.set_opacity(ease_out(t));
                act = draw_calendar(ui, &th, accent, year, month, slide);
            });
        });

        if let Some(h) = new_hwnd {
            self.cal.hwnd = h;
        }
        if act.nav != 0 {
            let m = self.cal.month as i32 - 1 + act.nav;
            self.cal.year += m.div_euclid(12);
            self.cal.month = (m.rem_euclid(12) + 1) as u32;
            self.cal.nav_at = Some(Instant::now());
            self.cal.nav_dir = act.nav;
        }
        if act.today {
            let now = sys::local_time();
            let dir = (now.year as i32 * 12 + now.month as i32) - (self.cal.year * 12 + self.cal.month as i32);
            self.cal.year = now.year as i32;
            self.cal.month = now.month as u32;
            self.cal.nav_at = Some(Instant::now());
            self.cal.nav_dir = dir.signum();
        }
        if act.notifications {
            self.cal.open = false;
            sys::send_keys(&[sys::KEY_WIN, b'N' as u16]);
        }
        if close && self.cal.open {
            self.cal.open = false;
            self.cal.closed_at = Some(Instant::now());
        }
    }
}

impl eframe::App for GlassBar {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // Never render faster than ~60 fps, even while animating.
        let since = self.last_frame.elapsed();
        if since < MIN_FRAME {
            std::thread::sleep(MIN_FRAME - since);
        }
        self.last_frame = Instant::now();

        if !self.ready {
            self.attach(frame);
            self.health_check();
        }
        if self.last_health.elapsed() >= Duration::from_secs(5) {
            self.health_check();
            DIRTY.store(true, Ordering::Relaxed); // also catch anything the hook missed
            self.last_health = Instant::now();
        }
        if DIRTY.swap(false, Ordering::Relaxed) {
            self.poll();
        }

        let mut groups = self.groups();
        if let Some(mon) = self.monitor {
            let room = (mon.r - mon.l) as f32 / self.scale - 2.0 * GAP - self.dock_width(0);
            groups.truncate(((room / SLOT).floor() as usize).max(1));
        }
        if self.ready {
            self.autohide(ctx);
            self.place(self.dock_width(groups.len()));
        }

        let mut menu = None;
        egui::CentralPanel::default()
            .frame(egui::Frame::default())
            .show(ctx, |ui| menu = self.draw(ui, &groups));
        if let Some(req) = menu {
            self.show_menu(req, ctx);
        }
        self.calendar(ctx);

        // Idle: sleep until the clock's next minute or the next health check,
        // but look again within a second for an app going fullscreen in place.
        let t = sys::local_time();
        let to_minute = Duration::from_secs(60 - t.second.min(59) as u64);
        let to_health = Duration::from_secs(5).saturating_sub(self.last_health.elapsed());
        let wait = to_minute.min(to_health).min(Duration::from_secs(1));
        ctx.request_repaint_after(wait.max(Duration::from_millis(100)));
    }
}

impl Drop for GlassBar {
    fn drop(&mut self) {
        sys::restore_taskbar();
    }
}

/// A dock button that opens a Windows flyout and closes it on a second click.
fn flyout_button(kind: sys::Flyout, open: impl FnOnce()) {
    match sys::flyout_toggle(kind) {
        sys::Toggle::Open => open(),
        sys::Toggle::Close => sys::close_flyout(),
        sys::Toggle::Nothing => {}
    }
}

// ---------------------------------------------------------------- calendar

/// What the user did inside the calendar this frame.
#[derive(Default)]
struct CalAction {
    nav: i32,           // months to move: -1, 0 or +1
    today: bool,        // jump back to the current month
    notifications: bool, // open the Windows notification center
}

/// `slide` is the month-change animation: (direction, progress 0..1).
fn draw_calendar(ui: &mut egui::Ui, th: &Theme, accent: Color32, year: i32, month: u32, slide: (i32, f32)) -> CalAction {
    let ctx = ui.ctx().clone();
    let full = ui.max_rect();
    let p = ui.painter().clone();
    let now = sys::local_time();
    let left = full.left() + CAL_PAD;
    let right = full.right() - CAL_PAD;
    let mut act = CalAction::default();

    // Clock: large light numerals, AM/PM and the full date underneath.
    let h12 = if now.hour % 12 == 0 { 12 } else { now.hour % 12 };
    let time = format!("{h12}:{:02}", now.minute);
    let time_font = FontId::new(44.0, light());
    let tw = p.layout_no_wrap(time.clone(), time_font.clone(), th.text).size().x;
    p.text(pos2(left - 2.0, full.top() + 10.0), Align2::LEFT_TOP, time, time_font, th.text);
    let ampm = if now.hour < 12 { "AM" } else { "PM" };
    p.text(pos2(left + tw + 4.0, full.top() + 50.0), Align2::LEFT_BOTTOM, ampm, FontId::new(13.0, semibold()), th.dim);
    let date = format!(
        "{}, {} {}",
        DAYS[(now.weekday % 7) as usize],
        MONTHS_LONG[(now.month.clamp(1, 12) - 1) as usize],
        now.day
    );
    p.text(pos2(left, full.top() + 70.0), Align2::LEFT_TOP, date, FontId::proportional(13.0), th.dim);
    p.line_segment([pos2(left, full.top() + 100.0), pos2(right, full.top() + 100.0)], Stroke::new(1.0, th.divider));

    // Month header: title slides with the grid; "Today" pill when away; arrows.
    let (dir, st) = slide;
    let e = ease_out(st);
    let shift = (1.0 - e) * 14.0 * dir as f32;
    let fade = e;
    let header_y = full.top() + 126.0;
    let title = format!("{} {}", MONTHS_LONG[(month - 1) as usize], year);
    p.text(
        pos2(left, header_y + shift * 0.5),
        Align2::LEFT_CENTER,
        title,
        FontId::new(15.0, semibold()),
        th.text.gamma_multiply(fade),
    );
    let away = !(year == now.year as i32 && month == now.month as u32);
    let away_t = ctx.animate_bool_with_time(Id::new("cal-away"), away, 0.15);
    if away_t > 0.0 {
        let r = Rect::from_center_size(pos2(right - 104.0, header_y), vec2(52.0, 24.0));
        let resp = ui.interact(r, Id::new("cal-today"), Sense::click());
        let h = ctx.animate_bool_with_time(resp.id, resp.hovered(), 0.12);
        p.rect_filled(r, CornerRadius::same(12), accent.gamma_multiply(0.18 + 0.12 * h).gamma_multiply(away_t));
        p.text(r.center(), Align2::CENTER_CENTER, "Today", FontId::new(12.0, semibold()), accent.lerp_to_gamma(th.text, 0.35).gamma_multiply(away_t));
        if resp.clicked() && away {
            act.today = true;
        }
    }
    for (i, (ch, step)) in [('\u{E70E}', -1), ('\u{E70D}', 1)].into_iter().enumerate() {
        let r = Rect::from_center_size(pos2(right - 46.0 + i as f32 * 34.0, header_y), vec2(30.0, 30.0));
        let resp = ui.interact(r, Id::new(("cal-nav", i)), Sense::click());
        let h = ctx.animate_bool_with_time(resp.id, resp.hovered(), 0.12);
        if h > 0.0 {
            p.circle_filled(r.center(), 15.0, th.hover.gamma_multiply(h));
        }
        let press = if resp.is_pointer_button_down_on() { 0.85 } else { 1.0 };
        glyph(&p, r.center(), ch, 11.0 * press, th.text);
        if resp.clicked() {
            act.nav = step;
        }
    }

    // Weekday initials.
    let grid_top = header_y + 22.0;
    for (i, d) in ["S", "M", "T", "W", "T", "F", "S"].iter().enumerate() {
        let c = pos2(left + (i as f32 + 0.5) * CELL, grid_top + 10.0);
        p.text(c, Align2::CENTER_CENTER, *d, FontId::new(11.5, semibold()), th.dim.gamma_multiply(0.8));
    }

    // Day grid: 6 weeks starting on the Sunday before the 1st.
    let first = weekday(year, month, 1) as i32;
    let dim_now = days_in_month(year, month) as i32;
    let (py, pm) = if month == 1 { (year - 1, 12) } else { (year, month - 1) };
    let dim_prev = days_in_month(py, pm) as i32;
    let this_month = !away;
    let rows_top = grid_top + 24.0;
    for cell in 0..42 {
        let day = cell - first + 1;
        let (label, offset) = if day < 1 {
            (dim_prev + day, -1)
        } else if day > dim_now {
            (day - dim_now, 1)
        } else {
            (day, 0)
        };
        let col = (cell % 7) as f32;
        let row = (cell / 7) as f32;
        let c = pos2(left + (col + 0.5) * CELL, rows_top + (row + 0.5) * CELL + shift);
        let r = Rect::from_center_size(c, vec2(CELL, CELL));
        let resp = ui.interact(r, Id::new(("cal-day", cell)), Sense::click());
        let is_today = offset == 0 && this_month && label == now.day as i32;
        let h = ctx.animate_bool_with_time(resp.id, resp.hovered(), 0.1);
        if is_today {
            let grow = if resp.is_pointer_button_down_on() { 0.92 } else { 1.0 + 0.04 * h };
            p.circle_filled(c, 16.0 * grow, accent.gamma_multiply(fade));
        } else if h > 0.0 {
            p.circle_filled(c, 16.0, th.hover.gamma_multiply(h * fade));
        }
        let color = if is_today {
            Color32::WHITE
        } else if offset == 0 {
            th.text
        } else {
            th.dim.gamma_multiply(0.45)
        };
        let font = if is_today { FontId::new(13.5, semibold()) } else { FontId::proportional(13.5) };
        p.text(c, Align2::CENTER_CENTER, label.to_string(), font, color.gamma_multiply(fade));
        if resp.clicked() && offset != 0 {
            act.nav = offset; // clicking a neighbouring month's day goes there
        }
    }

    // Scroll anywhere over the panel to flip months.
    if st >= 1.0 && ui.rect_contains_pointer(full) {
        let dy = ui.input(|i| i.raw_scroll_delta.y);
        if dy.abs() > 1.0 {
            act.nav = if dy > 0.0 { -1 } else { 1 };
        }
    }

    // Footer: hand off to the Windows notification center.
    let sep_y = full.bottom() - 58.0;
    p.line_segment([pos2(left, sep_y), pos2(right, sep_y)], Stroke::new(1.0, th.divider));
    let fr = Rect::from_min_max(pos2(left - 6.0, sep_y + 8.0), pos2(right + 6.0, full.bottom() - 10.0));
    let resp = ui.interact(fr, Id::new("cal-notif"), Sense::click());
    let h = ctx.animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    if h > 0.0 {
        p.rect_filled(fr, CornerRadius::same(8), th.hover.gamma_multiply(h));
    }
    glyph(&p, pos2(fr.left() + 20.0, fr.center().y), '\u{EA8F}', 14.0, th.text);
    p.text(pos2(fr.left() + 40.0, fr.center().y), Align2::LEFT_CENTER, "Notifications", FontId::proportional(13.5), th.text);
    glyph(&p, pos2(fr.right() - 16.0 + 2.0 * h, fr.center().y), '\u{E76C}', 10.0, th.dim);
    act.notifications = resp.clicked();
    act
}

// ---------------------------------------------------------------- painting helpers

fn light() -> FontFamily {
    FontFamily::Name("light".into())
}

fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

fn divider(p: &Painter, x: f32, dock: &Rect, th: &Theme) {
    p.line_segment([pos2(x, dock.top() + 14.0), pos2(x, dock.bottom() - 14.0)], Stroke::new(1.0, th.divider));
}

fn hover_fx(ctx: &egui::Context, p: &Painter, resp: &Response, r: Rect, th: &Theme) -> f32 {
    let t = ctx.animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    if t > 0.0 {
        p.rect_filled(r.shrink(1.0), CornerRadius::same(6), th.hover.gamma_multiply(t));
    }
    t
}

fn glyph(p: &Painter, c: Pos2, ch: char, size: f32, color: Color32) {
    p.text(c, Align2::CENTER_CENTER, ch, FontId::new(size, FontFamily::Name("icons".into())), color);
}

/// Four rounded tiles that fan out a little on hover.
fn draw_launcher_glyph(p: &Painter, c: Pos2, accent: Color32, t: f32) {
    let s = 6.5;
    let gap = 1.5 + 1.0 * t;
    let light = accent.lerp_to_gamma(Color32::WHITE, 0.45);
    let tiles = [
        (-1.0, -1.0, light),
        (1.0, -1.0, accent),
        (-1.0, 1.0, accent),
        (1.0, 1.0, accent.lerp_to_gamma(Color32::BLACK, 0.25)),
    ];
    for (dx, dy, col) in tiles {
        let center = c + vec2(dx * (s / 2.0 + gap / 2.0), dy * (s / 2.0 + gap / 2.0));
        p.rect_filled(Rect::from_center_size(center, vec2(s, s)), CornerRadius::same(2), col);
    }
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let dir = std::path::Path::new(r"C:\Windows\Fonts");
    let mut load = |name: &str, files: &[&str]| -> bool {
        for f in files {
            if let Ok(bytes) = std::fs::read(dir.join(f)) {
                fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
                return true;
            }
        }
        false
    };
    let has_ui = load("ui", &["segoeui.ttf"]);
    let has_sb = load("ui-sb", &["seguisb.ttf", "segoeuib.ttf"]);
    let has_light = load("ui-light", &["segoeuil.ttf", "segoeuisl.ttf"]);
    let has_icons = load("icons", &["SegoeIcons.ttf", "segmdl2.ttf"]);

    let mut prop = fonts.families[&FontFamily::Proportional].clone();
    if has_ui {
        prop.insert(0, "ui".into());
    }
    fonts.families.insert(FontFamily::Proportional, prop.clone());
    let mut sb = prop.clone();
    if has_sb {
        sb.insert(0, "ui-sb".into());
    }
    fonts.families.insert(semibold(), sb);
    let mut lt = prop.clone();
    if has_light {
        lt.insert(0, "ui-light".into());
    }
    fonts.families.insert(light(), lt);
    let mut icons = prop;
    if has_icons {
        icons.insert(0, "icons".into());
    }
    fonts.families.insert(FontFamily::Name("icons".into()), icons);
    ctx.set_fonts(fonts);
}
