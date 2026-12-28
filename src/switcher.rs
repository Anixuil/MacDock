//! macOS-style app switcher on Alt+Tab (like Cmd+Tab): one big icon per running app in a dark frosted panel
//! centred on the screen, the selected app named under its icon. Hold Alt and press Tab / Shift+Tab or the
//! arrow keys to move, release Alt to switch; Esc cancels, Q quits the selected app, H minimizes it; the mouse
//! selects on hover and switches on click. A quick Alt+Tab tap switches to the previous app without ever
//! showing the panel.
//!
//! Alt+` (the key under Esc) brings the next window of the app in front to the front, as Cmd+` does on a Mac; Alt+Shift+`
//! goes back. The app's windows are the ones the switcher groups under one icon.
//!
//! Runs on its own thread, and the low-level keyboard hook (WH_KEYBOARD_LL) on another one that does nothing
//! else, since it must answer within Windows' timeout. The hook only swallows keys and posts messages; the
//! window's thread does the work.
//! A short tap avoids preparing the panel. While Alt stays down, one worker captures and blurs the
//! backdrop and another loads names and icons. The panel thread never waits for either. A display
//! pacer merges redraws without merging input, including when Reduce motion disables transitions.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use tiny_skia::{Color, FillRule, Paint, Pixmap, PixmapMut, PixmapPaint, Transform};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config;
use crate::frame_stats;
use crate::gfx::{self, Font, Surface};
use crate::shell::{self, AppWindow, Shell};

mod frames;
mod glass;
use glass::GlassJob;

// DIPs
const ICON: f32 = 82.0;
const CELL_PAD: f32 = 12.0; // selection square around the icon
const PAD: f32 = 16.0; // panel edge to the first cell
const NAME_H: f32 = 30.0; // row under the cells for the selected app's name
const RADIUS: f32 = 26.0;
const MARGIN: f32 = 40.0; // shadow room around the panel
const SHOW_DELAY_MS: u32 = 90; // a quicker Alt+Tab tap switches without flashing the panel
const FADE_MS: f32 = 110.0; // the panel fades in
const SLIDE_MS: f32 = 105.0; // the selection glides to the next app
const PREPARE_MS: u32 = 32; // omit screenshots and icon jobs for the shortest taps
const REPEAT_SLIDE_MS: f32 = 46.0;
const ICON_CACHE: usize = 48; // icons kept, apps no longer running included, before the cache is trimmed

const TIMER_SHOW: usize = 1;
const TIMER_POLL: usize = 2; // Alt released but its key-up missed (hook timed out, secure desktop): commit anyway
const TIMER_PREPARE: usize = 3;

// WM_TIMER can still be queued after KillTimer. Keep it tied to the round that armed it.
fn timer_id(session: usize, kind: usize) -> usize {
    (session << 2) | kind
}

const WM_SW_TAB: u32 = WM_APP + 1; // wparam: low bit = backwards, upper bits = optional press timestamp
const WM_SW_MOVE: u32 = WM_APP + 2; // wparam 0 = left, 1 = right
const WM_SW_COMMIT: u32 = WM_APP + 3;
const WM_SW_CANCEL: u32 = WM_APP + 4;
const WM_SW_QUIT: u32 = WM_APP + 5;
const WM_SW_HIDE: u32 = WM_APP + 6;
const WM_SW_ICON: u32 = WM_APP + 7; // icons came back from the loader thread
const WM_SW_FRAME: u32 = WM_APP + 8; // the display took a frame: draw the next one
const WM_SW_CYCLE: u32 = WM_APP + 9; // Alt+`: wparam 1 = backwards
const WM_SW_GLASS: u32 = WM_APP + 10;

static HWND_SW: AtomicIsize = AtomicIsize::new(0);
// Each accepted Tab gets a distinct odd ticket. The UI can finish only the
// ticket it actually processed, even when the next key is still being posted.
struct Tabs {
    ticket: AtomicUsize,
    session: AtomicUsize,
    abandoned: AtomicUsize,
    owned: AtomicBool,
}

impl Tabs {
    const fn new() -> Self {
        Self {
            ticket: AtomicUsize::new(0), session: AtomicUsize::new(0),
            abandoned: AtomicUsize::new(0), owned: AtomicBool::new(false),
        }
    }

    fn press(&self) -> usize {
        self.owned.store(true, Ordering::Relaxed);
        let previous = self.ticket.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
            |n| Some(n.wrapping_add(2) | 1)).unwrap();
        let next = previous.wrapping_add(2) | 1;
        if previous & 1 == 0 {
            self.session.store(next, Ordering::Release);
        }
        next
    }

    fn release(&self) -> bool {
        self.owned.swap(false, Ordering::Relaxed)
    }

    fn finish(&self, ticket: usize) {
        let _ = self.ticket.compare_exchange(ticket, ticket & !1, Ordering::Relaxed, Ordering::Relaxed);
    }

    fn active(&self) -> bool {
        self.ticket.load(Ordering::Relaxed) & 1 != 0
    }

    fn current_session(&self, session: usize) -> bool {
        self.active() && self.session.load(Ordering::Acquire) == session
    }

    fn abandon(&self) {
        self.abandoned.store(self.session.load(Ordering::Acquire), Ordering::Release);
    }

    /// 定时器只补救确实遗失的松键，不能越过已排队的 Tab、Esc 或正常提交。
    fn can_poll(&self, ticket: usize) -> bool {
        ticket & 1 != 0 && self.ticket.load(Ordering::Relaxed) == ticket
    }

    fn deactivate(&self) -> usize {
        self.ticket.fetch_and(!1, Ordering::AcqRel)
    }
}
static TABS: Tabs = Tabs::new();
static BACKTICK: AtomicBool = AtomicBool::new(true); // Alt+` cycles the app's windows (the AltBacktick setting)
static LOADED: Mutex<Vec<LoadedIcon>> = Mutex::new(Vec::new());

struct App {
    key: String,
    name: String,
    wins: Vec<(HWND, u32)>, // front first, with PID to detect a recycled window handle
    icon: String, // the Icon drawn: the app's, shared by all its windows when listed per window
}

impl App {
    fn live_windows(&self) -> Vec<HWND> {
        self.wins.iter().filter_map(|&(h, pid)| (pid != 0 && shell::window_pid(h) == pid).then_some(h)).collect()
    }
}

struct LoadedIcon {
    key: String,
    px: u32,
    pixels: Option<Pixmap>,
    resting: Option<RestingIcon>,
    name: String,
}

/// An app's name and icon, kept across Alt+Tabs.
struct Icon {
    name: String,
    src: String,         // what the icon is loaded from: shell:AppsFolder\aumid or the exe
    exe: Option<String>, // tried when `src` gives nothing
    pm: Option<Pixmap>,
    resting: Option<RestingIcon>,
    px: u32,    // the size `pm` was made at, 0 before the first load came back
    asked: u32, // desired size, even when we return to an already cached size
}

struct IconJob {
    key: String,
    src: String,
    exe: Option<String>,
    px: u32,
    centre: (f32, f32),
    resting_side: f32,
}

/// 只缓存远离选框、大小不变的图标。缩放和亚像素偏移必须精确匹配。
struct RestingIcon {
    scale: f32,
    offset: (f32, f32),
    pixels: Pixmap,
}

fn icon_transform(source: &Pixmap, centre: (f32, f32), side: f32) -> (f32, f32, f32) {
    let scale = side / source.width().max(source.height()) as f32;
    (scale, centre.0 - source.width() as f32 * scale * 0.5, centre.1 - source.height() as f32 * scale * 0.5)
}

fn icon_side(cell: f32, proximity: f32) -> f32 {
    let inset = cell * CELL_PAD / (ICON + 2.0 * CELL_PAD);
    (cell - 2.0 * inset) * (0.94 + 0.12 * proximity)
}

impl RestingIcon {
    /// 加载线程按实际布局预先缩放，首帧可直接合成，位置变化时再校验采样偏移。
    fn prepare(source: &Pixmap, centre: (f32, f32), side: f32) -> Option<Self> {
        let (scale, x, y) = icon_transform(source, centre, side);
        if scale == 1. && x.fract() == 0. && y.fract() == 0. { return None; }
        let offset = (x - x.floor(), y - y.floor());
        let width = (source.width() as f32 * scale + offset.0).ceil() as u32;
        let height = (source.height() as f32 * scale + offset.1).ceil() as u32;
        let mut pixels = Pixmap::new(width, height)?;
        let transform = Transform::from_row(scale, 0., 0., scale, offset.0, offset.1);
        let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
        pixels.draw_pixmap(0, 0, source.as_ref(), &paint, transform, None);
        Some(Self { scale, offset, pixels })
    }
}

#[derive(Clone, Copy)]
struct Slide {
    from: f32,
    started: Instant,
    duration_ms: f32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Highlight {
    x: f32,
}

/// 上次提交的前景几何。切换目标时仅需擦除旧标题和选框，滚动整排或更换底图时须全画。
#[derive(Clone, Copy, PartialEq, Debug)]
struct Painted {
    highlight: Highlight,
    selection: usize,
    first: usize,
    label_width: u32,
    background: usize,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Sampling {
    Resting,
    Normal,
}

impl Highlight {
    /// 连按只缩短滑动时间。选框经过的图标始终按实际位置和大小采样。
    fn icon(self, cell_x: f32, cell: f32) -> (f32, Sampling) {
        let proximity = (1. - ((cell_x - self.x) / cell).abs()).max(0.);
        let sampling = if proximity == 0. { Sampling::Resting } else { Sampling::Normal };
        (icon_side(cell, proximity), sampling)
    }
}

// Keep the application label stable before and after the background Shell query.
fn display_label(name: &str) -> String {
    if name.eq_ignore_ascii_case("explorer") {
        return crate::i18n::t("File Explorer").into();
    }
    let mut chars = name.chars();
    if let Some(first) = chars.next().filter(|c| c.is_lowercase()) {
        return first.to_uppercase().chain(chars).collect();
    }
    name.to_owned()
}

impl Icon {
    fn for_window(window: &AppWindow) -> Self {
        let fallback = window.exe.as_deref().and_then(|exe| std::path::Path::new(exe).file_stem())
            .and_then(|s| s.to_str()).unwrap_or(&window.title);
        let src = match (&window.aumid, &window.exe) {
            (Some(id), _) => format!(r"shell:AppsFolder\{id}"),
            (None, Some(exe)) => exe.clone(),
            _ => String::new(),
        };
        Self { name: display_label(fallback), src, exe: window.exe.clone(), pm: None, resting: None, px: 0, asked: 0 }
    }

