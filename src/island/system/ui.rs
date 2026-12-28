//! Native tool windows. The window procedure never borrows the editor state.
//! It queues input for the tool's private view loop. Changes to the Dock and
//! shared settings are returned separately through the island module's channel.
use super::{
    image::{Area, Point},
    media::Outcome,
};
use crate::{gfx, i18n::t, shell::wide};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    mem::size_of,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};
use tiny_skia::Pixmap;
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::{
            Controls::{DRAWITEMSTRUCT, EM_SETLIMITTEXT, ODS_FOCUS, ODS_SELECTED},
            HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{
                GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE,
                VK_RETURN, VK_SHIFT, VK_TAB,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

pub(super) const BACK: COLORREF = rgb(28, 28, 31);
pub(super) const WHITE: COLORREF = rgb(246, 247, 250);
pub(super) const MUTED: COLORREF = rgb(188, 192, 203);
pub(super) const BLUE: COLORREF = rgb(10, 132, 255);
const SWATCH: PCWSTR = w!("WinDock.Island.Ink");
const TOOL_CLASS: PCWSTR = w!("WinDock.Island.Tools");
const INIT_ERROR: &str = "Could not open the tool window";
const STOP_UI: u32 = WM_APP + 241;
const SHOW_UI: u32 = WM_APP + 242;

pub(super) const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

#[derive(Default)]
pub(super) struct Life {
    pub stopping: AtomicBool,
    thread: AtomicU32,
}
impl Life {
    pub fn show(&self) {
        let thread = self.thread.load(Ordering::Acquire);
        if thread != 0 && !self.stopping.load(Ordering::Acquire) {
            unsafe {
                let _ = PostThreadMessageW(thread, SHOW_UI, WPARAM(0), LPARAM(0));
            }
        }
    }
    pub fn start(&self) {
        self.thread
            .store(unsafe { GetCurrentThreadId() }, Ordering::Release);
    }
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        let id = self.thread.swap(0, Ordering::AcqRel);
        if id != 0 {
            unsafe {
                let _ = PostThreadMessageW(id, STOP_UI, WPARAM(0), LPARAM(0));
            }
        }
    }
    pub fn done(&self) {
        self.thread.store(0, Ordering::Release);
    }
}

#[derive(Debug, Copy, Clone)]
pub(super) enum Event {
    Paint,
    Resize,
    Down(Point),
    Up(Point),
    Move(Point),
    Double(Point),
    Right,
    Wheel(i16),
    Click(u16),
    Key(u16, bool),
    Tick,
    Close,
    Display,
    LostCapture,
}

thread_local! {
    static COMPOSING:Cell<HWND>=Cell::new(HWND::default());
    static INPUT:RefCell<VecDeque<(HWND,Event)>>=RefCell::new(VecDeque::new());
}

unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_IME_STARTCOMPOSITION => COMPOSING.set(hwnd),
        WM_IME_ENDCOMPOSITION | WM_KILLFOCUS | WM_NCDESTROY => {
            if COMPOSING.get() == hwnd {
                COMPOSING.set(HWND::default());
            }
            if msg == WM_NCDESTROY {
                let _ = RemoveWindowSubclass(hwnd, Some(edit_proc), id);
            }
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, w, l)
}

fn enqueue(hwnd: HWND, event: Event) {
    INPUT.with(|q| {
        let mut q = q.borrow_mut();
        if let Some((target, prior)) = q.back_mut() {
            if *target == hwnd
                && matches!(
                    (*prior, event),
                    (Event::Move(_), Event::Move(_))
                        | (Event::Paint, Event::Paint)
                        | (Event::Resize, Event::Resize)
                        | (Event::Tick, Event::Tick)
                )
            {
                *prior = event;
                return;
            }
        }
        q.push_back((hwnd, event));
    });
}

pub(super) fn rect(a: Area) -> RECT {
    RECT {
        left: a.x,
        top: a.y,
        right: a.x + a.w as i32,
        bottom: a.y + a.h as i32,
    }
}
pub(super) fn area(r: RECT) -> Area {
    Area {
        x: r.left,
        y: r.top,
        w: (r.right - r.left).max(1) as u32,
        h: (r.bottom - r.top).max(1) as u32,
    }
}
pub(super) fn fill(dc: HDC, bounds: Area, color: COLORREF) {
    unsafe {
        SetDCBrushColor(dc, color);
        let _ = FillRect(dc, &rect(bounds), HBRUSH(GetStockObject(DC_BRUSH).0));
    }
}
pub(super) fn text(dc: HDC, bounds: Area, s: &str, color: COLORREF, center: bool) {
    unsafe {
        let mut utf: Vec<u16> = s.encode_utf16().collect();
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT);
        let flags = DT_END_ELLIPSIS
            | DT_NOPREFIX
            | DT_VCENTER
            | DT_SINGLELINE
            | if center { DT_CENTER } else { DT_LEFT };
        DrawTextW(dc, &mut utf, &mut rect(bounds), flags);
    }
}
pub(super) fn pixels(dc: HDC, p: &Pixmap, at: Area) {
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: p.width() as i32,
                biHeight: -(p.height() as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        SetStretchBltMode(dc, HALFTONE);
        StretchDIBits(
            dc,
            at.x,
            at.y,
            at.w as i32,
            at.h as i32,
            0,
            0,
            p.width() as i32,
            p.height() as i32,
            Some(p.data().as_ptr().cast()),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

fn control_text(h: HWND) -> String {
    unsafe {
        let mut buf = vec![0u16; (GetWindowTextLengthW(h).max(0) as usize + 1).min(32768)];
        let n = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

unsafe fn draw_button(item: &DRAWITEMSTRUCT) {
    let (dc, hwnd) = (item.hDC, item.hwndItem);
    let bounds = area(item.rcItem);
    let selected = GetPropW(hwnd, SWATCH).0 as usize;
    let active = selected != 0;
    let face = if item.itemState.0 & ODS_SELECTED.0 != 0 {
        rgb(36, 95, 163)
    } else if active {
        rgb(10, 100, 210)
    } else {
        rgb(52, 53, 58)
    };
    fill(dc, bounds, BACK);
    SetDCBrushColor(dc, face);
    SetDCPenColor(
        dc,
        if item.itemState.0 & ODS_FOCUS.0 != 0 {
            WHITE
        } else {
            face
        },
    );
    let old = SelectObject(dc, GetStockObject(DC_BRUSH));
    let old_pen = SelectObject(dc, GetStockObject(DC_PEN));
    let radius = (bounds.h / 2) as i32;
    let _ = RoundRect(dc, 0, 0, bounds.w as i32, bounds.h as i32, radius, radius);
    SelectObject(dc, old_pen);
    SelectObject(dc, old);
    let font = SendMessageW(hwnd, WM_GETFONT, WPARAM(0), LPARAM(0));
    let old_font = SelectObject(dc, HFONT(font.0 as _));
    text(dc, bounds, &control_text(hwnd), WHITE, true);
    if !old_font.is_invalid() {
        SelectObject(dc, old_font);
    }
    if selected > 1 {
        let side = (bounds.h / 11).max(2);
        fill(
            dc,
            Area {
                x: radius / 2,
                y: bounds.h as i32 - side as i32 * 2,
                w: bounds.w.saturating_sub(radius as u32),
                h: side,
            },
            COLORREF((selected - 2) as u32),
        );
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let pos = Point {
        x: lp.0 as i16 as i32,
        y: (lp.0 >> 16) as i16 as i32,
    };
    let event = match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            Event::Paint
        }
        WM_CLOSE => Event::Close,
        WM_DISPLAYCHANGE => Event::Display,
        WM_POWERBROADCAST if wp.0 as u32 == PBT_APMSUSPEND => {
            enqueue(hwnd, Event::Display);
            return LRESULT(1);
        }
        WM_SIZE => Event::Resize,
        WM_LBUTTONDOWN => {
            SetCapture(hwnd);
            Event::Down(pos)
        }
        WM_LBUTTONUP => {
            enqueue(hwnd, Event::Up(pos));
            let _ = ReleaseCapture();
            return LRESULT(0);
        }
        WM_LBUTTONDBLCLK => Event::Double(pos),
        WM_RBUTTONUP => Event::Right,
        WM_MOUSEMOVE => Event::Move(pos),
        WM_MOUSEWHEEL => Event::Wheel((wp.0 >> 16) as i16),
        WM_TIMER => Event::Tick,
        WM_CAPTURECHANGED => Event::LostCapture,
        WM_COMMAND if (wp.0 >> 16) as u32 == BN_CLICKED => Event::Click(wp.0 as u16),
        WM_DRAWITEM if lp.0 != 0 => {
            draw_button(&*(lp.0 as *const DRAWITEMSTRUCT));
            return LRESULT(1);
        }
        WM_DPICHANGED if lp.0 != 0 => {
            let r = *(lp.0 as *const RECT);
            if GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_CAPTION.0 != 0 {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            Event::Resize
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    };
    enqueue(hwnd, event);
    LRESULT(0)
}

pub(super) fn cursor() -> Point {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    Point { x: p.x, y: p.y }
}

pub(super) fn monitor(p: Point) -> (Area, f32) {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: p.x, y: p.y }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut dx = 96;
        let mut dy = 96;
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        if !GetMonitorInfoW(mon, &mut info).as_bool() {
            return (
                Area {
                    x: 0,
                    y: 0,
                    w: GetSystemMetrics(SM_CXSCREEN).max(1) as u32,
                    h: GetSystemMetrics(SM_CYSCREEN).max(1) as u32,
                },
                1.,
            );
        }
        (area(info.rcWork), dx.max(96) as f32 / 96.)
    }
}

pub(super) fn scaled(dpi: f32, v: i32) -> i32 {
    (v as f32 * dpi).round() as i32
}

pub(super) fn monitor_centres() -> Vec<Point> {
    unsafe extern "system" fn collect(_: HMONITOR, _: HDC, r: *mut RECT, data: LPARAM) -> BOOL {
        if r.is_null() {
            return BOOL(1);
        }
        let area = *r;
        let points = &mut *(data.0 as *mut Vec<Point>);
        points.push(Point {
            x: area.left + (area.right - area.left) / 2,
            y: area.top + (area.bottom - area.top) / 2,
        });
        BOOL(1)
    }
    let mut points: Vec<Point> = Vec::new();
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM((&mut points as *mut Vec<Point>) as isize),
        )
    };
    if points.is_empty() {
        points.push(cursor());
    }
    points
}

pub(super) struct Window {
    pub h: HWND,
    pub dpi: f32,
    font: HFONT,
    children: Vec<HWND>,
    edits: Vec<HWND>,
    buffer: RefCell<Option<gfx::Surface>>,
}

impl Window {
    pub fn panel(title: &str, w: i32, h: i32, flexible: bool) -> Outcome<Self> {
        Self::panel_at(title, w, h, flexible, cursor())
    }

    pub fn panel_at(title: &str, w: i32, h: i32, flexible: bool, center: Point) -> Outcome<Self> {
        let (work, dpi) = monitor(center);
        let w = scaled(dpi, w).min(work.w as i32 - 4).max(1);
        let h = scaled(dpi, h).min(work.h as i32 - 4).max(1);
        let bounds = Area {
            x: work.x + (work.w as i32 - w) / 2,
            y: work.y + (work.h as i32 - h) / 2,
            w: w as u32,
            h: h as u32,
        };
        let mut style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        if flexible {
            style |= WS_THICKFRAME | WS_MAXIMIZEBOX;
        }
        Self::create(title, bounds, style)
    }

    pub fn popup(title: &str, bounds: Area) -> Outcome<Self> {
        Self::create(title, bounds, WS_POPUP)
    }

    fn create(title: &str, bounds: Area, style: WINDOW_STYLE) -> Outcome<Self> {
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None).map_err(|_| INIT_ERROR)?.into();
            let class = WNDCLASSW {
                hInstance: instance,
                lpszClassName: TOOL_CLASS,
                lpfnWndProc: Some(proc),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                style: CS_DBLCLKS,
                ..Default::default()
            };
            let _ = RegisterClassW(&class);
            let h = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                TOOL_CLASS,
                PCWSTR(wide(t(title)).as_ptr()),
                style | WS_CLIPCHILDREN,
                bounds.x,
                bounds.y,
                bounds.w as i32,
                bounds.h as i32,
                None,
                None,
                instance,
                None,
            )
            .map_err(|_| INIT_ERROR)?;
            let attr = 1i32;
            let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, (&attr as *const i32).cast(), 4);
            let mut view = Self {
                h,
                dpi: 0.,
                font: HFONT::default(),
                children: Vec::new(),
                edits: Vec::new(),
                buffer: RefCell::new(None),
            };
            view.update_scale();
            Ok(view)
        }
    }

    pub fn show(&self, activate: bool) {
        unsafe {
            let _ = ShowWindow(self.h, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
            if activate {
                let _ = SetForegroundWindow(self.h);
            }
        }
        self.repaint();
    }

    pub fn move_to(&self, bounds: Area) {
        unsafe {
            let _ = SetWindowPos(
                self.h,
                None,
                bounds.x,
                bounds.y,
                bounds.w as i32,
                bounds.h as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub fn rect(&self) -> Area {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.h, &mut r);
        }
        area(r)
    }
    pub fn client(&self) -> Area {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.h, &mut r);
        }
        area(r)
    }

    pub fn px(&self, v: i32) -> i32 {
        scaled(self.dpi, v)
    }

    fn update_scale(&mut self) {
        let dpi = unsafe { GetDpiForWindow(self.h) }.max(96) as f32 / 96.;
        if self.dpi == dpi {
            return;
        }
        self.dpi = dpi;
        unsafe {
            let font = CreateFontW(
                -self.px(13),
                0,
                0,
                0,
                500,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                CLEARTYPE_QUALITY.0 as u32,
                0,
                PCWSTR(wide(gfx::ui_face()).as_ptr()),
            );
            if font.is_invalid() {
                return;
            }
            for &child in &self.children {
                SendMessageW(child, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            }
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font);
            }
            self.font = font;
        }
    }

    fn child(&mut self, id: u16, kind: PCWSTR, name: &str, style: u32) -> Outcome<HWND> {
        unsafe {
            let c = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                kind,
                PCWSTR(wide(name).as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style),
                0,
                0,
                1,
                1,
                self.h,
                HMENU(id as usize as _),
                None,
                None,
            )
            .map_err(|_| INIT_ERROR)?;
            SendMessageW(c, WM_SETFONT, WPARAM(self.font.0 as usize), LPARAM(1));
            self.children.push(c);
            Ok(c)
        }
    }

    pub fn button(&mut self, id: u16, label: &str) -> Outcome<HWND> {
        self.child(id, w!("BUTTON"), t(label), BS_OWNERDRAW as u32)
    }

    pub fn edit(&mut self, id: u16, initial: &str, multi: bool) -> Outcome<HWND> {
        let style = if multi {
            ES_MULTILINE as u32 | ES_AUTOVSCROLL as u32 | WS_VSCROLL.0 | ES_WANTRETURN as u32
        } else {
            ES_AUTOHSCROLL as u32
        };
        let child = self.child(id, w!("EDIT"), initial, style | WS_BORDER.0)?;
        unsafe {
            if !SetWindowSubclass(child, Some(edit_proc), 1, 0).as_bool() {
                return Err(INIT_ERROR);
            }
            SendMessageW(
                child,
                EM_SETLIMITTEXT,
                WPARAM(if multi { 32767 } else { 160 }),
                LPARAM(0),
            );
        }
        self.edits.push(child);
        Ok(child)
    }

    pub fn value(&self, child: HWND) -> String {
        control_text(child)
    }
    pub fn focus(&self, child: HWND) {
        unsafe {
            let _ = SetFocus(child);
        }
    }
    pub fn label(&self, child: HWND, label: &str) {
        unsafe {
            let _ = SetWindowTextW(child, PCWSTR(wide(label).as_ptr()));
        }
    }

    pub fn select(&self, child: HWND, on: bool, swatch: Option<COLORREF>) {
        unsafe {
            if let Some(c) = swatch {
                let _ = SetPropW(child, SWATCH, HANDLE((c.0 as usize + 2) as _));
            } else if on {
                let _ = SetPropW(child, SWATCH, HANDLE(1usize as _));
            } else {
                let _ = RemovePropW(child, SWATCH);
            }
            let _ = InvalidateRect(child, None, false);
        }
    }

    pub fn place(&self, child: HWND, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            let _ = SetWindowPos(
                child,
                None,
                x,
                y,
                w.max(1),
                h.max(1),
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
    }

    /// Uniform native button cells wrap on smaller or high-DPI monitors.
    pub fn row(&self, cells: &[HWND], top: i32, preferred: i32) -> i32 {
        let gap = self.px(5);
        let margin = self.px(10);
        let height = self.px(31);
        let usable = self.client().w as i32 - 2 * margin;
        let cols = ((usable + gap) / (self.px(preferred) + gap))
            .max(1)
            .min(cells.len() as i32);
        if cols == 0 {
            return top;
        }
        let width = ((usable + gap) / cols - gap).max(1);
        for (i, &cell) in cells.iter().enumerate() {
            let i = i as i32;
            self.place(
                cell,
                margin + (i % cols) * (width + gap),
                top + (i / cols) * (height + gap),
                width,
                height,
            );
        }
        top + ((cells.len() as i32 + cols - 1) / cols) * (height + gap)
    }

    pub fn timer(&self, ms: u32) {
        unsafe {
            if ms == 0 {
                let _ = KillTimer(self.h, 1);
            } else {
                SetTimer(self.h, 1, ms, None);
            }
        }
    }

    pub fn repaint(&self) {
        unsafe {
            let _ = InvalidateRect(self.h, None, false);
        }
    }

    pub fn draw(&self, mut paint: impl FnMut(HDC, Area)) {
        unsafe {
            let client = self.client();
            let dc = GetDC(self.h);
            if dc.is_invalid() {
                return;
            }
            let mut buffer = self.buffer.borrow_mut();
            if buffer.as_ref().is_none_or(|s| (s.w, s.h) != (client.w, client.h)) {
                *buffer = gfx::Surface::new(client.w, client.h);
            }
            if let Some(buf) = buffer.as_ref() {
                let device = buf.dc();
                let old = SelectObject(device, self.font);
                fill(device, client, BACK);
                paint(device, client);
                SelectObject(device, old);
                let _ = BitBlt(dc, 0, 0, client.w as i32, client.h as i32, device, 0, 0, SRCCOPY);
            }
            ReleaseDC(self.h, dc);
        }
    }

    /// No timer runs in a static editor/pinned image. A close notification from
    /// WinDock wakes GetMessageW even while the tool is waiting for input.
    pub fn next(&mut self, life: &Life) -> Event {
        self.next_group(life, &mut [])
    }

    pub fn next_group(&mut self, life: &Life, others: &mut [Window]) -> Event {
        loop {
            if life.stopping.load(Ordering::Acquire) {
                return Event::Close;
            }
            let queued = INPUT.with(|q| q.borrow_mut().pop_front());
            if let Some((hwnd, ev)) = queued {
                if hwnd != self.h {
                    let Some(another) = others.iter_mut().find(|w| w.h == hwnd) else {
                        continue;
                    };
                    if matches!(ev, Event::Resize) {
                        another.update_scale();
                    }
                } else if matches!(ev, Event::Resize) {
                    self.update_scale();
                }
                return ev;
            }
            unsafe {
                let mut msg = MSG::default();
                if GetMessageW(&mut msg, None, 0, 0).0 <= 0 || msg.message == STOP_UI {
                    return Event::Close;
                }
                if msg.message == SHOW_UI && msg.hwnd.is_invalid() && !life.stopping.load(Ordering::Acquire) {
                    let _ = SetWindowPos(
                        self.h,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                    let _ = ShowWindow(self.h, SW_RESTORE);
                    let _ = SetForegroundWindow(self.h);
                    continue;
                }
                if msg.message == WM_KEYDOWN {
                    let vk = msg.wParam.0 as u16;
                    let owner = others
                        .iter()
                        .find(|w| w.h == msg.hwnd || w.children.contains(&msg.hwnd))
                        .map_or(self.h, |w| w.h);
                    let focus = GetFocus();
                    if !focus.is_invalid() && focus == COMPOSING.get() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                        continue;
                    }
                    if vk == VK_TAB.0 {
                        let next = GetNextDlgTabItem(
                            owner,
                            if focus == owner { HWND::default() } else { focus },
                            GetKeyState(VK_SHIFT.0 as i32) < 0,
                        );
                        if let Ok(next) = next {
                            let _ = SetFocus(next);
                        }
                        continue;
                    }
                    if self.edits.contains(&focus) {
                        if vk == VK_ESCAPE.0 {
                            return Event::Key(vk, false);
                        }
                        if vk == VK_RETURN.0
                            && GetWindowLongPtrW(focus, GWL_STYLE) as u32 & ES_MULTILINE as u32 == 0
                        {
                            return Event::Click(1);
                        }
                    }
                    if !self.edits.contains(&focus)
                        && (vk == VK_ESCAPE.0
                            || vk == VK_RETURN.0
                            || GetKeyState(VK_CONTROL.0 as i32) < 0
                            || msg.hwnd == self.h)
                    {
                        if vk == VK_RETURN.0 && msg.hwnd != owner {
                            SendMessageW(msg.hwnd, BM_CLICK, WPARAM(0), LPARAM(0));
                            continue;
                        }
                        return Event::Key(vk, GetKeyState(VK_CONTROL.0 as i32) < 0);
                    }
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            for &c in &self.children {
                let _ = RemovePropW(c, SWATCH);
            }
            let _ = DestroyWindow(self.h);
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font);
            }
        }
        INPUT.with(|q| q.borrow_mut().retain(|(h, _)| *h != self.h));
    }
}