    /// 选框相邻的图标逐帧缩放，其余图标复用相同采样位置的结果。
    fn draw(&mut self, dest: &mut PixmapMut, centre: (f32, f32), side: f32, sampling: Sampling) {
        let Some(source) = &self.pm else { return };
        let (scale, x, y) = icon_transform(source, centre, side);
        if scale == 1. && x.fract() == 0. && y.fract() == 0. {
            gfx::blit_over(dest, source, x as i32, y as i32);
            return;
        }
        if sampling == Sampling::Resting {
            let (left, top) = (x.floor(), y.floor());
            let offset = (x - left, y - top);
            if self.resting.as_ref().is_none_or(|c| c.scale != scale || c.offset != offset) {
                self.resting = RestingIcon::prepare(source, centre, side);
            }
            if let Some(cached) = &self.resting {
                gfx::blit_over(dest, &cached.pixels, left as i32, top as i32);
                return;
            }
        }
        let transform = Transform::from_row(scale, 0., 0., scale, x, y);
        let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
        dest.draw_pixmap(0, 0, source.as_ref(), &paint, transform, None);
    }
}

/// 同组有普通窗口时保留单独最小化的窗口。整组收起或被隐藏时，先排定后方窗口再激活目标。
fn activation_order<'a>(windows: &'a [HWND], hidden: &'a [HWND], iconic: impl Fn(HWND) -> bool) -> Option<(HWND, &'a [HWND])> {
    if let Some((&front, others)) = hidden.split_first() {
        return Some((front, others));
    }
    if let Some(&visible) = windows.iter().find(|&&h| !iconic(h)) {
        return Some((visible, &[]));
    }
    windows.split_first().map(|(&front, others)| (front, others))
}

#[derive(Default)]
struct SwitchTimings {
    first_press: usize,
    pending_selection: usize,
    frames: frame_stats::FrameClock,
}

struct Switcher {
    ticket: usize,
    session: usize, // first Tab ticket, stable while subsequent Tab presses change ticket
    timings: SwitchTimings,
    hwnd: HWND,
    shell: Shell,
    icons: HashMap<String, Icon>,
    icon_px: u32,
    loader: Option<mpsc::Sender<IconJob>>,
    apps: Vec<App>,
    sel: usize,
    shown: bool,
    painted: Option<Painted>,
    submitted_alpha: u8,
    s: f32,
    pos: (i32, i32),
    size: (u32, u32),
    cell: f32, // device px
    fallback: Option<Pixmap>,
    glass_job: Option<std::sync::Arc<GlassJob>>,
    surface: Option<Surface>,
    label: Option<(String, u32, Option<Pixmap>)>, // the selected app's name: (app key, panel width, text)
    shown_at: Option<Instant>,                    // fading in since
    slide: Option<Slide>,
    vdm: Option<IVirtualDesktopManager>, // None if COM has no virtual desktops: every window is taken as on this one
    mon: isize, // HMONITOR the switcher opens on, picked per Alt+Tab
    this_screen: bool, // list only the windows on `mon`
    per_window: bool, // one entry per window instead of one per app
    vis: usize, // cells on the panel
    first: usize, // index of the first cell on the panel: the others scroll
}

/// Whether a window is listed: on the current virtual desktop, and on the switcher's monitor when only
/// this screen is wanted. Windows on other screens are left where they are; they are just not listed.
fn listed(on_desktop: bool, mon: impl FnOnce() -> isize, this_screen: bool, want: isize) -> bool {
    on_desktop && (!this_screen || mon() == want)
}

/// The monitor the switcher opens on: the foreground window's, else the cursor's. The desktop and the taskbars
/// count as no window: the desktop spans every screen, so it would always pick the primary one even after a
/// click on the second screen's empty desktop.
fn target_monitor() -> isize {
    unsafe {
        let fg = GetForegroundWindow();
        if !fg.0.is_null() && !is_shell(fg) {
            return MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST).0 as isize;
        }
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        MonitorFromPoint(p, MONITOR_DEFAULTTOPRIMARY).0 as isize
    }
}

fn is_shell(h: HWND) -> bool {
    let mut cls = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut cls) } as usize;
    matches!(String::from_utf16_lossy(&cls[..n]).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

fn monitor_of(h: HWND) -> isize {
    unsafe {
        if IsIconic(h).as_bool() {
            // a minimized window's own rect sits at -32000: use the place it restores to
            let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            if GetWindowPlacement(h, &mut wp).is_ok() {
                return MonitorFromRect(&wp.rcNormalPosition, MONITOR_DEFAULTTONEAREST).0 as isize;
            }
        }
        MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST).0 as isize
    }
}

fn paint(rgb: (u8, u8, u8), a: u8) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(Color::from_rgba8(rgb.2, rgb.1, rgb.0, a)); // BGRA surfaces
    p.anti_alias = true;
    p
}

/// The selected app's name for a panel this wide: at most 39 characters, then cut with an ellipsis
/// until it fits `room` px. A name wider than the panel has nowhere to go, so it is shortened instead.
pub(crate) fn fit_name(name: &str, font: Font, room: f32) -> (String, Option<Pixmap>) {
    let mut keep: Vec<char> = name.chars().take(39).collect();
    let mut text: String =
        if name.chars().count() > 39 { keep.iter().chain(Some(&'…')).collect() } else { keep.iter().collect() };
    let mut t = gfx::text_ex(&text, font, (255, 255, 255));
    while keep.len() > 1 && t.as_ref().is_some_and(|p| p.width() as f32 > room) {
        keep.pop();
        text = keep.iter().chain(Some(&'…')).collect();
        t = gfx::text_ex(&text, font, (255, 255, 255));
    }
    (text, t)
}

/// The x of the selected app's name: centred under its icon, kept `12 * s` inside the panel edges.
/// `.max(left)` on the right edge keeps a name as wide as the panel from clamping with min > max.
fn name_x(centre: f32, tw: f32, px: f32, pw: f32, s: f32) -> f32 {
    let left = px + 12.0 * s;
    (centre - tw / 2.0).clamp(left, (px + pw - 12.0 * s - tw).max(left))
}

fn app_key(w: &AppWindow) -> String {
    match (&w.aumid, &w.exe) {
        (Some(a), _) => format!("aumid:{}", a.to_lowercase()),
        (None, Some(e)) => format!("exe:{}", e.to_lowercase()),
        _ => format!("hwnd:{}", w.hwnd.0 as isize),
    }
}

fn ease_out(t: f32) -> f32 {
    gfx::reveal(t)
}

fn next_index(current: usize, count: usize, backwards: bool) -> usize {
    if count <= 1 { return 0; }
    if backwards { (current + count - 1) % count } else { (current + 1) % count }
}

/// 先画同色底板，不在面板线程执行截图、模糊或阴影计算。
fn plain_glass(size: (u32, u32), s: f32, (x, y, w, h): (f32, f32, f32, f32)) -> Option<Pixmap> {
    let mut pm = Pixmap::new(size.0, size.1)?;
    let path = gfx::rrect(x, y, w, h, RADIUS * s)?;
    pm.fill_path(&path, &paint((48, 48, 50), 248), FillRule::Winding, Transform::identity(), None);
    gfx::dock_edge(&mut pm.as_mut(), Transform::identity(), (x, y, w, h), RADIUS * s, 1.);
    Some(pm)
}

fn finish_glass(under: &Pixmap, s: f32, panel: (f32, f32, f32, f32)) -> Option<Pixmap> {
    let (w, h) = (under.width(), under.height());
    let mut pm = Pixmap::new(w, h)?;
    let (x, y, pw, ph) = panel;
    let r = RADIUS * s;
    if let Some(path) = gfx::rrect(x, y + 6.0 * s, pw, ph, r) {
        if let Some((sh, ox, oy)) = gfx::shadow(&path, 18.0 * s, (0, 0, 0, 0x60)) {
            pm.draw_pixmap(ox as i32, oy as i32, sh.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        }
    }
    let (g,gx,gy)=gfx::panel_glass(under,x,y,pw,ph,r,12.*s)?;
    pm.draw_pixmap(gx,gy,g.as_ref(),&PixmapPaint::default(),Transform::identity(),None);
    gfx::panel_sheen(&mut pm.as_mut(),x,y,pw,ph,r);
    gfx::dock_edge(&mut pm.as_mut(),Transform::identity(),(x,y,pw,ph),r,1.);
    Some(pm)
}

/// The thread that loads icons, so a new app (or a new icon size) never holds up Alt+Tab: a shell icon can
/// take tens of ms, and one of an exe on a drive that went away much longer. Results go to LOADED.
fn icon_loader() -> mpsc::Sender<IconJob> {
    let (tx, rx) = mpsc::channel::<IconJob>();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        while let Ok(j) = rx.recv() {
            let aumid = j.src.strip_prefix(r"shell:AppsFolder\");
            let name = shell::friendly_name(j.exe.as_deref(), aumid, "");
            let pixels = shell::icon(&j.src, j.px)
                .or_else(|| j.exe.as_deref().filter(|exe| *exe != j.src).and_then(|e| shell::icon(e, j.px)))
                .map(|p| crate::tile::native(p, j.px));
            let resting = pixels.as_ref().and_then(|pm| RestingIcon::prepare(pm, j.centre, j.resting_side));
            let notify = {
                let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
                let first = loaded.is_empty();
                loaded.push(LoadedIcon { key: j.key, px: j.px, pixels, resting, name });
                first
            };
            if notify { post(WM_SW_ICON, 0); }
        }
    });
    tx
}

impl Switcher {
    fn new(hwnd: HWND, vdm: Option<IVirtualDesktopManager>, mon: isize) -> Self {
        Self {
            ticket: 0, session: 0, timings: Default::default(), hwnd, shell: Shell::default(),
            icons: HashMap::new(), icon_px: 0, loader: None, apps: Vec::new(), sel: 0, shown: false,
            painted: None, submitted_alpha: 0,
            s: 1.0, pos: (0, 0), size: (1, 1), cell: 1.0, fallback: None, glass_job: None, surface: None,
            label: None, shown_at: None, slide: None, vdm, mon, this_screen: true, per_window: false, vis: 0, first: 0,
        }
    }

    fn hwnd() -> HWND {
        HWND(HWND_SW.load(Ordering::Relaxed) as *mut _)
    }

    /// Whether the window belongs in this switcher. A COM error keeps the window: better one extra than none.
    fn lists(&self, h: HWND) -> bool {
        let on_desktop = match &self.vdm {
            Some(v) => unsafe { v.IsWindowOnCurrentVirtualDesktop(h) }.map_or(true, |b| b.as_bool()),
            None => true,
        };
        listed(on_desktop, || monitor_of(h), self.this_screen, self.mon)
    }

    /// Running apps, most recently used first (the z-order), one entry per app. Icons are not loaded here:
    /// [`want_icons`](Self::want_icons) asks the loader thread, so a new app never holds up Alt+Tab.
    fn collect(&mut self) {
        let start = frame_stats::now_us();
        let mut windows = self.shell.switcher_windows();
        frame_stats::since("window_list", self.session, start);
        let filter_start = frame_stats::now_us();
        windows.retain(|w| self.lists(w.hwnd));
        self.group_windows(windows);
        frame_stats::since("filter_and_group", self.session, filter_start);
    }

    fn group_windows(&mut self, windows: Vec<AppWindow>) {
        let mut apps: Vec<App> = Vec::with_capacity(windows.len());
        let mut groups: HashMap<String, usize> = HashMap::new();
        for w in windows {
            let key = app_key(&w);
            if !self.per_window {
                if let Some(&idx) = groups.get(&key) {
                    apps[idx].wins.push((w.hwnd, w.pid));
                    continue;
                }
                groups.insert(key.clone(), apps.len());
            }
            // The Shell name lookup can touch slow storage. Use a local label until the loader replies.
            let icon = self.icons.entry(key.clone()).or_insert_with(|| Icon::for_window(&w));
            let (id, name) = if self.per_window {
                let title = w.title.trim();
                (format!("win:{}", w.hwnd.0 as isize), if title.is_empty() { icon.name.clone() } else { title.to_owned() })
            } else {
                (key.clone(), icon.name.clone())
            };
            apps.push(App { key: id, name, icon: key, wins: vec![(w.hwnd, w.pid)] });
        }
        if self.icons.len() > ICON_CACHE {
            self.icons.retain(|k, _| apps.iter().any(|a| &a.icon == k));
        }
        self.apps = apps;
    }

    /// Ask the loader thread for each listed app's icon not made at the current size yet. Until it comes
    /// back, an icon of another size is drawn scaled, and an app with none gets a faint tile.
    fn want_icons(&mut self) {
        let px = self.icon_px;
        if px == 0 {
            return;
        }
        let tx = self.loader.get_or_insert_with(icon_loader).clone();
        let resting_side = icon_side(self.cell, 0.);
        for (i, a) in self.apps.iter().enumerate() {
            let (x, y) = self.cell_origin(i);
            let Some(ic) = self.icons.get_mut(&a.icon) else { continue };
            if ic.asked == px { continue; }
            // 跨屏切回原尺寸时，即使直接命中缓存，也要让途中发出的其他尺寸请求失效。
            ic.asked = px;
            if ic.px == px { continue; }
            let centre = (x + self.cell * 0.5, y + self.cell * 0.5);
            let _ = tx.send(IconJob {
                key: a.icon.clone(), src: ic.src.clone(), exe: ic.exe.clone(), px, centre, resting_side,
            });
        }
    }

    /// Take the icons the loader made; redraw if one of them is on the panel.
    fn icons_in(&mut self) {
        let got = std::mem::take(&mut *LOADED.lock().unwrap_or_else(|e| e.into_inner()));
        self.apply_icons(got);
    }

    fn apply_icons(&mut self, got: Vec<LoadedIcon>) {
        let mut changed = false;
        for LoadedIcon { key, px, pixels, resting, name } in got {
            let Some(icon) = self.icons.get_mut(&key) else { continue };
            if icon.asked != px { continue; }
            if pixels.is_some() {
                icon.pm = pixels;
                icon.resting = resting;
            }
            icon.px = px;
            if !name.is_empty() {
                icon.name = display_label(&name);
            }
            for (idx, app) in self.apps.iter_mut().enumerate().filter(|(_, app)| app.icon == key) {
                if !self.per_window && app.name != icon.name {
                    app.name.clone_from(&icon.name);
                    if self.sel == idx { self.label = None; }
                }
                changed |= (self.first..self.first + self.vis).contains(&idx);
            }
        }
        if changed { self.invalidate_content(); }
    }

    /// Size and centre the panel on the switcher's monitor.
    fn place(&mut self) {
        unsafe {
            let mon = HMONITOR(self.mon as *mut _);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let s = dx as f32 / 96.0;
            let r = mi.rcMonitor;
            let (mw, mh) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
            let max_w = mw - 2.0 * (MARGIN + 40.0) * s;
            // a long list does not run off the screen: as many cells as fit are shown, the rest scroll into view
            let fit = ((max_w - 2.0 * PAD * s) / (40.0 * s)).floor().max(1.0);
            let n = (self.apps.len().max(1) as f32).min(fit);
            self.vis = n as usize;
            let mut cell = (ICON + 2.0 * CELL_PAD) * s;
            if 2.0 * PAD * s + n * cell > max_w {
                cell = ((max_w - 2.0 * PAD * s) / n).max(40.0 * s); // many apps: smaller icons, like macOS
            }
            let icon_px = (cell - 2.0 * CELL_PAD * s * (cell / ((ICON + 2.0 * CELL_PAD) * s))).round().max(24.0) as u32;
            self.icon_px = icon_px; // icons of the old size are drawn scaled until the new ones come
            self.s = s;
            self.cell = cell;
            let pw = 2.0 * PAD * s + n * cell;
            let ph = PAD * s + cell + NAME_H * s + PAD * s * 0.5;
            self.size = ((pw + 2.0 * MARGIN * s).ceil() as u32, (ph + 2.0 * MARGIN * s).ceil() as u32);
            self.pos = (
                r.left + ((mw - self.size.0 as f32) / 2.0).round() as i32,
                r.top + ((mh - self.size.1 as f32) / 2.0).round() as i32,
            );
        }
    }

    fn panel(&self) -> (f32, f32, f32, f32) {
        let m = MARGIN * self.s;
        (m, m, self.size.0 as f32 - 2.0 * m, self.size.1 as f32 - 2.0 * m)
    }

    fn cell_origin(&self, i: usize) -> (f32, f32) {
        let (px, py, _, _) = self.panel();
        (px + PAD * self.s + (i as f32 - self.first as f32) * self.cell, py + PAD * self.s)
    }

    fn cell_at(&self, x: f32, y: f32) -> Option<usize> {
        (self.first..(self.first + self.vis).min(self.apps.len())).find(|&i| {
            let (cx, cy) = self.cell_origin(i);
            x >= cx && x < cx + self.cell && y >= cy && y < cy + self.cell
        })
    }

    fn highlight(&self, now: Instant) -> Highlight {
        let to = self.cell_origin(self.sel).0;
        if let Some(slide) = self.slide {
            let t = now.saturating_duration_since(slide.started).as_secs_f32() * 1000. / slide.duration_ms;
            if t < 1. {
                return Highlight { x: slide.from + (to - slide.from) * ease_out(t) };
            }
        }
        Highlight { x: to }
    }

    fn alpha(&self, now: Instant) -> u8 {
        match self.shown_at {
            Some(at) => {
                let t = (now - at).as_secs_f32() * 1000.0 / FADE_MS;
                if t >= 1.0 { 255 } else { (255.0 * (0.25 + 0.75 * ease_out(t))).round() as u8 }
            }
            None => 255,
        }
    }

    /// 淡入和滑动可同时进行。先画最近的结束帧，再按仍在运行的动画决定是否继续。
    fn next_endpoint(&self, now: Instant) -> Option<Instant> {
        let fade = self.shown_at.map(|at| at + Duration::from_millis(FADE_MS as u64));
        let slide = self.slide.map(|s| s.started + Duration::from_millis(s.duration_ms as u64));
        [fade, slide].into_iter().flatten().filter(|&end| end > now).min()
    }

    /// The selected app's name, made once per selection (and panel width) rather than every frame. With one
    /// app the panel is barely wider than its icon, so a long name is cut to fit first: the room to place it
    /// in must come out positive, and one that is not is a panic (`min > max`, 25 Nov 2026).
    fn ensure_label(&mut self) {
        let Some(a) = self.apps.get(self.sel) else {
            self.label = None;
            return;
        };
        if self.label.as_ref().is_some_and(|(k, w, _)| *k == a.key && *w == self.size.0) {
            return;
        }
        let (_, _, pw, _) = self.panel();
        let font = Font { face: gfx::ui_face(), px: (14.0 * self.s).round() as i32, weight: 600 };
        let (_, t) = fit_name(&a.name, font, (pw - 24.0 * self.s).max(1.0));
        self.label = Some((a.key.clone(), self.size.0, t));
    }

    fn composition(&self, highlight: Highlight, background: &Pixmap) -> Painted {
        Painted {
            highlight,
            selection: self.sel,
            first: self.first,
            label_width: self.label.as_ref().and_then(|l| l.2.as_ref()).map_or(0, Pixmap::width),
            background: background.data().as_ptr() as usize,
        }
    }

    /// 只恢复旧、新选框与标题覆盖的完整图标格。图标或背景失效时仍完整重绘。
    /// 按格向外取整可防止半透明边缘重复叠加，额外一像素容纳分数 DPI 的取整误差。
    fn restore_cells(&self, frame: &mut PixmapMut, background: &Pixmap,
                     previous: Option<Painted>, next: Painted) -> (Range<usize>, Option<RECT>) {
        let Some(old) = previous.filter(|p| p.first == next.first && p.background == next.background) else {
            frame.data_mut().copy_from_slice(background.data());
            return (self.first..self.first + self.vis, None);
        };
        let mut left = old.highlight.x.min(next.highlight.x);
        let mut right = old.highlight.x.max(next.highlight.x) + self.cell;
        let (px, _, pw, _) = self.panel();
        for state in [old, next] {
            if state.label_width == 0 { continue; }
            let width = state.label_width as f32;
            let x = name_x(state.highlight.x + self.cell / 2., width, px, pw, self.s);
            left = left.min(x);
            right = right.max(x + width);
        }
        let start = self.cell_origin(self.first).0;
        let first = ((left - 1. - start) / self.cell).floor().max(0.) as usize;
        let last = ((right + 1. - start) / self.cell).ceil().min(self.vis as f32) as usize;
        let first = self.first + first.min(self.vis);
        let last = self.first + last;
        let x0 = left.min(self.cell_origin(first).0).floor().max(0.) as usize;
        let x1 = right.max(self.cell_origin(last).0).ceil().min(frame.width() as f32) as usize;
        let stride = frame.width() as usize * 4;
        for (dest, src) in frame.data_mut().chunks_exact_mut(stride).zip(background.data().chunks_exact(stride)) {
            dest[x0 * 4..x1 * 4].copy_from_slice(&src[x0 * 4..x1 * 4]);
        }
        let dirty = RECT { left: x0 as i32, top: 0, right: x1 as i32, bottom: frame.height() as i32 };
        (first..last, Some(dirty))
    }

    #[cfg(test)]
    fn draw(&mut self, pm: &mut PixmapMut, highlight: Highlight, cache_static_icons: bool) {
        self.draw_cells(pm, highlight, self.first..self.first + self.vis, cache_static_icons);
    }

    /// 选框和标题始终按当前插值位置绘制，未被擦除的图标保持原像素。
    fn draw_cells(&mut self, pm: &mut PixmapMut, highlight: Highlight, cells: Range<usize>, cache_static_icons: bool) {
        let s = self.s;
        let cell = self.cell;
        let inset = cell * CELL_PAD / (ICON + 2.0 * CELL_PAD);
        let target = cell - 2.0 * inset;
        let sx = highlight.x;
        let sy = self.cell_origin(self.sel).1;
        if let Some(p) = gfx::rrect(sx + 2.0 * s, sy + 2.0 * s, cell - 4.0 * s, cell - 4.0 * s, 20.0 * s * cell / ((ICON + 2.0 * CELL_PAD) * s)) {
            pm.fill_path(&p, &paint((222,238,255), 0x45), FillRule::Winding, Transform::identity(), None);
            pm.stroke_path(&p,&paint((255,255,255),105),&tiny_skia::Stroke{width:s,..Default::default()},Transform::identity(),None);
        }
        for (i, a) in self.apps.iter().enumerate().skip(cells.start).take(cells.len()) {
            let (cx, cy) = self.cell_origin(i);
            match self.icons.get_mut(&a.icon).filter(|icon| icon.pm.is_some()) {
                Some(icon) => {
                    let (side, sampling) = highlight.icon(cx, cell);
                    let sampling = if cache_static_icons { sampling } else { Sampling::Normal };
                    icon.draw(pm, (cx + cell * 0.5, cy + cell * 0.5), side, sampling);
                }
                None => {
                    // still loading, or the app has no icon: a faint tile keeps its place
                    if let Some(p) = gfx::rrect(cx + inset, cy + inset, target, target, target * 0.225) {
                        pm.fill_path(&p, &paint((255, 255, 255), 0x18), FillRule::Winding, Transform::identity(), None);
                    }
                }
            }
        }
        if let Some((_, _, Some(t))) = &self.label {
            let (px, _, pw, _) = self.panel();
            let x = name_x(sx + cell / 2.0, t.width() as f32, px, pw, s);
            let y = sy + cell + (NAME_H * s - t.height() as f32) / 2.0;
            pm.draw_pixmap(x.round() as i32, y.round() as i32, t.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        }
    }

    /// 一次刷新内只请求一次绘制。即使关闭动画，选中项和异步资源也需要提交最后一帧。
    fn request_frame(&self) {
        if !self.shown { return; }
        let now = Instant::now();
        frames::request(self.session, now, self.next_endpoint(now).unwrap_or(now));
    }

    fn invalidate_content(&mut self) {
        self.painted = None;
        self.request_frame();
    }

    fn background(&self) -> Option<&Pixmap> {
        self.glass_job.as_ref().and_then(|job| job.image(self.session, self.size)).or(self.fallback.as_ref())
    }

    fn render(&mut self) {
        if !self.shown { return; }
        let render_start = frame_stats::now_us();
        if self.surface.as_ref().is_none_or(|sf| (sf.w, sf.h) != self.size) {
            self.surface = Surface::new(self.size.0, self.size.1);
            self.painted = None;
        }
        let Some(mut sf) = self.surface.take() else {
            return;
        };
        let now = Instant::now();
        let highlight = self.highlight(now);
        let alpha = self.alpha(now);
        let mut submitted = false;
        // 只有透明度变化时复用整面。连按可能改变标题，即使选框尚未移动也要更新。
        if self.painted.is_none_or(|p| p.highlight != highlight || p.selection != self.sel || p.first != self.first) {
            self.ensure_label();
            let Some(background) = self.background() else {
                return;
            };
            // 玻璃工作线程可能先发布像素再送达通知，不能把新旧底图拼在同一帧。
            let next = self.composition(highlight, background);
            let (cells, dirty) = self.restore_cells(&mut sf.pixmap(), background, self.painted, next);
            self.draw_cells(&mut sf.pixmap(), highlight, cells, true);
            // 局部提交固定使用 255。淡入中、首帧、底图更新和局部提交失败都要提交整面。
            submitted = alpha == 255 && self.submitted_alpha == 255
                && dirty.is_some_and(|rect| sf.present_dirty(self.hwnd, rect));
            if !submitted {
                submitted = sf.try_present_alpha(self.hwnd, self.pos.0, self.pos.1, alpha);
            }
            self.painted = submitted.then_some(next);
        } else if alpha != self.submitted_alpha {
            gfx::set_alpha(self.hwnd, alpha);
            submitted = true;
        }
        self.surface = Some(sf);
        frame_stats::since("switcher_draw", self.session, render_start);
        if submitted {
            self.submitted_alpha = alpha;
            frame_stats::since("first_tab_to_submit", self.session, std::mem::take(&mut self.timings.first_press));
            frame_stats::since("selection_to_submit", self.session, std::mem::take(&mut self.timings.pending_selection));
            self.timings.frames.tick("switcher_submit_gap", self.session);
        }
        if let Some(end) = self.next_endpoint(now) {
            frames::request(self.session, now, end);
        } else {
            self.timings.frames.idle();
        }
    }

    /// 短按只需要窗口列表。稍后仍按住 Alt 时才测量面板、加载图标和抓取背景。
    fn prepare(&mut self, capture: bool) {
        if self.vis != 0 || self.apps.is_empty() { return; }
        self.place();
        self.reveal();
        // 先确定本轮尺寸，再处理上次尚未送达的图标。
        self.want_icons();
        self.icons_in();
        if capture {
            self.glass_job = GlassJob::start(self.session, self.pos, self.size, self.s, self.panel());
        }
    }

    fn show(&mut self) {
        if self.shown || self.apps.is_empty() { return; }
        self.prepare(false);
        if let Some(job) = &self.glass_job {
            job.showing();
        }
        if self.background().is_none() {
            self.fallback = plain_glass(self.size, self.s, self.panel());
        }
        self.shown = true;
        self.shown_at = crate::flyout::motion().then(Instant::now);
        self.slide = None;
        self.render();
        if self.surface.is_some() {
            unsafe {
                let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            }
        }
    }

    fn end(&mut self) {
        TABS.finish(self.ticket);
        frames::cancel(self.session);
        if let Some(job) = self.glass_job.take() {
            job.cancel();
        }
        unsafe {
            for kind in [TIMER_PREPARE, TIMER_SHOW, TIMER_POLL] {
                let _ = KillTimer(self.hwnd, timer_id(self.session, kind));
            }
            if self.shown {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        self.shown = false;
        self.session = 0;
        self.timings = SwitchTimings::default();
        self.fallback = None;
        self.surface = None;
        self.label = None;
        self.shown_at = None;
        self.slide = None;
        self.painted = None;
        self.submitted_alpha = 0;
        self.apps.clear();
    }
    /// 消息队列已满时，失败的结束消息也不能让旧面板永久停留。
    fn discard_abandoned(&mut self) {
        if self.session != 0 && TABS.abandoned.load(Ordering::Acquire) == self.session {
            self.end();
        }
    }


    fn start(&mut self, back: bool, pressed: usize) {
        let started = Instant::now();
        self.session = self.ticket;
        self.timings.first_press = pressed;
        frame_stats::expect_foreground(0, 0, 0);
        let start = frame_stats::now_us();
        (self.this_screen, self.per_window) = config::switcher_options();
        frame_stats::since("switcher_config", self.session, start);
        self.first = 0;
        self.vis = 0;
        self.mon = target_monitor();
        self.collect();
        frame_stats::since("first_tab_to_list", self.session, pressed);
        let n = self.apps.len();
        if n == 0 {
            self.end();
            return;
        }
        self.sel = next_index(0, n, back);
        // Suppress activation of the foreground app's menu bar on Alt-up.
        dummy_key();
        let elapsed = started.elapsed().as_millis().min(SHOW_DELAY_MS as u128) as u32;
        unsafe {
            for (kind, delay) in [(TIMER_PREPARE, PREPARE_MS), (TIMER_SHOW, SHOW_DELAY_MS)] {
                SetTimer(self.hwnd, timer_id(self.session, kind), delay.saturating_sub(elapsed).max(1), None);
            }
            SetTimer(self.hwnd, timer_id(self.session, TIMER_POLL), 50, None);
        }
    }

    /// Scroll the panel so the selected cell is on it: the first cell moves only as far as it has to.
    fn reveal(&mut self) {
        let n = self.apps.len();
        let vis = self.vis.min(n);
        if vis == 0 {
            self.first = 0;
            return;
        }
        self.first = self.first.min(n - vis);
        if self.sel < self.first {
            self.first = self.sel;
        } else if self.sel >= self.first + vis {
            self.first = self.sel + 1 - vis;
        }
    }

    /// Select app `i`, the square gliding over from where it is now.
    fn select(&mut self, i: usize) {
        if i == self.sel || i >= self.apps.len() {
            return;
        }
        let now = Instant::now();
        self.slide = (self.shown && crate::flyout::motion()).then(|| {
            let repeated = self.slide.is_some_and(|slide| now.duration_since(slide.started).as_millis() < SLIDE_MS as u128);
            Slide {
                from: self.highlight(now).x,
                started: now,
                duration_ms: if repeated { REPEAT_SLIDE_MS } else { SLIDE_MS },
            }
        });
        self.sel = i;
        self.reveal();
        self.request_frame();
    }

    fn step(&mut self, back: bool) {
        let n = self.apps.len();
        if n == 0 {
            return;
        }
        self.select(next_index(self.sel, n, back));
    }

    fn commit(&mut self, released: usize) {
        let session = self.session;
        frame_stats::since("release_queue", session, released);
        let wins = self.apps.get(self.sel).map(App::live_windows).unwrap_or_default();
        self.end();
        if wins.is_empty() { return; }
        let hidden = crate::genie::take_hidden(&wins);
        let Some((front, others)) = activation_order(&wins, &hidden, |h| unsafe { IsIconic(h).as_bool() }) else { return };

        // restore 和 raise 对其他进程异步投递。按从后到前的顺序发出请求，
        // 不在切换线程等待 SetWindowPos，也不让后台恢复线程晚到后重新抢焦点。
        frame_stats::since("release_to_request", session, released);
        frame_stats::expect_foreground(front.0 as isize, session, released);
        let start = frame_stats::now_us();
        for &other in others.iter().rev() {
            shell::restore(other);
            shell::raise(other);
        }
        shell::activate(front);
        frame_stats::since("activate_calls", session, start);
    }

    /// Alt+`: the next window of the app in front comes to the front, in Z-order (the previous one with Shift). The
    /// windows are grouped as the switcher groups them; minimized ones are skipped unless all of them are minimized.
    /// Done here on the switcher thread, since the hook has to answer the key quickly.
    fn cycle_app_windows(&mut self, back: bool) {
        let fg = unsafe { GetForegroundWindow() };
        let wins: Vec<AppWindow> = self.shell.switcher_windows().into_iter().filter(|w| self.lists(w.hwnd)).collect();
        let Some(cur) = wins.iter().find(|w| w.hwnd == fg) else { return };
        let key = app_key(cur);
        let group: Vec<HWND> = wins.iter().filter(|w| app_key(w) == key).map(|w| w.hwnd).collect();
        let live: Vec<HWND> = group.iter().copied().filter(|&h| !unsafe { IsIconic(h).as_bool() }).collect();
        let cycle = if live.is_empty() { group } else { live };
        let n = cycle.len();
        if n < 2 {
            return;
        }
        // `cycle` is in Z-order with the window in front first. Forward brings up the one at the back of the app's
        // windows (A B C -> C A B -> B C A), so each press reaches a window not seen yet; picking the second one
        // would only swap the top two. Backwards brings up the second one and sends the front one behind the
        // others, which undoes a forward step.
        let next = if back { cycle[1] } else { cycle[n - 1] };
        // Alt is still down: the dummy key says it was used for a shortcut, so the app's menu bar stays shut on release
        dummy_key();
        shell::activate(next);
        if back {
            unsafe {
                let _ = SetWindowPos(fg, cycle[n - 1], 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    fn take_for_quit(&mut self) -> Option<App> {
        if self.sel >= self.apps.len() { return None; }
        let app = self.apps.remove(self.sel);
        self.end();
        Some(app)
    }

    fn hide_selected(&mut self) {
        if let Some(a) = self.apps.get(self.sel) {
            let windows = a.live_windows();
            crate::genie::remember_hidden(&windows);
            crate::genie::minimize_all(&windows);
        }
    }
}

thread_local! {
    static STATE: std::cell::RefCell<Option<Switcher>> = const { std::cell::RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Switcher) -> R) -> Option<R> {
    STATE.with(|st| st.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(f)))
}

fn key_input(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() },
        },
    }
}

/// VK 0xE8 is unassigned: it only tells the foreground app that Alt was used for a shortcut.
fn dummy_key() {
    unsafe {
        SendInput(&[key_input(0xE8, false), key_input(0xE8, true)], size_of::<INPUT>() as i32);
    }
}

fn down(vk: i32) -> bool {
    unsafe { GetAsyncKeyState(vk) < 0 }
}

fn post(msg: u32, wp: usize) {
    unsafe {
        let _ = PostMessageW(Switcher::hwnd(), msg, WPARAM(wp), LPARAM(0));
    }
}

fn post_end(msg: u32, released: usize) {
    let ticket = TABS.deactivate();
    if unsafe { PostMessageW(Switcher::hwnd(), msg, WPARAM(released), LPARAM(ticket as isize)) }.is_err() {
        TABS.abandon();
    }
}

unsafe extern "system" fn kb_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(HHOOK::default(), code, wp, lp);
    }
    let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
    let vk = k.vkCode as u16;
    if vk == 0xE8 && k.flags.0 & LLKHF_INJECTED.0 != 0 {
        return CallNextHookEx(HHOOK::default(), code, wp, lp); // our own dummy key
    }
    let is_down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
    // Alt may already be up. Pair the release with the consumed down, and
    // leave Tab-up alone if the key was originally pressed in another app.
    if vk == VK_TAB.0 && !is_down {
        if TABS.release() { return LRESULT(1); }
        return CallNextHookEx(HHOOK::default(), code, wp, lp);
    }
    let alt = (vk == VK_TAB.0 || vk == VK_OEM_3.0)
        && (k.flags.0 & LLKHF_ALTDOWN.0 != 0 || down(VK_MENU.0 as i32));
    if vk == VK_TAB.0 && alt && !down(VK_LWIN.0 as i32) && !down(VK_RWIN.0 as i32) {
        let ticket = TABS.press();
        let back = down(VK_SHIFT.0 as i32);
        let input = (frame_stats::now_us() << 1) | back as usize;
        if PostMessageW(Switcher::hwnd(), WM_SW_TAB, WPARAM(input), LPARAM(ticket as isize)).is_err() {
            TABS.abandon();
            TABS.finish(ticket);
            TABS.release();
            return CallNextHookEx(HHOOK::default(), code, wp, lp);
        }
        return LRESULT(1);
    }
    let active = TABS.active();
    // Alt+` (the key under Esc): this hook exists only while the switcher runs, and an Alt+Tab session keeps its keys
    if vk == VK_OEM_3.0 && alt && !active && BACKTICK.load(Ordering::Relaxed) && !down(VK_LWIN.0 as i32) && !down(VK_RWIN.0 as i32) {
        if is_down {
            post(WM_SW_CYCLE, down(VK_SHIFT.0 as i32) as usize);
        }
        return LRESULT(1);
    }
    if !active {
        return CallNextHookEx(HHOOK::default(), code, wp, lp);
    }
    if !is_down && (vk == VK_LMENU.0 || vk == VK_RMENU.0 || vk == VK_MENU.0) {
        post_end(WM_SW_COMMIT, frame_stats::now_us());
        return CallNextHookEx(HHOOK::default(), code, wp, lp);
    }
    let msg = match VIRTUAL_KEY(vk) {
        VK_ESCAPE => Some((WM_SW_CANCEL, 0)),
        VK_LEFT => Some((WM_SW_MOVE, 0)),
        VK_RIGHT => Some((WM_SW_MOVE, 1)),
        VK_HOME => Some((WM_SW_MOVE, 2)),
        VK_END => Some((WM_SW_MOVE, 3)),
        VK_RETURN => Some((WM_SW_COMMIT, 0)),
        VK_Q => Some((WM_SW_QUIT, 0)),
        VK_H => Some((WM_SW_HIDE, 0)),
        _ => None,
    };
    if let Some((m, w)) = msg {
        if is_down {
            if m == WM_SW_CANCEL || m == WM_SW_COMMIT {
                post_end(m, w);
            } else {
                post(m, w);
            }
        }
        return LRESULT(1);
    }
    CallNextHookEx(HHOOK::default(), code, wp, lp)
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SW_TAB => {
            with(|s| {
                s.discard_abandoned();
                s.ticket = lp.0 as usize;
                let (back, pressed) = (wp.0 & 1 != 0, wp.0 >> 1);
                if s.apps.is_empty() {
                    s.start(back, pressed);
                } else {
                    if s.shown { s.timings.pending_selection = pressed; }
                    s.step(back);
                }
            });
            return LRESULT(0);
        }
        WM_SW_CYCLE => {
            with(|s| s.cycle_app_windows(wp.0 == 1));
            return LRESULT(0);
        }
        WM_SW_MOVE => {
            with(|s| match wp.0 {2=>s.select(0),3=>s.select(s.apps.len().saturating_sub(1)),_=>s.step(wp.0==0)});
            return LRESULT(0);
        }
        WM_SW_COMMIT => {
            with(|s| if s.session != 0 && s.ticket == lp.0 as usize { s.commit(wp.0); });
            return LRESULT(0);
        }
        WM_SW_CANCEL => {
            with(|s| if s.session != 0 && s.ticket == lp.0 as usize { s.end(); });
            return LRESULT(0);
        }
        WM_SW_QUIT => {
            // 确认框有自己的消息循环，打开前先释放 RefCell，允许新一轮切换和图标通知。
            if let Some(app) = with(Switcher::take_for_quit).flatten() {
                if crate::dock::confirm_close_all(HWND::default(), &app.name, app.wins.len()) {
                    for h in app.live_windows() { shell::close(h); }
                }
            }
            return LRESULT(0);
        }
        WM_SW_HIDE => {
            with(|s| s.hide_selected());
            return LRESULT(0);
        }
        WM_SW_ICON => {
            with(|s| s.icons_in());
            return LRESULT(0);
        }
        WM_SW_FRAME => {
            if frames::receive(wp.0) {
                with(|s| {
                    if s.session != wp.0 || !TABS.current_session(s.session) { return; }
                    // 键盘线程已接收下一次 Tab 时，让对应的选择消息先执行。
                    if TABS.can_poll(s.ticket) {
                        s.render();
                    } else {
                        s.request_frame();
                    }
                });
            }
            return LRESULT(0);
        }
        WM_SW_GLASS => {
            with(|s| {
                if s.session == wp.0 && s.glass_job.as_ref().is_some_and(|job| job.image(s.session, s.size).is_some()) {
                    s.fallback = None;
                    s.invalidate_content();
                }
            });
            return LRESULT(0);
        }
        WM_TIMER => {
            with(|s| {
                s.discard_abandoned();
                if s.session == 0 { return; }
                if wp.0 == timer_id(s.session, TIMER_POLL) {
                    if !down(VK_MENU.0 as i32) && TABS.can_poll(s.ticket) { s.commit(0); }
                } else if wp.0 == timer_id(s.session, TIMER_PREPARE) {
                    let _ = KillTimer(h, wp.0);
                    if TABS.current_session(s.session) { s.prepare(true); }
                } else if wp.0 == timer_id(s.session, TIMER_SHOW) {
                    let _ = KillTimer(h, wp.0);
                    if TABS.current_session(s.session) { s.show(); }
                }
            });
            return LRESULT(0);
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let (x, y) = ((lp.0 & 0xFFFF) as i16 as f32, ((lp.0 >> 16) & 0xFFFF) as i16 as f32);
            with(|s| {
                if let Some(i) = s.cell_at(x, y) {
                    s.select(i);
                }
            });
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let (x, y) = ((lp.0 & 0xFFFF) as i16 as f32, ((lp.0 >> 16) & 0xFFFF) as i16 as f32);
            with(|s| {
                if let Some(i) = s.cell_at(x, y) {
                    s.sel = i;
                    s.commit(0);
                }
            });
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(h, msg, wp, lp)
}

/// Whether Alt+` cycles windows (the AltBacktick setting): set on the app's thread at start and on each change.
pub fn set_backtick(on: bool) {
    BACKTICK.store(on, Ordering::Relaxed);
}

/// Start the switcher thread: its window, the keyboard hook and a message loop.
pub fn start() {
    std::thread::spawn(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let hinst = GetModuleHandleW(None).unwrap();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: w!("MacDockSwitcher"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            w!("MacDockSwitcher"), w!("MacDock Switcher"), WS_POPUP, 0, 0, 1, 1, HWND::default(), HMENU::default(), hinst, None,
        ) else {
            return;
        };
        HWND_SW.store(hwnd.0 as isize, Ordering::Relaxed);
        let vdm: Option<IVirtualDesktopManager> = CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL).ok();
        let sw = Switcher::new(hwnd, vdm, target_monitor());
        STATE.with(|st| *st.borrow_mut() = Some(sw));
        with(|s| {
            // ask for the running apps' icons now, so the first Alt+Tab has them
            s.collect();
            s.place();
            s.want_icons();
            s.apps.clear();
        });
        hook_thread();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

/// The keyboard hook on a thread of its own that does nothing else. Windows calls a low-level hook through
/// its thread's message loop and passes the key on when the hook does not answer in time; while the switcher
/// thread was busy (listing windows, loading icons, capturing the glass, switching apps) a quick second
/// Alt+Tab reached Windows and opened its own switcher. Windows also drops a hook that keeps timing out.
fn hook_thread() {
    std::thread::spawn(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_proc), hinst, 0) else { return };
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnhookWindowsHookEx(hook);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: isize, executable: &str) -> AppWindow {
        AppWindow {
            hwnd: HWND(id as *mut _),
            pid: id as u32,
            exe: Some(format!(r"C:\Test\{executable}.exe")),
            aumid: None, window_aumid: None, profile_directory: None, relaunch: None,
            title: format!("Window {id}"),
        }
    }

    #[test]
    fn rapid_selection_keeps_order_before_first_paint() {
        let mut sw = Switcher::new(HWND::default(), None, 0);
        let windows = vec![window(1, "Alpha"), window(2, "Alpha"), window(3, "Bravo"),
                           window(4, "Charlie"), window(5, "Delta")];
        sw.group_windows(windows.clone());
        assert_eq!(sw.apps.len(), 4);
        assert_eq!(sw.apps[0].wins.len(), 2);
        sw.step(false);
        assert_eq!(sw.apps[sw.sel].name, "Bravo");
        sw.step(false);
        sw.step(false);
        sw.step(true);
        assert_eq!(sw.apps[sw.sel].name, "Charlie");
        assert!(!sw.shown && sw.slide.is_none() && sw.glass_job.is_none());
        sw.sel = 0;
        sw.step(true);
        assert_eq!(sw.apps[sw.sel].name, "Delta");
        sw.step(false);
        assert_eq!(sw.sel, 0);
        sw.per_window = true;
        sw.group_windows(windows);
        sw.step(false);
        assert_eq!(sw.apps[sw.sel].name, "Window 2");
        assert_eq!(sw.apps[0].icon, sw.apps[1].icon);
    }

    #[test]
    fn pending_tab_or_escape_takes_priority_over_poll() {
        let tabs = Tabs::new();
        let first = tabs.press();
        let next = tabs.press();
        assert!(!tabs.can_poll(first));
        assert!(tabs.can_poll(next));
        tabs.deactivate();
        assert!(!tabs.can_poll(next));
        let reopened = tabs.press();
        tabs.finish(next);
        assert!(tabs.can_poll(reopened));
        assert!(!tabs.current_session(first));
        assert!(tabs.current_session(reopened));
        tabs.abandon();
        assert_eq!(tabs.abandoned.load(Ordering::Acquire), reopened);
        for a in [TIMER_SHOW, TIMER_PREPARE, TIMER_POLL] {
            for b in [TIMER_SHOW, TIMER_PREPARE, TIMER_POLL] {
                assert_ne!(timer_id(first, a), timer_id(reopened, b));
            }
        }
    }

    #[test]
    fn restore_only_the_selected_group_and_preserve_partial_minimization() {
        let all = [window(1, "A").hwnd, window(2, "A").hwnd, window(3, "A").hwnd];
        let (front, others) = activation_order(&all, &[], |h| h != all[1]).unwrap();
        assert_eq!(front, all[1]);
        assert!(others.is_empty());
        let (front, others) = activation_order(&all, &[], |_| true).unwrap();
        assert_eq!(front, all[0]);
        assert_eq!(others, &all[1..]);
        let (front, others) = activation_order(&all, &all[1..], |_| panic!("hidden list takes precedence")).unwrap();
        assert_eq!(front, all[1]);
        assert_eq!(others, &all[2..]);
        assert!(activation_order(&[], &[], |_| false).is_none());
    }

    #[test]
    fn all_displays_skips_window_placement_queries() {
        assert!(listed(true, || panic!("unnecessary monitor lookup"), false, 0));
        assert!(!listed(false, || panic!("wrong desktop"), true, 0));
    }

    fn synthetic_icon(px: u32) -> Icon {
        let mut icon = Icon::for_window(&window(1, "Example"));
        let mut pm = Pixmap::new(px, px).unwrap();
        for (i, bgra) in pm.data_mut().chunks_exact_mut(4).enumerate() {
            let (x,y) = (i as u32 % px, i as u32 / px);
            let alpha = (x.min(y).min(px - x - 1).min(px - y - 1) * 28).min(255) as u8;
            bgra.copy_from_slice(&[alpha / 3, alpha / 2, alpha.saturating_sub((x % 56) as u8), alpha]);
        }
        icon.pm = Some(pm);
        icon.px = px;
        icon
    }

    #[test]
    fn returning_to_cached_dpi_rejects_late_icons_without_another_load() {
        let mut sw = Switcher::new(HWND::default(), None, 0);
        let (tx, rx) = mpsc::channel();
        sw.loader = Some(tx);
        sw.group_windows(vec![window(1, "Example")]);
        let key = sw.apps[0].icon.clone();
        sw.icons.insert(key.clone(), synthetic_icon(164));
        sw.icon_px = 103;
        sw.want_icons();
        let other_screen = rx.try_recv().unwrap();
        assert_eq!(other_screen.px, 103);
        sw.icon_px = 164;
        sw.want_icons();
        assert!(rx.try_recv().is_err());
        sw.apply_icons(vec![LoadedIcon {
            key: key.clone(), px: other_screen.px, pixels: Pixmap::new(103, 103),
            resting: None, name: "Old".into(),
        }]);
        assert_eq!(sw.icons[&key].pm.as_ref().unwrap().width(), 164);
        assert_eq!(sw.apps[0].name, "Example");
    }

    #[test]
    fn loader_prepares_the_actual_resting_size_for_fractional_dpi() {
        let mut sw = Switcher::new(HWND::default(), None, 0);
        let (tx, rx) = mpsc::channel();
        sw.loader = Some(tx);
        sw.s = 1.25;
        sw.cell = (ICON + 2. * CELL_PAD) * sw.s;
        sw.icon_px = 103;
        sw.group_windows(vec![window(1, "Alpha"), window(2, "Bravo")]);
        sw.want_icons();
        for i in 0..2 {
            let job = rx.try_recv().unwrap();
            let mut icon = synthetic_icon(job.px);
            icon.resting = RestingIcon::prepare(icon.pm.as_ref().unwrap(), job.centre, job.resting_side);
            let cached = icon.resting.as_ref().unwrap().pixels.data().as_ptr();
            let (x, y) = sw.cell_origin(i);
            let mut surface = Pixmap::new(420, 240).unwrap();
            icon.draw(&mut surface.as_mut(), (x + sw.cell * 0.5, y + sw.cell * 0.5), icon_side(sw.cell, 0.), Sampling::Resting);
            assert_eq!(cached, icon.resting.as_ref().unwrap().pixels.data().as_ptr());
        }
    }

    #[test]
    fn resting_icon_reuses_pixels_and_tracks_fractional_positions() {
        let mut icon = synthetic_icon(82);
        for (centre, side) in [((76., 76.), 77.08), ((76.5, 76.25), 77.08), ((75., 76.75), 66.03)] {
            let mut expected = Pixmap::new(162, 152).unwrap();
            expected.fill(Color::from_rgba8(38, 48, 60, 255));
            let mut actual = expected.clone();
            icon.draw(&mut expected.as_mut(), centre, side, Sampling::Normal);
            icon.draw(&mut actual.as_mut(), centre, side, Sampling::Resting);
            let delta = expected.data().iter().zip(actual.data()).map(|(a,b)| a.abs_diff(*b)).max().unwrap();
            assert!(delta <= 2, "Unexpected difference of {delta} at {centre:?}");
            let cached = icon.resting.as_ref().unwrap().pixels.data().as_ptr();
            icon.draw(&mut actual.as_mut(), centre, side, Sampling::Resting);
            assert_eq!(cached, icon.resting.as_ref().unwrap().pixels.data().as_ptr());
        }
    }

    #[test]
    fn moving_icons_keep_bicubic_sampling_across_native_size() {
        let mut icon = synthetic_icon(82);
        for side in [77.08, 80.9, 81.8, 82., 82.5, 83.1, 86.92] {
            let centre = (73.25, 77.5);
            let source = icon.pm.as_ref().unwrap();
            let (scale, x, y) = icon_transform(source, centre, side);
            let mut expected = Pixmap::new(160, 160).unwrap();
            expected.fill(Color::from_rgba8(48, 32, 68, 221));
            let mut actual = expected.clone();
            let transform = Transform::from_row(scale, 0., 0., scale, x, y);
            let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
            expected.draw_pixmap(0, 0, source.as_ref(), &paint, transform, None);
            icon.draw(&mut actual.as_mut(), centre, side, Sampling::Normal);
            assert!(actual.data() == expected.data(), "sampling changed at size {side}");
        }
    }

    #[test]
    fn moving_cells_match_full_pixels_during_reversal_and_wraparound() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let mut sw = Switcher::new(HWND::default(), None, 0);
            sw.s = scale;
            sw.cell = (ICON + 2. * CELL_PAD) * scale;
            sw.first = 1;
            sw.vis = 7;
            sw.sel = 3;
            let width = (2. * MARGIN + 2. * PAD) * scale + sw.cell * sw.vis as f32;
            let height = (2. * MARGIN + 1.5 * PAD + NAME_H) * scale + sw.cell;
            sw.size = (width.ceil() as u32, height.ceil() as u32);
            sw.group_windows((1..=9).map(|n| window(n, &format!("App{n}"))).collect());
            for (i, app) in sw.apps.iter().enumerate() {
                if i != 4 { sw.icons.insert(app.icon.clone(), synthetic_icon((ICON * scale).round() as u32)); }
            }
            let mut label = Pixmap::new((230. * scale) as u32, (15. * scale) as u32).unwrap();
            label.fill(Color::from_rgba8(220, 230, 255, 180));
            sw.label = Some(("Example".into(), sw.size.0, Some(label)));
            let mut base = Pixmap::new(sw.size.0, sw.size.1).unwrap();
            base.fill(Color::from_rgba8(37, 44, 61, 201));
            let mut partial = base.clone();
            let mut previous = None;
            let mut saved_work = false;
            for position in [0., 0.46, 1.25, 1.02, 3.7, 6., 0., 0.55, 0.] {
                if position == 1.25 { sw.label = None; }
                if position == 3.7 {
                    let mut label = Pixmap::new((110. * scale) as u32, (15. * scale) as u32).unwrap();
                    label.fill(Color::from_rgba8(250, 250, 250, 210));
                    sw.label = Some(("New".into(), sw.size.0, Some(label)));
                }
                let highlight = Highlight { x: sw.cell_origin(sw.first).0 + position * sw.cell };
                let next = sw.composition(highlight, &base);
                let mut full = base.clone();
                sw.draw(&mut full.as_mut(), highlight, true);
                let before = partial.clone();
                let (cells, dirty) = sw.restore_cells(&mut partial.as_mut(), &base, previous, next);
                saved_work |= cells.len() < sw.vis;
                sw.draw_cells(&mut partial.as_mut(), highlight, cells, true);
                assert!(partial.data() == full.data(), "scale {scale}, position {position}");
                if let Some(rect) = dirty {
                    let stride = sw.size.0 as usize * 4;
                    for (old, new) in before.data().chunks_exact(stride).zip(partial.data().chunks_exact(stride)) {
                        assert!(old[..rect.left as usize * 4] == new[..rect.left as usize * 4]);
                        assert!(old[rect.right as usize * 4..] == new[rect.right as usize * 4..]);
                    }
                } else {
                    assert!(previous.is_none());
                }
                previous = Some(next);
            }
            assert!(saved_work);
            let replacement = base.clone();
            let next = sw.composition(sw.highlight(Instant::now()), &replacement);
            assert_eq!(sw.restore_cells(&mut partial.as_mut(), &replacement, previous, next),
                (sw.first..sw.first + sw.vis, None));
            assert!(partial.data() == replacement.data());
        }
    }

    #[test]
    fn low_caps_do_not_extend_fade_or_selection() {
        let mut sw = Switcher::new(HWND::default(), None, 0);
        let start = Instant::now();
        let fade_end = start + Duration::from_millis(110);
        let slide_end = start + Duration::from_millis(46);
        sw.shown_at = Some(start);
        sw.cell = 106.;
        sw.sel = 1;
        sw.slide = Some(Slide { started: start, duration_ms: REPEAT_SLIDE_MS, from: sw.cell_origin(0).0 });
        assert_eq!(sw.next_endpoint(start), Some(slide_end));
        assert_eq!(sw.next_endpoint(slide_end), Some(fade_end));
        assert_eq!(sw.highlight(slide_end).x, sw.cell_origin(1).0);
        assert_eq!(sw.alpha(fade_end), 255);
        assert_eq!(sw.next_endpoint(fade_end), None);
    }

    #[test]
    fn rapid_glide_keeps_full_quality_and_fade_reuses_content() {
        let mut sw = Switcher::new(HWND::default(), None, 0);
        let start = Instant::now();
        sw.shown_at = Some(start);
        sw.cell = 106.;
        sw.sel = 1;
        let first = sw.highlight(start);
        let later = start + Duration::from_millis(16);
        assert_eq!(first, sw.highlight(later));
        assert_ne!(sw.alpha(start), sw.alpha(later));
        sw.slide = Some(Slide { started: start, duration_ms: REPEAT_SLIDE_MS, from: sw.cell_origin(0).0 });
        let moving = sw.highlight(later);
        assert!(moving.x > sw.cell_origin(0).0 && moving.x < first.x);
        assert_eq!(moving.icon(moving.x + sw.cell * 0.5, sw.cell).1, Sampling::Normal);
        assert_eq!(moving.icon(moving.x + sw.cell * 2., sw.cell).1, Sampling::Resting);
        assert_eq!(sw.highlight(start + Duration::from_millis(47)), first);
        sw.painted = Some(sw.composition(first, &Pixmap::new(4, 4).unwrap()));
        sw.invalidate_content();
        assert_eq!(sw.painted, None);
    }

    /// 用同一个高分屏面板和选框轨迹比较逐个重采样、静态图标缓存与局部合成。
    /// 只绘制离屏像素，不访问真实桌面。
    #[test]
    #[ignore = "offline 120 Hz synthetic panel comparison for optimized builds"]
    fn compare_switcher_frame_cost() {
        let mut sw = Switcher::new(HWND::default(), None, 0);
        sw.s = 2.;
        sw.cell = 212.;
        sw.size = (2344, 480);
        sw.vis = 10;
        sw.icon_px = 164;
        sw.group_windows((1..=10).map(|id| window(id, &format!("App{id}"))).collect());
        for (i, app) in sw.apps.iter().enumerate() {
            let mut icon = synthetic_icon(sw.icon_px);
            let (x, y) = sw.cell_origin(i);
            let centre = (x + sw.cell * 0.5, y + sw.cell * 0.5);
            icon.resting = RestingIcon::prepare(icon.pm.as_ref().unwrap(), centre, icon_side(sw.cell, 0.));
            sw.icons.insert(app.icon.clone(), icon);
        }
        let base = plain_glass(sw.size, sw.s, sw.panel()).unwrap();
        let mut frame = base.clone();
        let mut partial = base.clone();
        let mut previous = None;
        let mut samples = [Vec::new(), Vec::new(), Vec::new()];
        let origin = Instant::now();
        for n in 0usize..62 {
            let index = n / 12;
            sw.sel = index + 1;
            sw.slide = Some(Slide { from: sw.cell_origin(index).0, started: origin, duration_ms: SLIDE_MS });
            let now = origin + Duration::from_secs_f64((n % 12) as f64 / 120.);
            sw.ensure_label();
            for mode in [n % 3, (n + 1) % 3, (n + 2) % 3] {
                let highlight = sw.highlight(now);
                let start = Instant::now();
                if mode == 2 {
                    let next = sw.composition(highlight, &base);
                    let (cells, _) = sw.restore_cells(&mut partial.as_mut(), &base, previous, next);
                    sw.draw_cells(&mut partial.as_mut(), highlight, cells, true);
                    previous = Some(next);
                    std::hint::black_box(partial.data());
                } else {
                    frame.data_mut().copy_from_slice(base.data());
                    sw.draw(&mut frame.as_mut(), highlight, mode != 0);
                    std::hint::black_box(frame.data());
                }
                if n >= 2 { samples[mode].push(start.elapsed().as_micros()); }
            }
        }
        for (times, name) in samples.iter_mut().zip(["resample", "cached", "partial"]) {
            times.sort_unstable();
            let long = times.iter().filter(|&&us| us > 25_000).count();
            eprintln!("2344x480 {name} n={} p50={}us p95={}us max={}us over25ms={long}",
                times.len(), times[29], times[56], times.last().unwrap());
        }
    }

    #[test]
    #[ignore = "offline synthetic icon resampling comparison for optimized builds"]
    fn compare_static_icon_render() {
        let mut icons = (0..10).map(|_| synthetic_icon(164)).collect::<Vec<_>>();
        let mut scene = Pixmap::new(2120, 240).unwrap();
        let mut times = [Vec::new(), Vec::new()];
        for round in 0..32 {
            for mode in [round % 2, 1 - round % 2] {
                scene.fill(Color::from_rgba8(40, 40, 42, 255));
                let start = Instant::now();
                for (i, icon) in icons.iter_mut().enumerate() {
                    let cx = 106. + i as f32 * 212.;
                    let sampling = if mode == 1 { Sampling::Resting } else { Sampling::Normal };
                    icon.draw(&mut scene.as_mut(), (cx, 120.), 154.16, sampling);
                }
                std::hint::black_box(scene.data());
                if round >= 2 { times[mode].push(start.elapsed().as_micros()); }
            }
        }
        for (samples, label) in times.iter_mut().zip(["uncached", "cached"]) {
            samples.sort_unstable();
            eprintln!("10 icons {label} p50 {}us p95 {}us", samples[14], samples[28]);
        }
    }

    #[test]
    fn rapid_repress_survives_previous_commit() {
        let tabs = Tabs::new();
        let mut last = 0;
        for i in 0..10000 {
            let next = tabs.press();
            tabs.finish(last);
            assert!(tabs.active());
            if i % 2 == 0 { tabs.deactivate(); }
            assert!(tabs.release());
            assert!(!tabs.release());
            tabs.deactivate();
            assert!(!tabs.active());
            last = next;
        }
    }

    #[test]
    fn held_alt_and_repeating_tab() {
        let tabs = Tabs::new();
        assert!(!tabs.release());
        let mut last = tabs.press();
        for _ in 0..10000 {
            let next = tabs.press();
            tabs.finish(last);
            assert!(tabs.active());
            last = next;
        }
        assert!(tabs.release());
        assert!(tabs.active());
        tabs.finish(last);
        assert!(!tabs.active());
    }

    /// 仅用系统图标和合成底图检查等待背景和毛玻璃就绪两种状态，不抓取用户桌面。
    #[test]
    #[ignore = "offscreen preview with stock Windows icons, writes target/switcher-performance-preview.png"]
    fn offscreen_glass_preview() {
        unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
        let mut sw = Switcher::new(HWND::default(), None, 0);
        sw.s = 2.;
        sw.cell = 212.;
        sw.size = (1284, 480);
        sw.vis = 5;
        sw.sel = 1;
        let root = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        for (name, file) in [
            ("File Explorer", "explorer.exe"), ("Notepad", r"System32\notepad.exe"),
            ("Task Manager", r"System32\Taskmgr.exe"), ("Command Prompt", r"System32\cmd.exe"),
            ("Registry Editor", "regedit.exe"),
        ] {
            let path = root.join(file).to_string_lossy().into_owned();
            let image = shell::icon(&path, 164).map(|p| crate::tile::native(p, 164));
            let mut icon = Icon::for_window(&window(1, name));
            icon.pm = image;
            sw.icons.insert(name.into(), icon);
            sw.apps.push(App { key: name.into(), name: name.into(), wins: Vec::new(), icon: name.into() });
        }
        sw.ensure_label();
        let (w, h) = sw.size;
        let mut under = Pixmap::new(w, h).unwrap();
        for (i, pixel) in under.data_mut().chunks_exact_mut(4).enumerate() {
            let x = (i % w as usize) as f32 / w as f32;
            let y = (i / w as usize) as f32 / h as f32;
            let glow = (1. - ((x - 0.36) * 2. + y * 0.45).abs()).max(0.);
            pixel.copy_from_slice(&[(100. + 108. * glow) as u8, (50. + 115. * x) as u8, (48. + 65. * glow) as u8, 255]);
        }
        let mut blurred = under.clone();
        gfx::blur(&mut blurred, 30. * sw.s);
        let plain = plain_glass(sw.size, sw.s, sw.panel()).unwrap();
        let ready = finish_glass(&blurred, sw.s, sw.panel()).unwrap();
        let mut preview = Pixmap::new(w, 2 * h).unwrap();
        for (i, mut panel) in [plain, ready].into_iter().enumerate() {
            sw.draw(&mut panel.as_mut(), sw.highlight(Instant::now()), true);
            gfx::blit_over(&mut preview.as_mut(), &under, 0, (i as u32 * h) as i32);
            gfx::blit_over(&mut preview.as_mut(), &panel, 0, (i as u32 * h) as i32);
        }
        let path = format!(r"{}\target\switcher-performance-preview.png", env!("CARGO_MANIFEST_DIR"));
        assert!(gfx::save_png(&path, w, 2 * h, preview.data()));
    }

    /// Writes target/switcher_glide.png (the square half way from the first app to the third) and
    /// target/switcher.png (settled), over the real screen. One app has no icon: its faint tile shows.
    #[test]
    #[ignore]
    fn switcher_snapshot() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let mut sw = Switcher::new(HWND::default(), None, target_monitor());
        sw.shown = true;
        for (name, src) in [
            ("File Explorer", r"C:\Windows\explorer.exe"),
            ("Notepad", r"C:\Windows\System32\notepad.exe"),
            ("Command Prompt", r"C:\Windows\System32\cmd.exe"),
            ("Missing", r"C:\nowhere\missing.exe"),
            ("Registry Editor", r"C:\Windows\regedit.exe"),
        ] {
            let key = format!("exe:{src}");
            sw.icons.insert(key.clone(), Icon { name: name.into(), src: src.into(), exe: None, pm: None, resting: None, px: 0, asked: 0 });
            sw.apps.push(App { icon: key.clone(), key, name: name.into(), wins: Vec::new() });
        }
        sw.place();
        let px = sw.icon_px;
        for ic in sw.icons.values_mut() {
            ic.pm = shell::icon(&ic.src, px).map(|p| crate::tile::native(p, px));
            ic.px = px;
        }
        let mut under = gfx::capture_screen(sw.pos.0, sw.pos.1, sw.size.0, sw.size.1).unwrap();
        gfx::blur(&mut under, 30.0 * sw.s);
        sw.fallback = finish_glass(&under, sw.s, sw.panel());
        let now = Instant::now();
        sw.slide = Some(Slide { from: sw.cell_origin(0).0, started: now - Duration::from_millis(30), duration_ms: SLIDE_MS });
        sw.sel = 2;
        for (file, slide) in [("switcher_glide", sw.slide), ("switcher", None)] {
            sw.slide = slide;
            sw.ensure_label();
            let mut pm = sw.fallback.clone().unwrap();
            sw.draw(&mut pm.as_mut(), sw.highlight(now), true);
            let path = format!(r"{}\target\{file}.png", env!("CARGO_MANIFEST_DIR"));
            assert!(gfx::save_png(&path, pm.width(), pm.height(), pm.data()));
        }
    }

    #[test]
    fn listed_keeps_current_desktop_and_optionally_this_screen() {
        // this screen only: a window on the other monitor is out, even on the current desktop
        assert!(listed(true, || 1, true, 1));
        assert!(!listed(true, || 2, true, 1));
        // all screens: the other monitor's windows are listed
        assert!(listed(true, || 2, false, 1));
        // another virtual desktop is out whatever the monitor
        assert!(!listed(false, || 1, true, 1));
        assert!(!listed(false, || 2, false, 1));
    }

    // 125% display scale, the laptop screen: the panel inset is 40 DIPs and the name sits 12 DIPs in
    const S: f32 = 1.25;
    const PX: f32 = 40.0 * S;

    #[test]
    fn name_x_keeps_a_long_name_inside_a_one_app_panel() {
        // the 25 Nov 2026 crash: one app comes to a 185 px panel, its name to 165 px, and
        // `clamp(px + 12s, px + pw - 12s - tw)` was `clamp(65.0, 55.0)`
        let pw = 185.0;
        assert_eq!(name_x(PX + 16.0 * S + 72.5, 165.0, PX, pw, S), 65.0);
        // a name wider than the whole panel lands on the left inset instead of panicking
        assert_eq!(name_x(PX + 100.0, 300.0, PX, pw, S), 65.0);
    }

    #[test]
    fn name_x_centres_a_short_name_and_stops_at_both_edges() {
        let pw = 500.0;
        assert_eq!(name_x(PX + 100.0, 100.0, PX, pw, S), PX + 50.0); // room to centre: untouched
        assert_eq!(name_x(PX + 20.0, 100.0, PX, pw, S), 65.0); // hugging the left edge
        assert_eq!(name_x(PX + 460.0, 100.0, PX, pw, S), 435.0); // hugging the right edge
    }
}
