//! Menu bar extras (port of Flyout.cs): a dark rounded panel that drops from a menu bar item, takes focus while
//! open (so the Wi-Fi password field gets keys) and closes on Esc or when anything else is clicked.
//!
//! The panels draw themselves immediate-mode: every redraw a `Content` paints into a `Ui` and names the
//! clickable spots it drew, so hit-testing always matches what is on screen.

use tiny_skia::{Color, FillRule, LineCap, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::gfx::{self, Font, Surface};
use crate::island::theme::{Material, PanelStyle};
use crate::{push, Ev};
pub(crate) mod island_fx;

pub const MARGIN: f32 = 13.0; // shadow room around the panel
const PANEL_FILL: (u8, u8, u8, u8) = (0x1C, 0x1C, 0x1F, 0xF2);
pub const ACCENT: (u8, u8, u8) = (0x0A, 0x84, 0xFF);
pub const ACCENT4: (u8, u8, u8, u8) = (0x0A, 0x84, 0xFF, 0xFF);
const WM_MOUSELEAVE: u32 = 0x02A3;
pub const WM_FLY_DATA: u32 = WM_APP + 30;
const TIMER_TICK: usize = 1;
const TIMER_TRAY_MENU: usize = 0x55ae;
const TIMER_EXIT:usize=0x55ad;

#[derive(Clone,Copy)]
struct Exit {
    hwnd:HWND,
    kind:crate::menubar::Extra,
    began:std::time::Instant,
    opacity:f32,
}
thread_local! {
    static EXIT:std::cell::Cell<Option<Exit>>=const {std::cell::Cell::new(None)};
}

fn remaining(e:Exit)->f32 {
    1.-gfx::reveal(e.began.elapsed().as_secs_f32()*1000./PANEL_OUT_MS as f32)
}

fn resume_time(alpha:f32)->f32 {
    let (mut lo,mut hi)=(0.,1.);
    for _ in 0..14 {
        let mid=(lo+hi)*0.5;
        if gfx::reveal(mid)<alpha {lo=mid;} else {hi=mid;}
    }
    lo*PANEL_IN_MS
}

#[test]
fn interrupted_reveal_preserves_opacity() {
    for step in 0..=100 {
        let alpha=step as f32/100.;
        assert!((gfx::reveal(resume_time(alpha)/PANEL_IN_MS)-alpha).abs()<0.001);
    }
}

// Remove the retiring window before capturing glass for its successor.
// Never retain a bitmap, worker or delayed HWND post across panel switches.
pub(crate) fn finish_exit(next:Option<crate::menubar::Extra>)->f32 {
    let Some(e)=EXIT.take() else {return 0.};
    let resume=if Some(e.kind)==next && !e.kind.centred() {
        resume_time(e.opacity*remaining(e))
    } else {0.};
    unsafe {
        let _=KillTimer(e.hwnd,TIMER_EXIT);
        let _=DestroyWindow(e.hwnd);
    }
    resume
}

/// 淡出中的面板已从 App 移出，仍需由主循环按屏幕刷新推进，结束后立即休眠。
pub(crate) fn exiting() -> bool {
    EXIT.get().is_some()
}

/// 关闭中的窗口仍归属原显示器，按其刷新机会合成淡出。
pub(crate) fn exit_window() -> Option<HWND> {
    EXIT.get().map(|exit| exit.hwnd)
}

pub(crate) fn exit_frame() {
    if let Some(exit) = EXIT.get() {
        fade_tick(exit.hwnd);
    }
}

fn fade_tick(h:HWND) {
    let Some(e)=EXIT.get().filter(|e|e.hwnd==h) else {return};
    let opacity=remaining(e);
    if opacity<=0. || !motion() {finish_exit(None);}
    else {gfx::set_alpha(h,(opacity*255.).round() as u8);}
}
/// how long a full-screen panel takes to zoom and fade in
const STAGE_IN_MS: f32 = 240.0;
/// a panel under the menu bar: fade and grow in, fade out
const PANEL_IN_MS: f32 = 170.0;
const PANEL_OUT_MS: u64 = 140;
/// a glass window (the Apps window): springs up from 90% as it fades in
const GLASS_IN_MS: f32 = 260.0;
/// the glass window's corners
pub(crate) const GLASS_R: f32 = 26.0;

/// false while Reduce motion is on: panels appear and go at once.
static MOTION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_motion(on: bool) {
    MOTION.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn motion() -> bool {
    MOTION.load(std::sync::atomic::Ordering::Relaxed)
}

/// The blurred, dimmed wallpaper behind full-screen panels, kept for the next open (screen px).
static BACKDROP: std::sync::Mutex<Option<std::sync::Arc<Pixmap>>> = std::sync::Mutex::new(None);

// Keep the exact pre-blurred source rather than a full monitor of pixels when closed.
static SEED: std::sync::Mutex<Option<std::sync::Arc<Pixmap>>> = std::sync::Mutex::new(None);
fn blurred_seed(w:u32,h:u32)->Option<std::sync::Arc<Pixmap>>{
    let mut cache=SEED.lock().ok()?;
    if let Some(s)=cache.as_ref().filter(|s|s.width()==w && s.height()==h){return Some(s.clone());}
    let mut small=gfx::wallpaper(w,h)?;
    gfx::blur(&mut small,9.);
    let small=std::sync::Arc::new(small);
    *cache=Some(small.clone());
    Some(small)
}
thread_local! {
    static LAST_COMPACT: std::cell::Cell<Option<std::time::Instant>> = const {std::cell::Cell::new(None)};
    static PANEL_CLOSED: std::cell::Cell<Option<std::time::Instant>> = const {std::cell::Cell::new(None)};
}
pub fn release_closed_panels(){
    PANEL_CLOSED.with(|last| {
        if last.get().is_some_and(|t|t.elapsed().as_secs()>=2) {
            last.set(None);
            gfx::release_idle_caches();
            crate::dock::release_unused_icons();
            crate::launchpad::trim_icons();
            LAST_COMPACT.with(|stamp| {
                if stamp.get().is_none_or(|t|t.elapsed().as_secs()>=30) {
                    stamp.set(Some(std::time::Instant::now()));
                    let _=crate::genie::release_free_heap();
                }
            });
        }
    });
    if let Ok(mut cache)=BACKDROP.try_lock(){cache.take();}
    SCALED.with(|m| *m.borrow_mut() = ScaledImages::default());
}
pub fn forget_backdrop() {
    *BACKDROP.lock().unwrap() = None;
    *SEED.lock().unwrap() = None;
}

/// Build the backdrop on a worker (decoding and blurring the wallpaper takes ~150 ms) so the Launchpad's first frame doesn't wait.
pub fn warm_backdrop() {
    std::thread::spawn(|| unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        if sw > 0 && sh > 0 {
            let _ = blurred_seed((sw as u32/8).max(8)+16,(sh as u32/8).max(8)+16);
        }
    });
}

/// The wallpaper at `w` x `h`, heavily blurred and dimmed like the macOS Launchpad background.
fn stage_backdrop(w: u32, h: u32) -> std::sync::Arc<Pixmap> {
    let mut cache = BACKDROP.lock().unwrap();
    if let Some(b) = cache.as_ref().filter(|b| b.width() == w && b.height() == h) {
        return b.clone();
    }
    let mut pm = Pixmap::new(w, h).unwrap();
    pm.fill(Color::from_rgba8(0x1E, 0x22, 0x30, 0xFF));
    // blur a small copy and stretch it: smooth, and cheap enough to do on open
    let (bw, bh) = ((w / 8).max(8), (h / 8).max(8));
    // blurred with a margin that is cut off after, so the edges don't fade into the dark outside
    const M: u32 = 8;
    if let Some(small) = blurred_seed(bw + 2 * M, bh + 2 * M) {
        let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
        let (kx, ky) = (w as f32 / bw as f32, h as f32 / bh as f32);
        let tf = Transform::from_row(kx, 0.0, 0.0, ky, -(M as f32) * kx, -(M as f32) * ky);
        pm.draw_pixmap(0, 0, small.as_ref().as_ref(), &paint, tf, None);
    }
    let mut veil = Paint::default();
    veil.set_color(Color::from_rgba8(0, 0, 0, 0x5A));
    pm.fill_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, w as f32, h as f32).unwrap(), &veil, Transform::identity(), None);
    let b = std::sync::Arc::new(pm);
    *cache = Some(b.clone());
    b
}

/// Straight (r, g, b, a) to the BGRA layout our surfaces use.
pub fn rgba(c: (u8, u8, u8, u8)) -> Color {
    Color::from_rgba8(c.2, c.1, c.0, c.3)
}

pub fn white(a: u8) -> (u8, u8, u8, u8) {
    (255, 255, 255, a)
}

pub enum FlyEv {
    AppDrop(i32,i32,String),
    CancelPointer,
    Glass,
    Move(i32, i32),
    Leave,
    Down(i32, i32),
    Up(i32, i32),
    RightUp(i32, i32),
    Wheel(i32),
    /// horizontal wheel: a sideways two-finger swipe on a touchpad (positive = towards the right)
    HWheel(i32),
    Char(char),
    Key(u32),
    Deactivated,
    MenuEscape,
    MenuOutside,
    TrayCheck,
    Restored,
    Tick,
    Data,
}

/// What a panel asks for after an input.
pub enum Cmd {
    TrayMenu(u32),
    None,
    Close,
    /// close and open this target (ms-settings: page, app)
    Launch(String),
    /// Control Center's Wi-Fi row: swap to the Wi-Fi flyout
    OpenWifi,
    Notices,
    Overview,
    Stage,
    /// close and keep this app in the dock
    Pin(String),
    Manage(String, usize),
    /// close and put this text on the clipboard (Spotlight's sums)
    Copy(String),
    /// window panels only (traffic lights): minimize, and fill the screen / back
    Minimize,
    Zoom,
    /// close and open MacDock's Settings
    Settings,
}

type ImageKey = (usize, u64, u32, u32);

/// 一页 35 张 165px 图标已超过 3 MiB。按最近使用顺序逐张淘汰，避免换页时反复清空整页。
#[derive(Default)]
struct ScaledImages {
    entries: std::collections::HashMap<ImageKey, (u64, std::rc::Rc<Pixmap>)>,
    clock: u64,
    bytes: usize,
}

impl ScaledImages {
    // 两页 208px 图标约 11.6 MiB。面板全部关闭后由 release_closed_panels 释放。
    const MAX_BYTES: usize = 12 * 1024 * 1024;
    const MAX_ITEMS: usize = 200;

    fn get(&mut self, key: &ImageKey) -> Option<std::rc::Rc<Pixmap>> {
        let (age, image) = self.entries.get_mut(key)?;
        self.clock += 1;
        *age = self.clock;
        Some(image.clone())
    }

    fn insert(&mut self, key: ImageKey, image: std::rc::Rc<Pixmap>) {
        let bytes = image.data().len();
        if bytes > 512 * 1024 { return; }
        while self.entries.len() >= Self::MAX_ITEMS || self.bytes + bytes > Self::MAX_BYTES {
            let Some(oldest) = self.entries.iter().min_by_key(|(_, (age, _))| *age).map(|(key, _)| *key) else { break };
            if let Some((_, old)) = self.entries.remove(&oldest) {
                self.bytes -= old.data().len();
            }
        }
        self.clock += 1;
        self.bytes += bytes;
        if let Some((_, old)) = self.entries.insert(key, (self.clock, image)) {
            self.bytes -= old.data().len();
        }
    }
}

thread_local! {
    static SCALED: std::cell::RefCell<ScaledImages> = Default::default();
}

fn scaled(img: &Pixmap, dw: u32, dh: u32) -> Option<std::rc::Rc<Pixmap>> {
    let d = img.data();
    // the address alone could be reused by another image after this one is dropped
    let mut sample = (img.width() as u64) << 32 | img.height() as u64;
    let step = (d.len() / 4 / 32).max(1) * 4;
    for i in (0..d.len().saturating_sub(3)).step_by(step) {
        sample = sample.rotate_left(7) ^ u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]) as u64;
    }
    let key = (d.as_ptr() as usize, sample, dw, dh);
    if let Some(p) = SCALED.with(|m| m.borrow_mut().get(&key)) {
        return Some(p);
    }
    let mut small = Pixmap::new(dw, dh)?;
    let tf = Transform::from_scale(dw as f32 / img.width() as f32, dh as f32 / img.height() as f32);
    let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
    small.draw_pixmap(0, 0, img.as_ref(), &paint, tf, None);
    let small = std::rc::Rc::new(small);
    SCALED.with(|m| m.borrow_mut().insert(key, small.clone()));
    Some(small)
}

#[test]
fn two_high_dpi_pages_fit_and_eviction_keeps_recent_icons() {
    let mut cache = ScaledImages::default();
    let icon = std::rc::Rc::new(Pixmap::new(208, 208).unwrap());
    let key = |i| (i, 1, 208, 208);
    for i in 0..70 { cache.insert(key(i), icon.clone()); }
    for i in 0..70 { assert!(cache.get(&key(i)).is_some()); }
    for i in 70..150 {
        assert!(cache.get(&key(0)).is_some());
        cache.insert(key(i), icon.clone());
        assert!(cache.bytes <= ScaledImages::MAX_BYTES);
    }
    assert!(cache.get(&key(1)).is_none());
    assert!(cache.get(&key(149)).is_some());
    assert_eq!(cache.bytes, cache.entries.len() * icon.data().len());
}

#[test]
fn cached_icons_match_bicubic_pixels_on_the_window_surface() {
    let mut icon = Pixmap::new(49, 49).unwrap();
    for (i, pixel) in icon.data_mut().chunks_exact_mut(4).enumerate() {
        let a = ((i % 223) + 32) as u8;
        pixel.copy_from_slice(&[a / 2, a / 3, a / 5, a]);
    }
    for side in [32, 96, 165, 208] {
        let first = scaled(&icon, side, side).unwrap();
        let cached = scaled(&icon, side, side).unwrap();
        assert!(std::rc::Rc::ptr_eq(&first, &cached));
        let mut expected = Pixmap::new(side, side).unwrap();
        let scale = side as f32 / 49.;
        let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
        expected.draw_pixmap(0, 0, icon.as_ref(), &paint, Transform::from_scale(scale, scale), None);
        assert!(cached.data() == expected.data(), "cached icon {side}");
        let mut surface = Surface::new(side, side).unwrap();
        surface.bytes().fill(0);
        let mut hits = Vec::new();
        let mut ui = Ui { pm: surface.pixmap(), s: 1., ox: 0., oy: 0., mouse: None, pressed: None,
            spots: &mut hits, w: side as f32, fs: 1., still: true };
        ui.image(&icon, 0., 0., side as f32, side as f32);
        assert!(surface.bytes() == expected.data(), "direct surface {side}");
        let mut backdrop = Pixmap::new(side + 12, side + 7).unwrap();
        backdrop.fill(Color::from_rgba8(131, 29, 48, 177));
        for (x,y) in [(0,0), (11,5), (35,9), (-2,-1)] {
            let mut reference = backdrop.clone();
            let mut target = backdrop.clone();
            reference.draw_pixmap(x,y,expected.as_ref(),&PixmapPaint::default(),Transform::identity(),None);
            let mut ui = Ui { pm: target.as_mut(), s: 1., ox: 0., oy: 0., mouse: None, pressed: None,
                spots: &mut hits, w: side as f32, fs: 1., still: true };
            ui.image(&icon, x as f32, y as f32, side as f32, side as f32);
            assert!(target.data() == reference.data(), "side={side}, x={x}, y={y}");
        }
    }
}

/// Drawing context, in DIPs relative to the panel's content box.
pub struct Ui<'a> {
    // 一份绘制接口同时借用离屏图层和分层窗口的 DIB，省掉整屏中间副本。
    pm: tiny_skia::PixmapMut<'a>,
    s: f32,
    ox: f32,
    oy: f32,
    mouse: Option<(f32, f32)>,
    pub pressed: Option<u32>,
    spots: &'a mut Vec<Spot>,
    pub w: f32, // content width
    /// scale for text: the same as `s`, except while the Launchpad zooms in (text keeps its size, only moves)
    fs: f32,
    /// nothing is moving: scaled images may be remembered and reused
    still: bool,
}

#[derive(Clone, Copy)]
pub struct Spot {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Ui<'_> {
    pub(crate) fn island_scale(&self) -> f32 { self.fs }
    pub(crate) fn island_viewport(&self) -> (f32,f32) { (-self.oy, self.pm.height() as f32/self.s-self.oy) }
    pub fn flow_offset(&mut self,dx:f32){ self.ox+=dx; }
    // One pointer in content coordinates lights adjacent surfaces, including across gaps.
    pub fn light(&mut self, rect:(f32,f32,f32,f32), r:f32, center:(f32,f32),
                 radius:f32, color:(u8,u8,u8,u8), rim:u8) {
        let tf=self.tf();
        gfx::glass_light(&mut self.pm,tf,rect,r,center,radius,color,rim);
    }

    fn panel_light(&mut self,px:f32,py:f32,h:f32) {
        if let Some(p)=self.mouse {
            self.light((-px+1.,-py+1.,self.w+2.*px-2.,h+2.*py-2.),GLASS_R-1.,p,122.,
                (188,219,255,if self.pressed.is_some(){39}else{25}),108);
        }
    }

    /// Shared inset material. One gradient and a physical-pixel rim, no
    /// backdrop capture or offscreen surface for individual controls.
    pub fn inset(&mut self,x:f32,y:f32,w:f32,h:f32,light:bool,hot:bool) {
        use tiny_skia::{GradientStop,LinearGradient,Point,SpreadMode};
        let r=(h*0.5).min(19.);
        let Some(p)=gfx::rrect(x,y,w,h,r) else{return};
        let (a,b)=match (light,hot) {
            (true,true)=>(192,121), (true,false)=>(149,74),
            (false,true)=>(65,33), (false,false)=>(38,14),
        };
        if let Some(shader)=LinearGradient::new(Point::from_xy(x,y),Point::from_xy(x+w*0.11,y+h),
            vec![GradientStop::new(0.,rgba(white(a))),GradientStop::new(1.,rgba((211,229,255,b)))],
            SpreadMode::Pad,Transform::identity()) {
            let tf=self.tf();
            self.pm.fill_path(&p,&Paint{shader,anti_alias:true,..Default::default()},FillRule::Winding,tf,None);
        }
        if let Some(p)=self.mouse {
            self.light((x,y,w,h),r,p,83.,(226,241,255,if self.pressed.is_some(){54}else{36}),174);
        }
        let stroke=1./self.s.max(1.);
        self.outline(x,y,w,h,(r-stroke*0.5).max(0.),stroke,white(if light{151}else if hot{82}else{43}));
    }

    pub fn symbol_button(&mut self,id:u32,cx:f32,cy:f32,glyph:char){
        let over=self.hit(id,cx-17.,cy-17.,34.,34.);
        self.inset(cx-16.,cy-16.,32.,32.,false,over);
        self.glyph(cx,cy,glyph,if self.pressed==Some(id){13.}else{15.},white(245));
    }
    fn tf(&self) -> Transform {
        Transform::from_row(self.s, 0.0, 0.0, self.s, self.ox * self.s, self.oy * self.s)
    }

    // Only a card being swiped needs its own clipped layer.
    pub fn swipe_card(&mut self,y:f32,h:f32,dx:f32,paint:impl FnOnce(&mut Ui)){
        if dx<=0. {paint(self);return;}
        self.layer(0.,y,self.w,h,1.,1.,[0.;4],|ui|{ui.ox-=dx;paint(ui);});
    }

    /// Draw `f` into a layer clipped to (`x`, `y`, `w`, `h`), then put it down at `opacity`, scaled by `zoom`
    /// about its middle, its edges fading out over `fade` DIPs (top, bottom, left, right: a scroll view's soft
    /// edges). Spots outside the rect are dropped, and the mouse only counts inside it.
    #[allow(clippy::too_many_arguments)]
    pub fn layer(&mut self, x: f32, y: f32, w: f32, h: f32, opacity: f32, zoom: f32, fade: [f32; 4], f: impl FnOnce(&mut Ui)) {
        let s = self.s;
        let (dx0, dy0) = (((self.ox + x) * s).floor(), ((self.oy + y) * s).floor());
        let (dw, dh) = ((w * s).ceil() as u32 + 1, (h * s).ceil() as u32 + 1);
        let Some(mut pm) = Pixmap::new(dw, dh) else { return };
        let n0 = self.spots.len();
        let inside = |p: &(f32, f32)| p.0 >= x && p.0 < x + w && p.1 >= y && p.1 < y + h;
        {
            let mut ui = Ui {
                pm: pm.as_mut(), s, ox: self.ox - dx0 / s, oy: self.oy - dy0 / s, mouse: self.mouse.filter(inside),
                pressed: self.pressed, spots: &mut *self.spots, w: self.w, fs: self.fs, still: self.still,
            };
            f(&mut ui);
        }
        let added: Vec<Spot> = self.spots.drain(n0..).collect();
        for sp in added {
            let (l, t, r, b) = (sp.x.max(x), sp.y.max(y), (sp.x + sp.w).min(x + w), (sp.y + sp.h).min(y + h));
            if r > l && b > t {
                self.spots.push(Spot { id: sp.id, x: l, y: t, w: r - l, h: b - t });
            }
        }
        if opacity <= 0.0 {
            return;
        }
        // soft edges: scale whole rows and columns down (the data is premultiplied, so all four bytes)
        let smooth = |v: f32| v * v * (3.0 - 2.0 * v);
        let (fw, fh) = (dw as usize, dh as usize);
        let data = pm.data_mut();
        for (k, &f) in fade.iter().enumerate() {
            let n = (f * s).ceil() as usize;
            if n == 0 {
                continue;
            }
            for i in 0..n.min(if k < 2 { fh } else { fw }) {
                let a = smooth((i as f32 + 0.5) / n as f32);
                let m = (a * 256.0) as u32;
                if k < 2 {
                    let row = if k == 0 { i } else { fh - 1 - i };
                    for b in &mut data[row * fw * 4..(row + 1) * fw * 4] {
                        *b = ((*b as u32 * m) >> 8) as u8;
                    }
                } else {
                    let col = if k == 2 { i } else { fw - 1 - i };
                    for row in 0..fh {
                        let o = (row * fw + col) * 4;
                        for b in &mut data[o..o + 4] {
                            *b = ((*b as u32 * m) >> 8) as u8;
                        }
                    }
                }
            }
        }
        let quality = if (zoom - 1.0).abs() > 0.0005 { tiny_skia::FilterQuality::Bilinear } else { tiny_skia::FilterQuality::Nearest };
        let paint = PixmapPaint { opacity: opacity.min(1.0), quality, ..Default::default() };
        let (cx, cy) = (dw as f32 / 2.0, dh as f32 / 2.0);
        let tf = Transform::from_row(zoom, 0.0, 0.0, zoom, dx0 + cx - cx * zoom, dy0 + cy - cy * zoom);
        self.pm.draw_pixmap(0, 0, pm.as_ref(), &paint, tf, None);
    }

    /// Island transitions do not zoom the foreground. Use the panel's own blank storage at the
    /// current dimensions, including the extra edge pixel used by layer(). Nested rows have a
    /// separate buffer. Only allocations are reused, never the previous contents.
    pub(crate) fn island_layer(
        &mut self,
        blank: &mut Vec<u8>,
        limit: usize,
        clip: (f32, f32, f32, f32),
        opacity: f32,
        draw: impl FnOnce(&mut Ui) -> Option<(f32, f32)>,
    ) {
        let (x, y, w, h) = clip;
        let s = self.s;
        let (left, top) = (((self.ox + x) * s).floor(), ((self.oy + y) * s).floor());
        let (dw, dh) = (((w * s).ceil() as u32).saturating_add(1), ((h * s).ceil() as u32).saturating_add(1));
        let Some(len) = (dw as usize).checked_mul(dh as usize).and_then(|n| n.checked_mul(4)) else {
            return;
        };
        let mut oversized = Vec::new();
        let storage = if len <= limit { blank } else { &mut oversized };
        if storage.len() < len {
            // The moving edge changes the height almost every tick. Grow geometrically up to
            // the retention limit, then allocate large one-off frames without retaining them.
            let needed = len.checked_next_power_of_two().unwrap_or(len).min(limit).max(len);
            if storage.try_reserve_exact(needed - storage.len()).is_err() {
                return;
            }
            storage.resize(len, 0);
        }
        let pixels = &mut storage[..len];
        let Some(pm) = tiny_skia::PixmapMut::from_bytes(pixels, dw, dh) else { return };
        let first = self.spots.len();
        let inside = |p: &(f32, f32)| p.0 >= x && p.0 < x + w && p.1 >= y && p.1 < y + h;
        let split = draw(&mut Ui {
            pm, s, ox: self.ox - left / s, oy: self.oy - top / s, mouse: self.mouse.filter(inside),
            pressed: self.pressed, spots: &mut *self.spots, w: self.w, fs: self.fs, still: self.still,
        });

        // Compact only the newly added hits, in place and in their original z order.
        let mut write = first;
        for i in first..self.spots.len() {
            let hit = self.spots[i];
            let (l, t) = (hit.x.max(x), hit.y.max(y));
            let (r, b) = ((hit.x + hit.w).min(x + w), (hit.y + hit.h).min(y + h));
            if r > l && b > t {
                self.spots[write] = Spot { id: hit.id, x: l, y: t, w: r - l, h: b - t };
                write += 1;
            }
        }
        self.spots.truncate(write);
        // The callback can request a separate reveal above a *fixed* gap between controls.
        // Draw two non-overlapping views of the same pixels. Never sweep through a label or cover.
        let (cut, gain) = split.map_or((0, 1.), |(end, gain)| {
            let row = (((self.oy + end) * s - top).round() as u32).min(dh);
            (row, gain.clamp(0., 1.))
        });
        for (first, rows, alpha) in [(0, cut, opacity * gain), (cut, dh - cut, opacity)] {
            if rows == 0 || alpha <= 0. { continue; }
            let start = first as usize * dw as usize * 4;
            let end = start + rows as usize * dw as usize * 4;
            if let Some(src) = tiny_skia::PixmapRef::from_bytes(&pixels[start..end], dw, rows) {
                let paint = PixmapPaint {
                    opacity: alpha.min(1.), quality: tiny_skia::FilterQuality::Nearest, ..Default::default()
                };
                let tf = Transform::from_translate(left, top + first as f32);
                self.pm.draw_pixmap(0, 0, src, &paint, tf, None);
            }
        }
        pixels.fill(0);
    }

    pub fn pointer(&self)->Option<(f32,f32)>{self.mouse}
    pub(crate) fn intersects_y(&self,y:f32,h:f32)->bool{
        y+self.oy+h>0. && (y+self.oy)*self.s<self.pm.height() as f32
    }

    /// Name a clickable spot; returns whether the mouse is over it.
    pub fn hit(&mut self, id: u32, x: f32, y: f32, w: f32, h: f32) -> bool {
        self.spots.push(Spot { id, x, y, w, h });
        self.mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h)
    }

    pub fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: (u8, u8, u8, u8)) {
        if c.3 == 0 || w <= 0.0 || h <= 0.0 {
            return;
        }
        if let Some(p) = gfx::rrect(x, y, w, h, r) {
            let mut paint = Paint::default();
            paint.set_color(rgba(c));
            paint.anti_alias = true;
            let tf = self.tf();
            self.pm.fill_path(&p, &paint, FillRule::Winding, tf, None);
        }
    }

    pub fn gradient(&mut self, path:&tiny_skia::Path, from:(f32,f32), to:(f32,f32),
                    colors:&[(f32,(u8,u8,u8,u8))]){
        use tiny_skia::{GradientStop,LinearGradient,Point,SpreadMode};
        let stops=colors.iter().map(|&(v,c)|GradientStop::new(v,rgba(c))).collect();
        if let Some(shader)=LinearGradient::new(Point::from_xy(from.0,from.1),Point::from_xy(to.0,to.1),
            stops,SpreadMode::Pad,Transform::identity()){
            let tf=self.tf();
            self.pm.fill_path(path,&Paint{shader,anti_alias:true,..Default::default()},FillRule::Winding,tf,None);
        }
    }

    pub fn outline(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, c: (u8, u8, u8, u8)) {
        if let Some(p) = gfx::rrect(x + width / 2.0, y + width / 2.0, w - width, h - width, r) {
            let mut paint = Paint::default();
            paint.set_color(rgba(c));
            paint.anti_alias = true;
            let tf = self.tf();
            self.pm.stroke_path(&p, &paint, &Stroke { width, ..Default::default() }, tf, None);
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, c: (u8, u8, u8, u8)) {
        if let Some(p) = PathBuilder::from_circle(cx, cy, r) {
            let mut paint = Paint::default();
            paint.set_color(rgba(c));
            paint.anti_alias = true;
            let tf = self.tf();
            self.pm.fill_path(&p, &paint, FillRule::Winding, tf, None);
        }
    }

    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: (u8, u8, u8, u8)) {
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y0);
        pb.line_to(x1, y1);
        if let Some(p) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(rgba(c));
            paint.anti_alias = true;
            let tf = self.tf();
            self.pm.stroke_path(&p, &paint, &Stroke { width, line_cap: LineCap::Round, ..Default::default() }, tf, None);
        }
    }

    fn font(&self, size: f32, weight: i32, icons: bool) -> Font {
        Font { face: if icons { gfx::ICONS } else { gfx::ui_face() }, px: (size * self.fs).round() as i32, weight }
    }

    pub fn text_w(&self, s: &str, size: f32, weight: i32) -> f32 {
        gfx::measure(s, self.font(size, weight, false)).0 as f32 / self.fs
    }

    /// 用实际字体测宽并按字符边界拆行，完整保留命令参数中的空白。
    pub(crate) fn exact_lines(&self,text:&str,width:f32)->Vec<String>{
        let mut output=Vec::new();
        let font=Font{face:"Consolas",px:(13.*self.fs).round() as i32,weight:400};
        for line in text.split('\n'){
            if line.is_empty(){output.push(String::new());continue}
            let ends=std::iter::once(0).chain(line.char_indices().map(|(i,c)|i+c.len_utf8())).collect::<Vec<_>>();
            let mut start=0;
            while start+1<ends.len(){
                let limit=(start+128).min(ends.len()-1);
                let fit=ends[start+1..=limit].partition_point(|end|gfx::measure(&line[ends[start]..*end],font).0 as f32<=width*self.fs);
                let next=start+fit.max(1);
                output.push(line[ends[start]..ends[next]].to_string());
                start=next;
            }
        }
        output
    }

    pub(crate) fn code_line(&mut self,x:f32,y:f32,line:&str,ink:(u8,u8,u8,u8)){
        let font=Font{face:"Consolas",px:(13.*self.fs).round() as i32,weight:400};
        self.draw_text(x,y,line,font,ink);
    }

    /// Text with its line box's top at y; returns its width. `max_w` > 0 cuts it with an ellipsis.
    pub fn text(&mut self, x: f32, y: f32, s: &str, size: f32, weight: i32, c: (u8, u8, u8, u8), max_w: f32) -> f32 {
        let f = self.font(size, weight, false);
        let mut s = s.to_string();
        if max_w > 0.0 && gfx::measure(&s, f).0 as f32 / self.fs > max_w {
            while !s.is_empty() && gfx::measure(&format!("{s}…"), f).0 as f32 / self.fs > max_w {
                s.pop();
            }
            s.push('…');
        }
        self.draw_text(x, y, &s, f, c)
    }

    /// Rasterize small app labels at double resolution, then average each 2x2 block.
    pub fn app_label(&mut self, cx: f32, y: f32, label: &str, size: f32, color: (u8, u8, u8, u8), max_w: f32) {
        self.smooth_label(label, size, 400, color, Some(max_w), |w, _| (cx - w / 2.0, y));
    }

    pub fn smooth_label_width(&self, label: &str, size: f32) -> f32 {
        gfx::measure(label, self.font(size * 2.0, 400, false)).0 as f32 / (2.0 * self.s)
    }

    pub fn smooth_label_mid(&mut self, x: f32, cy: f32, label: &str, size: f32, color: (u8, u8, u8, u8), max_w: Option<f32>) -> f32 {
        self.smooth_label(label, size, 400, color, max_w, |_, h| (x, cy - h / 2.0))
    }

    pub fn heading(&mut self, x:f32, cy:f32, label:&str, size:f32, max_w:Option<f32>) -> f32 {
        self.smooth_label(label,size,600,white(252),max_w,|_,h|(x,cy-h/2.))
    }

    fn smooth_label(&mut self, label: &str, size: f32, weight:i32, color: (u8, u8, u8, u8), max_w: Option<f32>, position: impl FnOnce(f32, f32) -> (f32, f32)) -> f32 {
        let font = self.font(size * 2.0, weight, false);
        let mut text = std::borrow::Cow::Borrowed(label);
        if let Some(max_w) = max_w {
            let limit = (max_w * self.s * 2.0) as i32;
            if gfx::measure(label, font).0 > limit {
                if gfx::measure("…", font).0 > limit { return 0.0; }
                let shortened = text.to_mut();
                while shortened.pop().is_some() {
                    shortened.push('…');
                    if gfx::measure(shortened, font).0 <= limit { break; }
                    shortened.pop();
                }
            }
        }
        let Some(img) = gfx::panel_text(&text,font,(color.0,color.1,color.2)) else {return 0.};
        let width=gfx::measure(&text,font).0 as f32/(2.*self.s);
        let (x,y)=position(width,img.height() as f32/self.s);
        let px=((self.ox+x)*self.s).round() as i32;
        let py=((self.oy+y)*self.s).round() as i32;
        let paint=PixmapPaint{opacity:color.3 as f32/255.,..Default::default()};
        self.pm.draw_pixmap(px,py,img.as_ref(),&paint,Transform::identity(),None);
        width
    }

    /// Text vertically centred on cy.
    pub fn text_mid(&mut self, x: f32, cy: f32, s: &str, size: f32, weight: i32, c: (u8, u8, u8, u8), max_w: f32) -> f32 {
        let h = gfx::measure("Ag", self.font(size, weight, false)).1 as f32 / self.fs;
        self.text(x, cy - h / 2.0, s, size, weight, c, max_w)
    }

    /// Vector coordinates are in the same DIPs as the rest of the panel.
    pub fn mark(&mut self,path:tiny_skia::PathBuilder,c:(u8,u8,u8,u8),width:f32){
        if let Some(p)=path.finish(){
            let mut ink=Paint::default();
            ink.anti_alias=true;
            ink.set_color(rgba(c));
            let tf=self.tf();
            if width>0. {
                self.pm.stroke_path(&p,&ink,&Stroke{width,line_cap:LineCap::Round,line_join:tiny_skia::LineJoin::Round,..Default::default()},tf,None);
            } else {self.pm.fill_path(&p,&ink,FillRule::Winding,tf,None);}
        }
    }

    /// A Segoe Fluent Icons glyph centred on (cx, cy).
    /// 控制中心和灵动岛共用相同的上一曲、播放/暂停、下一曲符号与命中顺序。
    pub(crate) fn media_symbol(&mut self, x:f32, y:f32, index:usize, playing:bool, ink:(u8,u8,u8,u8)) {
        if index==1 && playing {
            for dx in [-6.,1.5] {self.fill(x+dx,y-7.,4.5,14.,1.3,ink);}
            return
        }
        let dir=if index==0 {-1.}else{1.};
        let size=if index==1 {7.5}else{5.4};
        let mut p=PathBuilder::new();
        p.move_to(x-dir*size*0.72,y-size);
        p.line_to(x+dir*size*0.93,y);
        p.line_to(x-dir*size*0.72,y+size);
        p.close();
        self.mark(p,(ink.0,ink.1,ink.2,ink.3.min(249)),0.);
        if index!=1 {
            self.line(x+dir*5.6,y-4.8,x+dir*5.6,y+4.8,2.,(ink.0,ink.1,ink.2,ink.3.min(246)));
        }
    }

    pub fn glyph(&mut self, cx: f32, cy: f32, g: char, size: f32, c: (u8, u8, u8, u8)) {
        let f = self.font(size, 400, true);
        let s = g.to_string();
        let (w, h) = gfx::measure(&s, f);
        self.draw_text(cx - w as f32 / self.fs / 2.0, cy - h as f32 / self.fs / 2.0, &s, f, c);
    }

    fn draw_text(&mut self, x: f32, y: f32, s: &str, f: Font, c: (u8, u8, u8, u8)) -> f32 {
        let Some(t) = gfx::text_ex(s, f, (c.0, c.1, c.2)) else { return 0.0 };
        let w = (t.width() as f32 - 2.0) / self.fs;
        let paint = PixmapPaint { opacity: c.3 as f32 / 255.0, ..Default::default() };
        let px = ((self.ox + x) * self.s).round() as i32;
        let py = ((self.oy + y) * self.s).round() as i32;
        if c.3 == 255 && px >= 0 && py >= 0 {
            gfx::blit_over(&mut self.pm, &t, px, py);
        } else {
            self.pm.draw_pixmap(px, py, t.as_ref(), &paint, Transform::identity(), None);
        }
        w
    }

    /// An image (premultiplied BGRA) scaled into the box.
    pub fn image(&mut self, img: &Pixmap, x: f32, y: f32, w: f32, h: f32) {
        let (dw, dh) = ((w * self.s).round() as u32, (h * self.s).round() as u32);
        if self.still && dw > 0 && dh > 0 && dw <= 512 && dh <= 512 {
            if let Some(small) = scaled(img, dw, dh) {
                let px = ((self.ox + x) * self.s).round() as i32;
                let py = ((self.oy + y) * self.s).round() as i32;
                // 页内平移只合成已经按目标 DPI 采样的像素。负原点仍沿用原有边缘延展规则。
                if px >= 0 && py >= 0 {
                    gfx::blit_over(&mut self.pm, &small, px, py);
                } else {
                    self.pm.draw_pixmap(px, py, (*small).as_ref(), &PixmapPaint::default(), Transform::identity(), None);
                }
                return;
            }
        }
        let sx = w * self.s / img.width() as f32;
        let sy = h * self.s / img.height() as f32;
        let tf = Transform::from_row(sx, 0.0, 0.0, sy, (self.ox + x) * self.s, (self.oy + y) * self.s);
        let quality = if self.still { tiny_skia::FilterQuality::Bicubic } else { tiny_skia::FilterQuality::Bilinear };
        let paint = PixmapPaint { quality, ..Default::default() };
        self.pm.draw_pixmap(0, 0, img.as_ref(), &paint, tf, None);
    }

    /// A row that lights up under the mouse (macOS menu bar extra item); returns whether it is hovered.
    pub fn row(&mut self, id: u32, x: f32, y: f32, w: f32, h: f32) -> bool {
        let hov = self.hit(id, x, y, w, h);
        if hov {
            self.fill(x, y, w, h, 8.0, white(0x1C));
        }
        hov
    }

    /// An image drawn into (x, y, w, h), clipped to the rounded box `clip` (x, y, w, h) with radius r.
    pub fn image_rounded(&mut self, img: &Pixmap, x: f32, y: f32, w: f32, h: f32, clip: (f32, f32, f32, f32), r: f32) {
        let s = self.s;
        let Some(mut mask) = tiny_skia::Mask::new(self.pm.width(), self.pm.height()) else { return };
        if let Some(p) = gfx::rrect((self.ox + clip.0) * s, (self.oy + clip.1) * s, clip.2 * s, clip.3 * s, r * s) {
            mask.fill_path(&p, FillRule::Winding, true, Transform::identity());
        }
        let sx = w * s / img.width() as f32;
        let sy = h * s / img.height() as f32;
        let tf = Transform::from_row(sx, 0.0, 0.0, sy, (self.ox + x) * s, (self.oy + y) * s);
        let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
        self.pm.draw_pixmap(0, 0, img.as_ref(), &paint, tf, Some(&mask));
    }

    /// Paint the source directly into the island's rounded destination. Match the moving album
    /// cover's sampling and source-over blending without a full-surface mask or cached screenshots.
    pub(crate) fn island_image_rounded(
        &mut self,
        image: &Pixmap,
        frame: (f32, f32, f32, f32),
        clip: (f32, f32, f32, f32),
        radius: f32,
        opacity: f32,
    ) {
        use tiny_skia::{FilterQuality, Pattern, SpreadMode};
        let (x, y, w, h) = frame;
        if opacity <= 0. || w <= 0. || h <= 0. || !self.intersects_y(clip.1, clip.3) {
            return;
        }
        let s = self.s;
        let Some(path) = gfx::rrect(
            (self.ox + clip.0) * s, (self.oy + clip.1) * s, clip.2 * s, clip.3 * s, radius * s,
        ) else { return };
        let transform = Transform::from_row(
            w * s / image.width() as f32, 0., 0., h * s / image.height() as f32,
            (self.ox + x) * s, (self.oy + y) * s,
        );
        let paint = Paint {
            shader: Pattern::new(image.as_ref(), SpreadMode::Pad, FilterQuality::Bicubic, opacity.min(1.), transform),
            anti_alias: true, ..Default::default()
        };
        self.pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    pub fn divider(&mut self, y: f32) {
        let w = self.w;
        self.fill(0.0, y, w, 1.0, 0.0, white(0x1A));
    }

    /// macOS switch, 36x20 at (x, y).
    pub fn switch(&mut self, id: u32, x: f32, y: f32, on: bool) {
        self.hit(id, x, y, 36.0, 20.0);
        let track = if on { (ACCENT.0, ACCENT.1, ACCENT.2, 255) } else { white(0x40) };
        self.fill(x, y, 36.0, 20.0, 10.0, track);
        let kx = if on { x + 36.0 - 18.0 } else { x + 2.0 };
        self.circle(kx + 8.0, y + 11.0, 8.0, (0, 0, 0, 0x30));
        self.circle(kx + 8.0, y + 10.0, 8.0, white(255));
    }

    /// Wi-Fi bars as a dot and two arcs, dimmed past `bars`.
    pub fn battery(&mut self, x: f32, y: f32, w: f32, h: f32, pct: u8, plugged: bool, charging: bool) {
        let s = self.s;
        crate::menubar::draw_battery_layer(&mut self.pm, (self.ox + x) * s, (self.oy + y) * s, w * s, h * s, pct, plugged, charging);
    }

    /// Height of one text line at this size.
    pub fn line_h(&self, size: f32, weight: i32) -> f32 {
        gfx::measure("Ag", self.font(size, weight, false)).1 as f32 / self.fs
    }

    pub fn wrapped_lines(&self, s: &str, size: f32, weight: i32, max_w: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut cur = String::new();
        for word in s.split_whitespace() {
            let next = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
            if self.text_w(&next, size, weight) <= max_w {
                cur = next;
                continue;
            }
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            // Chinese sentences can span several lines without a space.
            for ch in word.chars() {
                let prev = cur.len();
                cur.push(ch);
                if prev > 0 && self.text_w(&cur, size, weight) > max_w {
                    cur.truncate(prev);
                    lines.push(std::mem::take(&mut cur));
                    cur.push(ch);
                }
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        lines
    }

    /// Word-wrapped text; returns the height used.
    pub fn text_wrap(&mut self, x: f32, y: f32, s: &str, size: f32, weight: i32, c: (u8, u8, u8, u8), max_w: f32) -> f32 {
        let lh = self.line_h(size, weight);
        let lines = self.wrapped_lines(s, size, weight, max_w);
        for (i, l) in lines.iter().enumerate() {
            self.text(x, y + i as f32 * lh, l, size, weight, c, 0.0);
        }
        lines.len() as f32 * lh
    }

    pub fn wifi(&mut self, x: f32, y: f32, w: f32, h: f32, bars: u8, off: bool) {
        let s = self.s;
        crate::menubar::draw_wifi_layer(&mut self.pm, (self.ox + x) * s, (self.oy + y) * s, w * s, h * s, bars, off);
    }
}

/// One extra's body.
pub trait Content {
    /// 自动提醒与文件拖入不能打断原窗口输入。明确点击时由系统正常激活。
    fn no_activate(&self) -> bool { false }
    fn window_origin(&self)->Option<(i32,i32)>{None}
    fn focus_spot(&self) -> Option<u32> { None }
    fn focus_span(&self)->Option<(f32,f32)> {None}
    fn island_style(&self)->Option<PanelStyle> {None}
    fn island_hero(&self)->Option<crate::island::shared::Hero>{None}
    fn island_handoff(&mut self,_mask:crate::island::shared::Mask){}
    fn island_version(&self)->u64{0}
    fn island_anchor(&self,_scroll:f32)->Option<(u64,f32)>{None}
    fn island_y(&self,_key:u64)->Option<f32>{None}
    fn island_reflow(&self)->bool{false}
    /// 键盘重排后，测量得到焦点项的新位置。最终一帧也需要跟随。
    fn island_reorder_focus(&mut self)->Option<(f32,f32)>{None}
    fn island_body_opacity(&self)->f32{1.}
    fn island_cancel_input(&mut self){}
    #[cfg(test)]
    fn preview_island_tool(&mut self,_page:crate::island::api::Page,_scroll:f32)->bool{false}
    fn accessibility(&self,_hwnd:HWND,_spots:&[Spot],_origin:(i32,i32),_scale:f32,_clip:windows::Win32::Foundation::RECT){}
    fn accessible_action(&mut self,_id:u32,_focus:bool){}
    /// A fixed-height panel can skip the full scratch surface and measure pass.
    fn fixed_height(&self)->Option<f32>{None}
    fn panel_fill(&self)->(u8,u8,u8,u8){PANEL_FILL}
    fn quick_editor(&mut self,_:crate::dock::quick::editor::Editor){}
    fn app_drop(&mut self,_:u32,_:String){}
    fn editing_apps(&self)->bool{false}
    fn editing_number(&self) -> bool { false }
    fn sync_settings(&mut self,_:&crate::config::Config){}
    /// Window width in DIPs, the 13 px shadow margin on both sides included (as Flyout.cs).
    fn width(&self) -> f32;
    /// Panel padding (left/right, top/bottom).
    fn padding(&self) -> (f32, f32) {
        (14.0, 14.0)
    }
    /// Paint everything; return the content height.
    fn draw(&mut self, ui: &mut Ui) -> f32;
    /// Screen coordinates of the lower-left corner of the clicked control, for anchored menus.
    fn click_at(&mut self, id: u32, fx: f32, _owner: HWND, _anchor: (i32, i32)) -> Cmd {
        self.click(id, fx)
    }
    fn click(&mut self, _id: u32, _fx: f32) -> Cmd {
        Cmd::None
    }
    fn right_click(&mut self, _id: u32) -> Cmd {
        Cmd::None
    }
    /// A press started on this spot (sliders follow the mouse from here).
    fn press(&mut self, _id: u32, _fx: f32) {}
    fn drag(&mut self, _id: u32, _fx: f32) {}
    fn release(&mut self, _id: u32, _fx: f32) {}
    fn drop_on(&mut self, _from:u32, _to:u32) {}
    /// Mouse over a spot changed (the tray forwards it to the app).
    fn hover(&mut self, _id: Option<u32>) {}
    fn wheel(&mut self, _delta: i32) {}
    /// Redraw on every mouse move. A panel whose look under the mouse only changes when the spot under it
    /// changes says no, so moving across it costs nothing (Settings on a 1080p iGPU laptop, issue #7).
    fn redraw_on_move(&self) -> bool {
        true
    }
    fn hwheel(&mut self, _delta: i32) {}
    fn char(&mut self, _c: char) -> Cmd {
        Cmd::None
    }
    fn key(&mut self, _vk: u32) -> Cmd {
        Cmd::None
    }
    /// Timer period (0 = none) and what to do on it.
    fn period_ms(&self) -> u32 {
        0
    }
    fn tick(&mut self) {}
    /// 只推进过渡状态。设备查询和内容轮询仍由各自的计时器触发。
    fn animation_frame(&mut self) {}
    /// 即使用户选择很低的帧率，已开始的内容动画也应按时提交最后一帧。
    fn animation_deadline(&self) -> Option<std::time::Instant> { None }
    /// A worker posted WM_FLY_DATA: pick up its results.
    fn data(&mut self) {}
    /// Screen rects of spots, for apps that anchor their popups to a tray icon.
    fn placed(&mut self, _spots: &[Spot], _origin: (i32, i32), _dpi: f32) {}
    fn closing(&mut self) {}
    /// The window exists (workers post WM_FLY_DATA to it).
    fn opened(&mut self, _hwnd: isize) {}
    /// Window panels: a press here (not on a spot) drags the window, like a title bar.
    fn drag_area(&self, _x: f32, _y: f32) -> bool {
        false
    }
    /// Full-screen panels (Launchpad) say yes and get the screen size in DIPs; they draw over the blurred
    /// wallpaper with no panel, and a click on nothing closes them.
    fn stage(&mut self, _w: f32, _h: f32) -> bool {
        false
    }
    /// Something is moving (a page sliding): keep ticking at the frame rate.
    fn animating(&self) -> bool {
        false
    }
    /// false when Reduce motion is on: no zoom on open.
    fn motion(&self) -> bool {
        true
    }
    /// A floating Liquid Glass window (the Apps window) of this fixed content height in DIPs: centred on the
    /// screen over a lens of what is behind it, springing in when it opens.
    fn glass(&self) -> Option<f32> {
        None
    }
    fn centered_work_area(&self) -> Option<(windows::Win32::Foundation::RECT, f64)> {
        None
    }
    /// A glass window that grows downward as it fills (Spotlight): its top at this fraction of the screen
    /// height, and the tallest it gets. The window is that tall from the start; the glass follows the content.
    fn glass_top(&self) -> Option<(f32, f32)> {
        None
    }
    /// Esc: close, unless the panel has something to undo first (a search).
    fn escape(&mut self) -> Cmd {
        Cmd::Close
    }
}

/// 只移动超出视口的距离，避免重排时已可见的焦点在列表中跳动。
fn focused_scroll(scroll: f32, (y, height): (f32, f32), room: f32, overflow: f32) -> f32 {
    scroll.min(y).max(y + height - room).clamp(0., overflow)
}

#[test]
fn moving_a_focused_row_scrolls_only_past_the_viewport_edges() {
    // 高 34、间隔 3 的工具行在短视口中上下重排。
    let reveal = |scroll, y| focused_scroll(scroll, (y, 34.), 150., 74.);
    assert_eq!(reveal(0., 116.), 0.);
    assert_eq!(reveal(0., 130.), 14.);
    assert_eq!(reveal(14., 153.), 37.);
    assert_eq!(reveal(37., 116.), 37.);
    assert_eq!(reveal(74., 42.), 42.);
    assert_eq!(reveal(37., 205.), 74.);
}

fn settings_action_repeat(key: usize, flags: isize) -> bool {
    matches!(key, 13 | 27 | 32) && flags & (1 << 30) != 0
}

fn fullscreen_scale(sw: i32, sh: i32, width: f32, height: f32, dpi: f32) -> f32 {
    (sh.max(1) as f32 * 0.9 / height).min(sw.max(1) as f32 * 0.9 / width).min(1.6 * dpi)
}

#[test]
fn fullscreen_settings_fit_after_showing_all_animation_controls() {
    for (w, h, dpi) in [(1280, 720, 1.25), (1920, 1080, 1.75), (3120, 2080, 2.)] {
        let scale = fullscreen_scale(w, h, 742., 670., dpi);
        assert!(scale * 670. <= h as f32 * 0.9 + 0.001);
        assert!(scale * 742. <= w as f32 * 0.9 + 0.001);
        let top = (h as f32 / scale - 670.) / 2. + 14.;
        assert!(top > 0. && (top + 633.) * scale < h as f32);
    }
}

#[test]
fn settings_debounce_actions_but_repeat_digits_and_navigation() {
    for key in [13, 27, 32] {
        assert!(!settings_action_repeat(key, 1));
        assert!(settings_action_repeat(key, (1 << 30) | 1));
    }
    for key in [8, 37, 39, 48, 57] { assert!(!settings_action_repeat(key, 1 << 30)); }
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
    match msg {
        crate::island::api::WAKE => crate::island::send(crate::island::Event::Wake),
        WM_GETOBJECT=>if let Some(result)=crate::island::accessibility::get_object(h,wp,lp){return result},
        crate::island::accessibility::INVOKE|crate::island::accessibility::FOCUS=>{
            crate::island::send(crate::island::Event::Accessible(h.0 as isize,wp.0 as u32,msg==crate::island::accessibility::FOCUS));
            return LRESULT(0)
        }
        WM_CLOSE if !GetPropW(h,w!("MacDockIsland")).is_invalid()=>{
            push(Ev::Fly(h.0 as isize,FlyEv::MenuOutside));
            return LRESULT(0)
        }
        WM_MOUSEMOVE => push(Ev::Fly(h.0 as isize, FlyEv::Move(x, y))),
        WM_MOUSELEAVE => push(Ev::Fly(h.0 as isize, FlyEv::Leave)),
        WM_DROPFILES => {
            use windows::Win32::UI::Shell::{HDROP,DragFinish,DragQueryFileW,DragQueryPoint};
            let drop=HDROP(wp.0 as _);
            let mut pt=windows::Win32::Foundation::POINT::default();
            if DragQueryPoint(drop,&mut pt).as_bool() && DragQueryFileW(drop,u32::MAX,None)==1 {
                let n=DragQueryFileW(drop,0,None);
                if (1..32768).contains(&n) {
                    let mut buf=vec![0u16;n as usize+1];
                    if DragQueryFileW(drop,0,Some(&mut buf))==n {
                        if let Ok(path)=String::from_utf16(&buf[..n as usize]){
                            push(Ev::Fly(h.0 as isize,FlyEv::AppDrop(pt.x,pt.y,path)));
                        }
                    }
                }
            }
            DragFinish(drop);
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(h);
            push(Ev::Fly(h.0 as isize, FlyEv::Down(x, y)));
        }
        WM_LBUTTONUP => {
            push(Ev::Fly(h.0 as isize, FlyEv::Up(x, y)));
            // ReleaseCapture 同步触发 WM_CAPTURECHANGED，先入队 Up，避免把合法的松开当成取消。
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        }
        WM_CAPTURECHANGED|WM_CANCELMODE if !GetPropW(h,w!("MacDockIsland")).is_invalid()=>{
            push(Ev::Fly(h.0 as isize, FlyEv::CancelPointer));
        }
        WM_RBUTTONUP => push(Ev::Fly(h.0 as isize, FlyEv::RightUp(x, y))),
        WM_MOUSEWHEEL => push(Ev::Fly(h.0 as isize, FlyEv::Wheel(((wp.0 >> 16) & 0xFFFF) as i16 as i32))),
        WM_MOUSEHWHEEL => {
            push(Ev::Fly(h.0 as isize, FlyEv::HWheel(((wp.0 >> 16) & 0xFFFF) as i16 as i32)));
            return LRESULT(1); // handled, so the driver doesn't fall back to other messages
        }
        // 长按确认键不能反复保存，长按 Esc 只撤销当前编辑。数字、方向键和退格仍可连发。
        WM_KEYDOWN | WM_CHAR if settings_action_repeat(wp.0, lp.0)
            && !GetPropW(h, w!("MacDockSettings")).is_invalid() => return LRESULT(0),
        WM_CHAR => {
            if let Some(c) = char::from_u32(wp.0 as u32) {
                push(Ev::Fly(h.0 as isize, FlyEv::Char(c)));
            }
            return LRESULT(0);
        }
        WM_KEYDOWN if !GetPropW(h,w!("MacDockIsland")).is_invalid()=>{
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState,VK_CONTROL,VK_SHIFT,VK_MENU};
            let key=wp.0 as u32;
            let repeat=lp.0&(1<<30)!=0;
            if matches!(key,0x59|0x4e|0x54) && GetKeyState(VK_CONTROL.0 as i32)<0
                && GetKeyState(VK_SHIFT.0 as i32)<0 && GetKeyState(VK_MENU.0 as i32)>=0 {
                if !repeat{crate::island::send(crate::island::Event::ApprovalKey(h.0 as isize,key));}
                return LRESULT(0)
            }
            if !repeat||!matches!(key,13|32){push(Ev::Fly(h.0 as isize,FlyEv::Key(key)));}
        }
        WM_KEYDOWN => push(Ev::Fly(h.0 as isize, FlyEv::Key(wp.0 as u32))),
        WM_ACTIVATE if (wp.0 & 0xFFFF) == 0 => push(Ev::Fly(h.0 as isize, FlyEv::Deactivated)),
        WM_TIMER if wp.0==TIMER_EXIT => {fade_tick(h);return LRESULT(0);}
        WM_NCDESTROY => {
            let _ = RemovePropW(h, w!("MacDockSettings"));
            if !GetPropW(h,w!("MacDockIsland")).is_invalid(){
                crate::island::accessibility::remove(h);
                let _=RemovePropW(h,w!("MacDockIsland"));
            }
            if EXIT.get().is_some_and(|e|e.hwnd==h){EXIT.set(None);}
        }
        WM_TIMER if wp.0==crate::backdrop::PANEL_TIMER => push(Ev::Fly(h.0 as isize, FlyEv::Glass)),
        WM_TIMER if wp.0==TIMER_TRAY_MENU => push(Ev::Fly(h.0 as isize, FlyEv::TrayCheck)),
        WM_TIMER if wp.0==TIMER_TICK => push(Ev::Fly(h.0 as isize, FlyEv::Tick)),
        // back from minimized (Alt+Tab, the taskbar): paint the layered surface again
        WM_SIZE if wp.0 as u32 == SIZE_RESTORED => push(Ev::Fly(h.0 as isize, FlyEv::Restored)),
        WM_FLY_DATA => push(Ev::Fly(h.0 as isize, FlyEv::Data)),
        _ => {}
    }
    DefWindowProcW(h, msg, wp, lp)
}

fn create_window(window: bool) -> HWND {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: w!("MacDockFlyout"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        // a window panel (Settings) is a normal app window: in Alt+Tab, minimizable, not always on top
        let settings_title = crate::shell::wide(crate::i18n::t("Dock Settings"));
        let (ex, title) = if window {
            (WS_EX_LAYERED | WS_EX_APPWINDOW, windows::core::PCWSTR(settings_title.as_ptr()))
        } else {
            (WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST, w!("MacDock Flyout"))
        };
        CreateWindowExW(ex, w!("MacDockFlyout"), title, WS_POPUP | WS_MINIMIZEBOX, 0, 0, 1, 1, HWND::default(), HMENU::default(), hinst, None)
        .unwrap()
    }
}

/// The bottom of the primary monitor's work area in px: above the dock when it reserves its strip.
fn work_bottom_px() -> i32 {
    let mut r = windows::Win32::Foundation::RECT::default();
    let ok = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut r as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.is_ok();
    if ok && r.bottom > r.top {
        r.bottom
    } else {
        unsafe { GetSystemMetrics(SM_CYSCREEN) }
    }
}

/// 已拔出的显示器可能留下负坐标。先把窗口顶部放回工作区，再量可用高度，避免底部无法滚到。
fn island_room(area: windows::Win32::Foundation::RECT, requested: i32, dpi: f32) -> (i32, f32) {
    let minimum=((160.+2.*MARGIN)*dpi).ceil() as i32;
    let top=requested.min(area.bottom.saturating_sub(minimum)).max(area.top);
    let height=((area.bottom-top) as f32/dpi-2.*MARGIN).max(1.);
    (top,height)
}

#[cfg(test)]
mod island_geometry {
    use super::*;
    use windows::Win32::Foundation::RECT;

    #[test]
    fn detached_window_remeasures_after_monitor_removal() {
        for (top,bottom,dpi) in [(0,720,1.25),(-1080,-32,1.5),(60,540,2.),(20,240,1.5)] {
            let area=RECT{left:-1920,top,right:0,bottom};
            for saved in [-3500,top,top+12,bottom+800]{
                let (y,room)=island_room(area,saved,dpi);
                assert!(y>=top);
                assert!(y+((room+2.*MARGIN)*dpi).ceil() as i32<=bottom+1);
                if saved<top {assert_eq!(y,top);}
                assert!(room<1000.);
            }
        }
    }
}

// Blend straight into the layered window's DIB. The old path allocated
// a full copy of the lens and another transformed frame on every tick.
fn compose_panel(sf:&mut Surface,glass:&Pixmap,labels:&Pixmap,s:f32,t:f32,center_anchor:bool) {
    if t>=1. {
        sf.bytes().copy_from_slice(glass.data());
        gfx::blit_over(&mut sf.pixmap(),labels,0,0);
        return;
    }
    let e=gfx::reveal(t);
    let z=0.96+0.04*e;
    let ax=if center_anchor{sf.w as f32*0.5}else{sf.w as f32-MARGIN*s};
    let ay=MARGIN*s;
    let mut dst=sf.pixmap();
    dst.fill(Color::TRANSPARENT);
    let paint=PixmapPaint{opacity:e,quality:tiny_skia::FilterQuality::Bilinear,..Default::default()};
    dst.draw_pixmap(0,0,glass.as_ref(),&paint,Transform::from_row(z,0.,0.,z,ax-ax*z,ay-ay*z),None);
    dst.draw_pixmap(0,0,labels.as_ref(),&PixmapPaint{opacity:e,..Default::default()},Transform::identity(),None);
}

#[test]
fn direct_panel_matches_two_buffer_animation() {
    for s in [1.,1.25,1.5,2.] {
        let mut glass=Pixmap::new(153,125).unwrap();
        glass.fill(Color::from_rgba8(32,90,120,220));
        let mut labels=Pixmap::new(153,150).unwrap();
        let glyph=gfx::smooth_text("12:45", Font{face:gfx::ui_face(),px:14,weight:400}).unwrap();
        gfx::blit_over(&mut labels.as_mut(),&glyph,19,36);
        let mut sf=Surface::new(153,125).unwrap();
        for t in [0.,0.33,0.75,1.] {
            let e=gfx::reveal(t);
            let z=0.96+0.04*e;
            let ax=153.-MARGIN*s;
            let ay=MARGIN*s;
            let mut reference=Pixmap::new(153,125).unwrap();
            if t<1. {
                let paint=PixmapPaint{opacity:e,quality:tiny_skia::FilterQuality::Bilinear,..Default::default()};
                reference.draw_pixmap(0,0,glass.as_ref(),&paint,Transform::from_row(z,0.,0.,z,ax-ax*z,ay-ay*z),None);
                reference.draw_pixmap(0,0,labels.as_ref(),&PixmapPaint{opacity:e,..Default::default()},Transform::identity(),None);
            } else {
                reference.data_mut().copy_from_slice(glass.data());
                gfx::blit_over(&mut reference.as_mut(),&labels,0,0);
            }
            sf.bytes().fill(255);
            compose_panel(&mut sf,&glass,&labels,s,t,false);
            assert!(sf.bytes()==reference.data(),"scale {s}, progress {t}");
        }
    }
}

pub struct Flyout {
    pub hwnd: HWND,
    pub kind: crate::menubar::Extra,
    origin: Option<(HWND,u32)>,
    content: Box<dyn Content>,
    dpi: f32,
    right_px: i32, // the anchor's right edge
    top_px: i32,
    screen_w_px: i32,
    from_dock:bool,
    notice_area:Option<windows::Win32::Foundation::RECT>,
    pos: (i32, i32),
    mouse: Option<(f32, f32)>, // content coordinates
    hot: Option<u32>,
    press: Option<u32>,
    spots: Vec<Spot>,
    surface: Option<Surface>,
    /// 启动台仅在搜索框聚焦并结束过渡后需要光标计时器。
    caret_armed: bool,
    // Reuse the unscaled foreground only during the 170ms reveal.
    opening_layer: Option<Pixmap>,
    /// the glass window's body (shadow, lens of the screen behind it, tint), built once when it opens
    glass: Option<Pixmap>,
    island_style:Option<PanelStyle>,
    island_fx:Option<Box<island_fx::Visual>>,
    /// the blurred screen behind a growing glass window, and the panel height its glass was cut for
    under: Option<Pixmap>,
    glass_h: f32,
    feed: crate::backdrop::PanelFeed,
    tracking: bool,
    pub stay_open: bool,
    menu_escape:bool,
    tray_menu: Option<crate::fly_tray::MenuWatch>,
    /// a window panel: stays open, can be dragged, minimized and zoomed to fill the screen
    window: bool,
    /// where the user dragged the window to (screen px of its top-left), if anywhere
    moved: Option<(i32, i32)>,
    /// filling the screen (the green light)
    full: bool,
    /// scale and content origin (DIPs) of the last render, for mapping the mouse
    view: (f32, f32, f32),
    /// full screen over the blurred wallpaper (Launchpad), and when it opened (for the zoom in)
    stage: bool,
    resume_ms:f32,
    born: std::time::Instant,
    anim_timer: bool,
    last_glass: Option<(std::time::Instant, (i32, i32), u32, u32)>,
    frame_clock: crate::frame_stats::FrameClock,
    /// a panel taller than the screen scrolls: how far (DIPs), and how far it can
    scroll: f32,
    overflow: f32,
}

/// 用隐藏窗口测试真实的层合成与事件合并，不查询设备、不捕获桌面。
#[test]
fn cached_opening_follows_refresh_without_speeding_up_content_ticks() {
    use std::{cell::Cell, rc::Rc, time::{Duration, Instant}};

    #[derive(Default)]
    struct Counts {
        polls: Cell<u32>,
        animation: Cell<u32>,
        draws: Cell<u32>,
        position: Cell<f32>,
    }
    struct Probe(Rc<Counts>);
    impl Content for Probe {
        fn width(&self) -> f32 { 210. }
        fn island_style(&self) -> Option<PanelStyle> {
            Some(PanelStyle { material: Material::Classic, fill: PANEL_FILL, light: false })
        }
        fn draw(&mut self, ui: &mut Ui) -> f32 {
            self.0.draws.set(self.0.draws.get() + 1);
            ui.hit(1, 0., 0., 100., 30.);
            ui.fill(0., 0., self.0.position.get() * 100., 30., 6., white(160));
            40.
        }
        fn tick(&mut self) { self.0.polls.set(self.0.polls.get() + 1); }
        fn animation_frame(&mut self) { self.0.animation.set(self.0.animation.get() + 1); }
        fn drag(&mut self, _id: u32, fraction: f32) { self.0.position.set(fraction); }
    }
    let counts = Rc::new(Counts::default());
    let mut panel = Flyout::prepare_at(crate::menubar::Extra::ControlCenter,
        Box::new(Probe(counts.clone())), 400, 36, 1., None);
    assert!(!unsafe { IsWindowVisible(panel.hwnd).as_bool() });
    let draws = counts.draws.get();
    assert!(panel.opening_layer.is_some());
    // 使用确定的 240 Hz 时间点，慢速调试构建也必须在开场内连续复用缓存。
    for frame in 1..=8 {
        panel.anim_tick_at(panel.born + Duration::from_secs_f64(frame as f64 / 240.));
        assert!(panel.animating() && panel.opening_layer.is_some());
    }
    assert_eq!(counts.draws.get(), draws);
    assert_eq!(counts.animation.get(), 0);
    assert_eq!(counts.polls.get(), 0);
    let (s, ox, oy) = panel.view;
    let (x,y) = ((s * ox) as i32, (s * (oy + 8.)) as i32);
    panel.handle(FlyEv::Down(x + 5, y));
    let draws = counts.draws.get();
    let born = panel.born;
    for px in 6..=80 { panel.handle(FlyEv::Move(x + px, y)); }
    assert_eq!(counts.position.get(), 0.8);
    assert_eq!(counts.draws.get(), draws);
    panel.anim_tick();
    assert_eq!(counts.draws.get(), draws + 1);
    assert_eq!(panel.born, born);
    assert_eq!(counts.polls.get(), 0);
    panel.born = Instant::now() - Duration::from_millis(300);
    panel.anim_tick();
    assert!(!panel.animating());
    let stopped = counts.draws.get();
    panel.anim_tick();
    assert_eq!(counts.draws.get(), stopped);
    let before = counts.animation.get();
    panel.handle(FlyEv::Tick);
    panel.anim_tick();
    assert_eq!(counts.polls.get(), 1);
    assert_eq!(counts.animation.get(), before + 1);
    assert!(!panel.animating());
    unsafe { DestroyWindow(panel.hwnd).unwrap(); }
}

#[test]
fn settings_fit_narrow_work_areas() {
    for width in [768,1080,1366,1440,1920,2560,3840] {
        for dpi in [1.,1.25,1.5,1.75,2.] {
            let s=Flyout::settings_scale(768.,width,dpi);
            assert!((768.*s).ceil()<=width as f64 && s<=dpi);
            if width>=1920 {assert_eq!(s,dpi);}
        }
    }
}

impl Flyout {
    pub fn active_origin(&self)->Option<(HWND,u32)> {
        self.origin.filter(|_|unsafe{GetForegroundWindow()==self.hwnd})
    }

    pub fn inherit_origin(&mut self, origin:Option<(HWND,u32)>) {
        if !self.kind.centred() && origin.is_some() {self.origin=origin;}
    }

    pub fn restore_focus(&self) {
        let Some((h,pid))=self.active_origin() else{return};
        unsafe {
            if pid!=0 && crate::shell::window_pid(h)==pid && IsWindowVisible(h).as_bool()
                && !IsIconic(h).as_bool() && windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(h).as_bool() {
                let _=SetForegroundWindow(h);
            }
        }
    }
    /// Open under the menu bar item whose right edge is `right_px`; `top_px` is the bar's bottom.
    pub fn open(kind: crate::menubar::Extra, content: Box<dyn Content>, right_px: i32, top_px: i32, dpi: f64) -> Flyout {
        Self::open_at(kind,content,right_px,top_px,dpi,None)
    }
    pub fn above_dock(kind:crate::menubar::Extra,content:Box<dyn Content>,bottom:i32)->Self{
        Self::open_at(kind,content,0,0,1.,Some(bottom))
    }
    fn settings_scale(width:f64,available:i32,scale:f64)->f64 {
        // Use the same transform for text, shadows, scrolling and hit tests.
        scale.min(((available-2).max(1) as f64)/(width+16.))
    }

    fn open_at(kind:crate::menubar::Extra,content:Box<dyn Content>,right_px:i32,top_px:i32,dpi:f64,bottom:Option<i32>)->Self{
        let f=Self::prepare_at(kind,content,right_px,top_px,dpi,bottom);
        f.show_prepared();
        f
    }

    pub(crate) fn show_prepared(&self){
        let f=self;
        let hwnd=f.hwnd;
        unsafe {
            if f.content.no_activate() {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                let _ = SetFocus(hwnd);
            }
            if f.island_fx.is_none() && !f.kind.centred() && f.island_style.is_none_or(PanelStyle::uses_backdrop) { crate::backdrop::PanelFeed::arm(hwnd); }
            let p = f.content.period_ms();
            if p > 0 && !f.stage {
                SetTimer(hwnd, TIMER_TICK, p, None);
            }
        }
    }

    /// 将窗口与绘制资源的准备和激活分开。隐藏控件的回归测试无需抢占用户桌面。
    fn prepare_at(kind:crate::menubar::Extra,content:Box<dyn Content>,right_px:i32,top_px:i32,dpi:f64,bottom:Option<i32>)->Self{
        Self::prepare_base(kind,content,right_px,top_px,dpi,bottom,None)
    }

    fn prepare_base(kind:crate::menubar::Extra,content:Box<dyn Content>,right_px:i32,top_px:i32,dpi:f64,bottom:Option<i32>,island_fx:Option<Box<island_fx::Visual>>)->Self{
        let mut notice=(bottom.is_some()||kind==crate::menubar::Extra::Notifications).then(crate::display::cursor_work_area);
        if let (Some((area,_)),Some(edge))=(&mut notice,bottom){area.bottom=area.bottom.min(edge);}
        let settings=kind.is_window() && bottom.is_none();
        let moved=content.window_origin();
        if settings {
            notice=Some(moved.map_or_else(crate::display::cursor_work_area,|(x,y)|
                crate::display::work_at(windows::Win32::Foundation::POINT{x:x+20,y:y+20})));
        }
        let notice_area=notice.map(|v|v.0);
        let dpi=notice.map_or_else(||content.centered_work_area().map_or(dpi,|(_,scale)|scale),|v|v.1);
        let (dpi,top_px)=if let Some(r)=notice_area.filter(|_|settings) {
            let scale=Self::settings_scale(content.width() as f64,r.right-r.left,dpi);
            (scale,r.top+(top_px.max(0) as f64).min(80.*scale) as i32)
        } else {(dpi,notice_area.map_or(top_px,|r|r.top+(10.*dpi) as i32))};
        let dpi=if kind==crate::menubar::Extra::Island {
            Self::settings_scale(content.width() as f64,unsafe{GetSystemMetrics(SM_CXSCREEN)},dpi)
        } else {dpi};
        let window = kind.is_window();
        let prior=unsafe { GetForegroundWindow() };
        let origin=(!kind.centred() && !prior.0.is_null()).then(||(prior,crate::shell::window_pid(prior)));
        let resume_ms=finish_exit(Some(kind));
        let hwnd = create_window(window);
        if kind == crate::menubar::Extra::Settings {
            unsafe { let _ = SetPropW(hwnd, w!("MacDockSettings"), windows::Win32::Foundation::HANDLE(1usize as _)); }
        }
        if matches!(kind,crate::menubar::Extra::Island|crate::menubar::Extra::IslandWindow) {
            let tag=if kind==crate::menubar::Extra::IslandWindow{2usize}else{1};
            unsafe {let _=SetPropW(hwnd,w!("MacDockIsland"),windows::Win32::Foundation::HANDLE(tag as _));}
        }
        let screen_w_px = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let mut f = Flyout {
            island_fx,
            hwnd, kind, content, from_dock:bottom.is_some(),notice_area, origin, dpi: dpi as f32, right_px, top_px, screen_w_px, pos: (0, 0), mouse: None, hot: None,
            press: None, spots: Vec::new(), surface: None, caret_armed: false, opening_layer: None, glass: None, island_style:None, under: None, feed: Default::default(), glass_h: 0.0, tracking: false, stay_open: window, menu_escape:false, tray_menu: None, window, moved,
            full: false, view: (dpi as f32, 0.0, 0.0), stage: false, resume_ms, born: std::time::Instant::now(), anim_timer: false, last_glass: None,
            frame_clock: Default::default(),
            scroll: 0.0, overflow: 0.0,
        };
        f.content.opened(hwnd.0 as isize);
        // the animation starts once it can be seen: setting up the content can take a while (Control Center)
        f.born = std::time::Instant::now()-std::time::Duration::from_secs_f32(resume_ms/1000.);
        f.render();
        f
    }

    #[cfg(test)]
    pub(crate) fn hidden_island(content:Box<dyn Content>,dpi:f64)->Self{
        assert!(!content.island_style().expect("a real island panel").uses_backdrop());
        Self::prepare_island(crate::menubar::Extra::Island,content,600,32,dpi,None,None)
    }

    pub fn close(&mut self) {
        if self.island_fx.is_some(){
            // 强制切到其他类型的弹层时立即释放。正常收起由 Host 驱动可反向的退场。
            self.remove_island_input();
            unsafe {let _=DestroyWindow(self.hwnd);}
            self.hwnd=HWND::default();
            return;
        }
        if matches!(self.kind,crate::menubar::Extra::Island|crate::menubar::Extra::IslandWindow) {
            crate::island::accessibility::remove(self.hwnd);
        }
        unsafe { let _ = KillTimer(self.hwnd, TIMER_TRAY_MENU); }
        self.content.closing();
        PANEL_CLOSED.with(|t|t.set(Some(std::time::Instant::now())));
        unsafe { let _ = KillTimer(self.hwnd,crate::backdrop::PANEL_TIMER); }
        self.feed = Default::default();
        self.anim_timer = false;
        unsafe {
            if !motion() || !self.content.motion() || IsIconic(self.hwnd).as_bool() {
                let _ = DestroyWindow(self.hwnd);
                return;
            }
            finish_exit(None);
            let _=KillTimer(self.hwnd,TIMER_TICK);
            let ex=GetWindowLongW(self.hwnd,GWL_EXSTYLE);
            SetWindowLongW(self.hwnd,GWL_EXSTYLE,ex|WS_EX_TRANSPARENT.0 as i32);
            let opacity=gfx::reveal(self.born.elapsed().as_secs_f32()*1000./PANEL_IN_MS);
            EXIT.set(Some(Exit{hwnd:self.hwnd,kind:self.kind,began:std::time::Instant::now(),opacity}));
            // 系统菜单的嵌套消息循环可能暂停主循环，保留到期清理，避免每 10 ms 重复唤醒。
            if SetTimer(self.hwnd, TIMER_EXIT, PANEL_OUT_MS as u32, None) == 0 {
                finish_exit(None);
            }
        }
    }

    fn to_content(&self, x: i32, y: i32) -> (f32, f32) {
        let (s, ox, oy) = self.view;
        (x as f32 / s - ox, y as f32 / s - oy)
    }

    /// Bring a minimized window panel back and to the front.
    pub fn quick_editor(&mut self,editor:crate::dock::quick::editor::Editor){
        self.content.quick_editor(editor);
        unsafe {windows::Win32::UI::Shell::DragAcceptFiles(self.hwnd,true);}
        self.render();
    }
    pub fn sync_settings(&mut self,c:&crate::config::Config){self.content.sync_settings(c);self.render();}
    pub fn raise(&mut self) {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
        self.render();
    }

    pub(crate) fn island_scroll(&self)->f32 { self.scroll }
    pub(crate) fn island_position(&self)->Option<(i32,i32)> {self.moved}

    pub(crate) fn island_accessible_action(&mut self,id:u32,focus:bool) {
        self.content.accessible_action(id,focus);
        if focus{self.raise();}
    }

    /// 岛在菜单栏下方向下展开。缩放或位置改变后原先缓存的背景已不在同一屏幕区域。
    pub(crate) fn refresh_island(&mut self,center:i32,top:i32,dpi:f64,scroll:Option<f32>,redraw:bool){
        use crate::menubar::Extra;
        let mut dirty=redraw;
        if self.kind==Extra::Island {
            let width=unsafe{GetSystemMetrics(SM_CXSCREEN)};
            let scale=Self::settings_scale(self.content.width() as f64,width,dpi) as f32;
            if self.right_px!=center||self.top_px!=top||self.dpi!=scale||self.screen_w_px!=width {
                self.right_px=center;self.top_px=top;self.dpi=scale;self.screen_w_px=width;
                self.glass=None;self.under=None;self.opening_layer=None;self.surface=None;
                dirty=true;
            }
        }else if self.kind==Extra::IslandWindow {
            dirty|=self.refresh_popout_screen();
        }
        if let Some(value)=scroll {
            self.scroll=value;self.mouse=None;self.hot=None;self.press=None;
            self.content.island_cancel_input();
            dirty=true;
        }
        if let Some(fx)=self.island_fx.as_mut() {
            fx.changed(scroll.is_some(),dirty);
            dirty|=fx.material_dirty(self.content.island_style(),self.dpi);
        }
        if dirty {self.render();}
    }

    fn refresh_popout_screen(&mut self)->bool{
        let (x,y)=self.moved.unwrap_or(self.pos);
        let pt=windows::Win32::Foundation::POINT{x:x.saturating_add(24),y:y.saturating_add(24)};
        let (area,scale)=crate::display::work_at(pt);
        let dpi=Self::settings_scale(self.content.width() as f64,area.right-area.left,scale) as f32;
        if self.dpi==dpi && self.notice_area==Some(area){return false}
        self.dpi=dpi;
        self.notice_area=Some(area);
        true
    }

    pub(crate) fn island_zone(&self)->Option<windows::Win32::Foundation::RECT>{
        if let Some(fx)=&self.island_fx{return fx.zone(self.pos);}
        let s=self.surface.as_ref()?;
        let m=(MARGIN*self.dpi).round() as i32;
        Some(windows::Win32::Foundation::RECT{
            left:self.pos.0+m,top:self.pos.1+m,
            right:self.pos.0+s.w as i32-m,bottom:self.pos.1+s.h as i32-m,
        })
    }

    fn set_full(&mut self, on: bool) {
        self.full = on;
        unsafe {
            // full screen covers the dock and menu bar like a macOS full-screen app; a window sits among apps
            let z = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
            let _ = SetWindowPos(self.hwnd, z, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        }
    }

    /// Start a title-bar drag: Windows moves the window until the button comes up.
    fn drag_window(&mut self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            SendMessageW(self.hwnd, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(0));
            let mut r = windows::Win32::Foundation::RECT::default();
            if GetWindowRect(self.hwnd, &mut r).is_ok() {
                self.moved = Some((r.left, r.top));
                // 先切换到新屏的工作区，再做下一次绘制的边界限制。
                if self.kind==crate::menubar::Extra::IslandWindow {self.refresh_popout_screen();}
            }
        }
    }

    #[cfg(test)]
    pub fn app_points(&self,classic:bool)->Vec<(i32,i32)>{
        let (s,ox,oy)=self.view;
        self.spots.iter().filter(|a|if classic{(1..=30).contains(&a.id)}else{(100..1000).contains(&a.id)})
            .map(|a|(((a.x+a.w/2.+ox)*s)as i32,((a.y+a.h/2.+oy)*s)as i32)).collect()
    }

    fn spot_at(&self, p: (f32, f32)) -> Option<Spot> {
        if let Some(fx)=&self.island_fx {
            let (s,ox,oy)=self.view;
            if !fx.accepts((p.0+ox)*s,(p.1+oy)*s){return None}
        }
        // last drawn wins: rows first, buttons inside them after
        self.spots.iter().rev().find(|s| p.0 >= s.x && p.0 < s.x + s.w && p.1 >= s.y && p.1 < s.y + s.h).copied()
    }

    fn frac(s: &Spot, p: (f32, f32)) -> f32 {
        ((p.0 - s.x) / s.w.max(1.0)).clamp(0.0, 1.0)
    }

    /// Returns true when the flyout should close (and the Cmd to run after).
    pub fn handle(&mut self, e: FlyEv) -> Option<Cmd> {
        if matches!(e,FlyEv::CancelPointer) && self.press.is_none(){return None}
        if self.island_style.is_some() && matches!(e,FlyEv::Wheel(_)|FlyEv::HWheel(_)|FlyEv::Deactivated|FlyEv::CancelPointer) {
            self.press=None;
            self.content.island_cancel_input();
        }
        if matches!(e,FlyEv::Down(..)|FlyEv::RightUp(..)|FlyEv::Wheel(_)|FlyEv::Key(0..=26|28..)|FlyEv::Char(_)){self.menu_escape=false;}
        let coalesce = matches!(e, FlyEv::Wheel(_) | FlyEv::HWheel(_) | FlyEv::Data | FlyEv::Tick);
        let editing=self.content.editing_apps();
        let mut cmd = Cmd::None;
        match e {
            FlyEv::CancelPointer=>{}
            FlyEv::AppDrop(x,y,path) => {
                if let Some(s)=self.spot_at(self.to_content(x,y)){self.content.app_drop(s.id,path);}
            }
            FlyEv::Move(x, y) => {
                if !self.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                    unsafe {
                        let _ = TrackMouseEvent(&mut t);
                    }
                    self.tracking = true;
                }
                let p = self.to_content(x, y);
                self.mouse = Some(p);
                if let Some(id) = self.press {
                    if let Some(s) = self.spots.iter().find(|s| s.id == id).copied() {
                        self.content.drag(id, Self::frac(&s, p));
                    }
                }
                let hot = self.spot_at(p).map(|s| s.id);
                let changed = hot != self.hot;
                if changed {
                    self.hot = hot;
                    self.content.hover(hot);
                }
                if !changed && self.press.is_none() && !self.pointer_light() && !self.content.redraw_on_move() {
                    return None; // nothing under the mouse looks different
                }
                // 按下、拖动状态和命中逻辑仍立即处理，只合并同一帧内的重复绘制。
                self.request_frame();
                return None;
            }
            FlyEv::Leave => {
                self.tracking = false;
                self.mouse = None;
                if self.hot.take().is_some() {
                    self.content.hover(None);
                }
            }
            FlyEv::Down(x, y) => {
                let p = self.to_content(x, y);
                if let Some(s) = self.spot_at(p) {
                    self.press = Some(s.id);
                    self.content.press(s.id, Self::frac(&s, p));
                } else if self.window && !self.full && self.content.drag_area(p.0, p.1) {
                    self.drag_window();
                }
            }
            FlyEv::Up(x, y) => {
                let p = self.to_content(x, y);
                if self.stage && self.press.is_none() && self.spot_at(p).is_none() {
                    cmd = Cmd::Close; // a click on the background, like macOS Launchpad
                }
                if let Some(id) = self.press.take() {
                    if let Some(s) = self.spots.iter().find(|s| s.id == id).copied() {
                        self.content.release(id, Self::frac(&s, p));
                    }
                    if let Some(target)=self.spot_at(p).map(|s|s.id).filter(|v|*v!=id){
                        self.content.drop_on(id,target);
                    }
                    if self.spot_at(p).is_some_and(|s| s.id == id) {
                        let s = self.spot_at(p).unwrap();
                        let (scale, ox, oy) = self.view;
                        let anchor = (self.pos.0 + ((ox + s.x) * scale).round() as i32,
                                      self.pos.1 + ((oy + s.y + s.h) * scale).round() as i32);
                        cmd = self.content.click_at(id, Self::frac(&s, p), self.hwnd, anchor);
                    }
                }
                if self.island_style.is_some(){self.content.island_cancel_input();}
            }
            FlyEv::RightUp(x, y) => {
                if self.content.editing_apps() && self.press.is_some(){self.press=None;self.render();return None;}
                if let Some(s) = self.spot_at(self.to_content(x, y)) {
                    cmd = self.content.right_click(s.id);
                }
            }
            FlyEv::Wheel(d) if self.overflow > 0.0 && !self.stage && self.content.glass().is_none() => {
                // a panel cut to the screen's height: the wheel (or two fingers) scrolls it
                let before = self.scroll;
                self.scroll = (self.scroll - d as f32 / 120.0 * 56.0).clamp(0.0, self.overflow);
                if let Some(m) = self.mouse.as_mut() {
                    m.1 += self.scroll - before;
                }
                self.hot = self.mouse.and_then(|p| self.spot_at(p)).map(|s| s.id);
            }
            FlyEv::Wheel(d) => self.content.wheel(d),
            FlyEv::HWheel(d) => self.content.hwheel(d),
            // 数字由 WM_CHAR 单独处理，避免同一个按键触发两次全窗绘制。
            FlyEv::Char(c) if self.kind == crate::menubar::Extra::Settings
                && (!self.content.editing_number() || matches!(c, '\t' | '\r' | ' ' | '\u{1b}')) => return None,
            FlyEv::Key(key) if self.kind == crate::menubar::Extra::Settings
                && !matches!(key, 9 | 13 | 27 | 32 | 35..=40 | 46) => return None,
            FlyEv::Char(c) => cmd = self.content.char(c),
            FlyEv::MenuEscape=>{self.menu_escape=true;return None;}
            FlyEv::MenuOutside=>return Some(Cmd::Close),
            FlyEv::Key(0x1B) if self.menu_escape=>{self.restore_focus();return Some(Cmd::Close);}
            FlyEv::Key(0x1B) if self.full && !self.content.editing_number() => self.set_full(false),
            FlyEv::Key(0x1B) => {
                cmd=self.content.escape();
                if matches!(cmd,Cmd::Close) {self.restore_focus();}
            }
            FlyEv::Key(vk) => {
                cmd=self.content.key(vk);
                let focused=self.content.focus_span().or_else(||self.content.focus_spot()
                    .and_then(|id|self.spots.iter().find(|s|s.id==id)).map(|s|(s.y,s.h)));
                if let Some((y,height))=focused {
                    if let Some(sf)=self.surface.as_ref(){
                        let room=sf.h as f32/self.dpi-2.*(MARGIN+self.content.padding().1);
                        self.scroll=focused_scroll(self.scroll,(y,height),room,self.overflow);
                    }
                }
            }
            FlyEv::Deactivated => {
                // Menu focus changes are queued while its modal pump owns the thread.
                if self.kind==crate::menubar::Extra::Launchpad {
                    let fg=unsafe{GetForegroundWindow()};
                    if fg==self.hwnd || fg.0.is_null(){return None;}
                }
                if self.content.editing_apps(){self.press=None;}
                if !self.stay_open && self.tray_menu.is_none() {
                    cmd = Cmd::Close;
                }
            }
            FlyEv::TrayCheck => {
                // No redraw or focus stealing while another process runs its menu loop.
                return self.tray_menu.as_mut()
                    .and_then(|m| m.dismiss(self.hwnd).then_some(Cmd::Close));
            }
            FlyEv::Glass => {
                if self.island_fx.is_some(){
                    self.refresh_island_glass();
                    return None;
                }
                if self.island_style.is_some_and(|style|!style.uses_backdrop()){return None}
                let sf = self.surface.as_ref()?;
                // 仅在用户授权且持续超负荷时合并相同区域的动态背景，不延迟首次采样和布局变化。
                if crate::frame_pacing::decorations_reduced() && self.glass.is_some()
                    && self.last_glass.is_some_and(|(at, pos, w, h)| {
                        (pos, w, h) == (self.pos, sf.w, sf.h) && at.elapsed().as_millis() < 110
                    }) { return None; }
                let mut pm = self.feed.frame(self.hwnd,self.pos,sf.w,sf.h,self.under.as_ref())?;
                // Keep the last complete glass until its replacement succeeds.
                gfx::blur(&mut pm,gfx::frost(17.)*self.dpi);
                self.glass = Some(Self::panel_background(self.island_style,Some(&pm),sf.w,sf.h,self.content.width()-2.*MARGIN,self.glass_h,self.dpi)?);
                self.last_glass = Some((std::time::Instant::now(), self.pos, sf.w, sf.h));
                // 缓存的开场前景依然有效，下一次合成直接使用新玻璃。
                if self.anim_timer { return None; }
            }
            FlyEv::Restored => {}
            FlyEv::Tick => {
                if self.stage && (!self.caret_armed || self.anim_timer) { return None; }
                self.content.tick();
            }
            FlyEv::Data => self.content.data(),
        }
        if editing && !self.content.editing_apps(){
            unsafe {windows::Win32::UI::Shell::DragAcceptFiles(self.hwnd,false);}
        }
        match cmd {
            Cmd::None => {}
            Cmd::TrayMenu(owner) => unsafe {
                if SetTimer(self.hwnd, TIMER_TRAY_MENU, 16, None) != 0 {
                    self.tray_menu = Some(crate::fly_tray::MenuWatch::new(owner));
                }
            },
            Cmd::Minimize => unsafe {
                self.set_full(false);
                let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
            },
            Cmd::Zoom => {
                let on = !self.full;
                self.set_full(on);
            }
            cmd => return Some(cmd),
        }
        if coalesce {
            self.request_frame();
        } else {
            self.render();
        }
        None
    }

    /// 已在队列里的输入只更新目标值。打开中的面板从当前透明度接续，不重启动画。
    fn request_frame(&mut self) {
        if let Some(fx)=&mut self.island_fx{fx.invalidate_content();}
        if !self.anim_timer { self.frame_clock.idle(); }
        self.opening_layer = None;
        self.anim_timer = true;
    }

    pub fn render(&mut self) {
        if self.island_fx.is_some(){self.render_island(false);return}
        // A minimized window panel is not drawn: UpdateLayeredWindow with a position puts it back on screen while
        // Windows still has it minimized, a picture that takes no clicks (Settings "froze" after the yellow
        // light, #33). Back from minimized, WM_SIZE (SIZE_RESTORED) draws it again.
        if unsafe { IsIconic(self.hwnd).as_bool() } {
            if matches!(self.kind,crate::menubar::Extra::Island|crate::menubar::Extra::IslandWindow) {
                crate::island::accessibility::remove(self.hwnd);
            }
            self.anim_timer = false; // and no frames for it meanwhile
            self.frame_clock.idle();
            return;
        }
        if !self.anim_timer { self.frame_clock.idle(); }
        // 由此次实际绘制的进度决定是否还需要终态帧，避免耗时绘制刚好跨过截止时间。
        self.anim_timer = false;
        let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        self.stage = self.content.stage(sw as f32 / self.dpi, sh as f32 / self.dpi);
        if self.stage {
            self.render_stage(sw, sh);
        } else {
            self.render_panel();
        }
        if matches!(self.kind,crate::menubar::Extra::Island|crate::menubar::Extra::IslandWindow) {
            if let Some(clip)=self.island_zone() {
                let (s,x,y)=self.view;
                let origin=(self.pos.0+(x*s).round() as i32,self.pos.1+(y*s).round() as i32);
                self.content.accessibility(self.hwnd,&self.spots,origin,s,clip);
            }
        }
        self.keep_ticking();
    }

    /// 有指针光效的面板即使悬停对象不变也需要更新光照。
    fn pointer_light(&self)->bool {
        use crate::menubar::Extra;
        if self.island_fx.is_some(){
            return self.island_style.is_some_and(PanelStyle::uses_backdrop)
                && gfx::material()[4]!=0;
        }
        matches!(self.kind,Extra::ControlCenter|Extra::Battery|Extra::Wifi|Extra::Calendar|Extra::Ai|Extra::Tray)
    }

    fn keep_ticking(&mut self) {
        self.anim_timer |= self.content.animating();
        if !self.stage { return; }
        // 动画帧中已经会绘制光标。停稳后才预约下一次闪烁，失焦时没有空轮询。
        let period = if self.anim_timer { 0 } else { self.content.period_ms() };
        if period != 0 {
            self.caret_armed = unsafe { SetTimer(self.hwnd, TIMER_TICK, period, None) != 0 };
        } else if self.caret_armed {
            unsafe { let _ = KillTimer(self.hwnd, TIMER_TICK); }
            self.caret_armed = false;
        }
    }

    pub fn animating(&self) -> bool {
        self.anim_timer
    }

    /// 开场合成和内容的动画可能同时发生，按最早的结束时刻唤醒。
    fn frame_deadline(&self, frames: &crate::frame_pacing::Frames) -> Option<std::time::Instant> {
        if let Some(fx)=self.island_fx.as_ref(){
            return fx.deadline().into_iter().chain(self.content.animation_deadline()).min();
        }
        let opening_ms = if self.stage { STAGE_IN_MS }
            else if self.content.glass().is_some() { GLASS_IN_MS }
            else { PANEL_IN_MS };
        let opening_end = self.born + std::time::Duration::from_secs_f32(opening_ms / 1000.);
        let mut deadline = self.content.animation_deadline();
        if self.opening_layer.is_some() || opening_end > std::time::Instant::now()
            || frames.crosses(opening_end, self.hwnd) {
            deadline = Some(deadline.map_or(opening_end, |end| end.min(opening_end)));
        }
        deadline
    }

    /// 先消费本轮到期的画面，再安排可能由本帧触发的下一段动画（例如滑动结束后的吸附）。
    pub fn advance_if_due(&mut self, frames: &mut crate::frame_pacing::Frames) {
        if !self.anim_timer { return; }
        let due = match self.frame_deadline(frames) {
            Some(end) => frames.due_by(self.hwnd, end),
            None => frames.due(self.hwnd),
        };
        if due {
            self.anim_tick();
            if self.anim_timer {
                if let Some(at) = self.frame_deadline(frames) {
                    frames.wake_by(at);
                }
            }
        }
    }

    /// App 已按所属显示器和帧率上限调度，面板不再叠加固定 10 ms 的门槛。
    pub fn anim_tick(&mut self) {
        self.anim_tick_at(std::time::Instant::now());
    }

    fn anim_tick_at(&mut self, now: std::time::Instant) {
        if !self.anim_timer { return; }
        if self.island_fx.is_some(){
            self.content.animation_frame();
            self.render_island(true);
            return
        }
        let cached = self.opening_layer.is_some() && self.glass.is_some() && self.surface.is_some();
        if cached && unsafe { IsIconic(self.hwnd).as_bool() } {
            self.anim_timer = false;
            self.frame_clock.idle();
            return;
        }
        let started = crate::frame_stats::now_us();
        // Animation frames must not launch radio, battery or media queries.
        // Their real WM_TIMER and data notifications still go through handle().
        if let (Some(layer),Some(glass),Some(sf))=(&self.opening_layer,&self.glass,&mut self.surface) {
            let t = if motion() && self.content.motion() {
                (now.saturating_duration_since(self.born).as_secs_f32() * 1000. / PANEL_IN_MS).min(1.)
            } else {
                1.
            };
            compose_panel(sf,glass,layer,self.dpi,t,self.island_style.is_some());
            sf.present(self.hwnd,self.pos.0,self.pos.1);
            if t>=1. {self.opening_layer=None; self.anim_timer=self.content.animating();}
        } else {
            self.content.animation_frame();
            self.render();
        }
        crate::frame_stats::since("flyout_work", 0, started);
        self.frame_clock.tick("flyout_tick_gap", 0);
    }

    /// Full screen over the blurred wallpaper, no panel; zooms down and fades in when it opens.
    /// The content is drawn straight over a copy of the backdrop at the zoom's scale (no second full-screen
    /// layer to transform), and the fade is the window's own opacity, so a frame costs about a copy and a draw.
    fn render_stage(&mut self, sw: i32, sh: i32) {
        let (pw, ph) = (sw as u32, sh as u32);
        let s = self.dpi;
        let t = if motion() && self.content.motion() { (self.born.elapsed().as_secs_f32() * 1000.0 / STAGE_IN_MS).min(1.0) } else { 1.0 };
        let e = crate::gfx::reveal(t);
        let back = stage_backdrop(pw, ph);
        if self.surface.as_ref().is_none_or(|sf| sf.w != pw || sf.h != ph) {
            self.surface = Surface::new(pw, ph);
        }
        let Some(sf) = self.surface.as_mut() else { return };
        sf.bytes().copy_from_slice(back.data());
        // the icons settle from slightly larger, as on macOS: scale about the screen's centre
        let z = 1.0 + 0.08 * (1.0 - e);
        let (ox, oy) = (sw as f32 / 2.0 * (1.0 - z) / (s * z), sh as f32 / 2.0 * (1.0 - z) / (s * z));
        self.spots.clear();
        self.anim_timer = t < 1.;
        {
            let mut ui = Ui { pm: sf.pixmap(), s: s * z, ox, oy, mouse: self.mouse, pressed: self.press, spots: &mut self.spots, w: sw as f32 / s, fs: s, still: e >= 1.0 };
            self.content.draw(&mut ui);
        }
        self.view = (s * z, ox, oy);
        self.pos = (0, 0);
        sf.present_alpha(self.hwnd, 0, 0, (e * 255.0).round().clamp(1.0, 255.0) as u8);
    }

    /// The glass window: what is on screen behind it, blurred and bent at the rim like a lens, with a dark tint
    /// so the labels read on any wallpaper. Captured once, before the window first shows.
    #[allow(clippy::too_many_arguments)]
    fn build_glass(x: i32, y: i32, pw: u32, ph: u32, w: f32, panel_h: f32, s: f32) -> Option<Pixmap> {
        let under = Self::glass_under(x, y, pw, ph, s)?;
        Self::glass_body(&under, pw, ph, w, panel_h, s)
    }

    /// What is on screen where the window will be, blurred.
    fn glass_under(x: i32, y: i32, pw: u32, ph: u32, s: f32) -> Option<Pixmap> {
        let mut under=Self::raw_under(x,y,pw,ph)?;
        gfx::blur(&mut under,gfx::frost(17.)*s);
        Some(under)
    }

    fn raw_under(x:i32,y:i32,pw:u32,ph:u32)->Option<Pixmap> {
        gfx::capture_screen(x, y, pw, ph).or_else(|| {
            let mut p = Pixmap::new(pw, ph)?;
            p.fill(Color::from_rgba8(0x30, 0x30, 0x34, 0xFF));
            Some(p)
        })
    }

    fn glass_body(under: &Pixmap, pw: u32, ph: u32, w: f32, panel_h: f32, s: f32) -> Option<Pixmap> {
        let mut pm = Pixmap::new(pw, ph)?;
        let (gx, gy, gw, gh, r) = (MARGIN * s, MARGIN * s, w * s, panel_h * s, GLASS_R * s);
        if let Some((sh, sx, sy)) = gfx::rrect_shadow(gx, gy + 5.0 * s, gw, gh, r, 12.0 * s, (0, 0, 0, 0x70)) {
            // straight row blends (tiny-skia's general pipeline took several ms for these two big copies)
            gfx::blit_over(&mut pm.as_mut(), &sh, sx.round() as i32, sy.round() as i32);
        }
        let (g, lx, ly) = gfx::panel_glass(under,gx,gy,gw,gh,r,16.*s)?;
        gfx::blit_over(&mut pm.as_mut(), &g, lx, ly);
        gfx::panel_sheen(&mut pm.as_mut(),gx,gy,gw,gh,r);
        gfx::dock_edge(&mut pm.as_mut(),Transform::from_scale(s,s),(MARGIN,MARGIN,w,panel_h),GLASS_R,s);
        Some(pm)
    }

    /// 岛与原有弹层共用开合动画。经典面板不采集屏幕；磨砂仅显示模糊底图，液态玻璃沿用透镜。
    fn panel_background(style:Option<PanelStyle>,under:Option<&Pixmap>,pw:u32,ph:u32,w:f32,h:f32,s:f32)->Option<Pixmap>{
        let Some(style)=style else{return Self::glass_body(under?,pw,ph,w,h,s)};
        let radius=if style.material==Material::Liquid{GLASS_R}else{17.}*s;
        let (x,y,width,height)=(MARGIN*s,MARGIN*s,w*s,h*s);
        let shape=gfx::rrect(x,y,width,height,radius)?;
        let mut pm=Pixmap::new(pw,ph)?;
        let mut pen=Paint{anti_alias:true,..Default::default()};
        let (r,g,b,a)=style.fill;
        if let (Material::Liquid,Some(background))=(style.material,under){
            pm=Self::glass_body(background,pw,ph,w,h,s)?;
            if style.light{
                pen.set_color(rgba((r,g,b,226)));
                pm.fill_path(&shape,&pen,FillRule::Winding,Transform::identity(),None);
            }
        }else{
            if let Some((shadow,dx,dy))=gfx::rrect_shadow(x,y+5.*s,width,height,radius,12.*s,(0,0,0,115)){
                gfx::blit_over(&mut pm.as_mut(),&shadow,dx.round() as i32,dy.round() as i32);
            }
            let mut opacity=a;
            if let (Material::Frosted,Some(background))=(style.material,under){
                let mut mask=tiny_skia::Mask::new(pw,ph)?;
                mask.fill_path(&shape,FillRule::Winding,true,Transform::identity());
                pm.draw_pixmap(0,0,background.as_ref(),&PixmapPaint::default(),Transform::identity(),Some(&mask));
                opacity=if style.light{217}else{202};
            }
            pen.set_color(rgba((r,g,b,opacity)));
            pm.fill_path(&shape,&pen,FillRule::Winding,Transform::identity(),None);
        }
        pen.set_color(if style.light{Color::from_rgba8(0,0,0,48)}else{rgba(white(39))});
        pm.stroke_path(&shape,&pen,&Stroke{width:s.max(1.),..Default::default()},Transform::identity(),None);
        Some(pm)
    }

    fn render_glass(&mut self, ch: f32) {
        let w = self.content.width() - 2.0 * MARGIN;
        let (padx, pady) = self.content.padding();
        let s = self.dpi;
        let panel_h = ch + 2.0 * pady;
        let top = self.content.glass_top();
        let full_h = top.map_or(panel_h, |t| t.1 + 2.0 * pady);
        let (pw, ph) = (((w + 2.0 * MARGIN) * s).ceil() as u32, ((full_h + 2.0 * MARGIN) * s).ceil() as u32);
        let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        let x = (self.screen_w_px - pw as i32) / 2;
        let y = match top {
            // a fixed top, growing down
            Some((f, _)) => ((sh as f32 * f) as i32 - (MARGIN * s) as i32).max(self.top_px - (40.0 * s) as i32).max(0),
            // centred, a little above the middle as macOS places it, and never under the menu bar
            None => ((sh - ph as i32) / 2 - (24.0 * s) as i32).max(self.top_px - (40.0 * s) as i32).max(0),
        };
        let (x, y) = self.content.centered_work_area().map_or((x, y), |(r, _)| {
            (r.left + (r.right - r.left - pw as i32) / 2, r.top + (r.bottom - r.top - ph as i32) / 2)
        });
        self.pos = (x, y);
        let stale = self.glass.as_ref().is_none_or(|g| g.width() != pw || g.height() != ph);
        if top.is_none() {
            if stale {
                self.glass = Self::build_glass(x, y, pw, ph, w, panel_h, s);
            }
        } else if stale || (self.glass_h - panel_h).abs() > 0.25 {
            // the screen is captured once (before the window shows); only the glass is cut again as it grows
            if self.under.as_ref().is_none_or(|u| u.width() != pw || u.height() != ph) {
                self.under = Self::glass_under(x, y, pw, ph, s);
            }
            if let Some(u) = self.under.as_ref() {
                self.glass = Self::glass_body(u, pw, ph, w, panel_h, s);
                self.glass_h = panel_h;
            }
        }
        let Some(base) = self.glass.as_ref() else { return };
        if self.surface.as_ref().is_none_or(|sf| sf.w != pw || sf.h != ph) {
            self.surface = Surface::new(pw, ph);
        }
        let Some(sf) = self.surface.as_mut() else { return };
        let (ox, oy) = (MARGIN + padx, MARGIN + pady);
        let t = if motion() && self.content.motion() { self.born.elapsed().as_secs_f32() } else { 1.0 };
        let opening = t * 1000.0 < GLASS_IN_MS;
        self.anim_timer = opening;
        // 搜索结果滚动时直接在窗口画布叠加。仅缩放阶段需要未缩放的完整输入层。
        let mut source = opening.then(|| base.clone());
        self.spots.clear();
        {
            let pm = if let Some(input) = source.as_mut() {
                input.as_mut()
            } else {
                sf.bytes().copy_from_slice(base.data());
                sf.pixmap()
            };
            let mut ui = Ui { pm, s, ox, oy, mouse: self.mouse, pressed: self.press, spots: &mut self.spots, w: w - 2.0 * padx, fs: s, still: true };
            self.content.draw(&mut ui);
        }
        self.view = (s, ox, oy);
        if let Some(input) = source {
            let u = crate::gfx::reveal(t * 1000.0 / GLASS_IN_MS);
            let z = 0.935 + 0.065 * u;
            let a = crate::gfx::reveal(t / 0.16);
            let (ax, ay) = (pw as f32 / 2.0, (MARGIN + panel_h / 2.0) * s);
            let (dx, dy) = (ax - ax * z, ay - ay * z);
            let paint = PixmapPaint { opacity: a, quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
            let mut output = sf.pixmap();
            output.fill(Color::TRANSPARENT);
            output.draw_pixmap(0, 0, input.as_ref(), &paint, Transform::from_row(z, 0.0, 0.0, z, dx, dy), None);
            self.view = (s * z, ox + dx / (s * z), oy + dy / (s * z));
        }
        let (scale, left, top) = self.view;
        self.content.placed(&self.spots, (x + (left * scale) as i32, y + (top * scale) as i32), scale);
        sf.present(self.hwnd, x, y);
    }

    fn render_panel(&mut self) {
        if let Some(ch) = self.content.glass() {
            return self.render_glass(ch);
        }
        let w = self.content.width() - 2.0 * MARGIN; // the width includes the shadow margin, as in Flyout.cs
        let (padx, pady) = self.content.padding();
        let s = self.dpi;
        // measure pass: draw into a scratch pixmap sized for the tallest panel, keep the height
        let cw = w - 2.0 * padx;
        let max_h = 1000.0; // the tallest a panel measures; a shorter screen cuts it further below
        let (pw, ph_max) = (((w + 2.0 * MARGIN) * s).ceil() as u32, ((max_h + 2.0 * MARGIN) * s).ceil() as u32);
        let (ox, oy) = (MARGIN + padx, MARGIN + pady);

        self.opening_layer=None;
        use crate::menubar::Extra;
        let control=!self.kind.centred();
        let style=self.content.island_style();
        if style!=self.island_style {
            let was_glass=self.island_style.is_some_and(PanelStyle::uses_backdrop);
            self.island_style=style;
            self.glass=None;
            if !style.is_some_and(PanelStyle::uses_backdrop){
                self.under=None;
                self.feed=Default::default();
                unsafe{let _=KillTimer(self.hwnd,crate::backdrop::PANEL_TIMER);}
            }else if !was_glass && self.surface.is_some(){
                // 当前面板已在桌面上，不能将自身再次拍进背景。
                crate::backdrop::PanelFeed::arm(self.hwnd);
            }
        }
        // Start at the visible height. A longer device list or session history
        // falls back to the original bound, with fresh hit regions.
        let hint=match self.kind {
            Extra::Calendar=>420.,Extra::ControlCenter=>490.,Extra::Ai=>624.,Extra::Island=>430.,_=>max_h+2.*MARGIN,
        };
        let mut rows=self.surface.as_ref().filter(|_|control).map_or((hint*s).ceil() as u32,|sf|sf.h).min(ph_max);
        let (foreground,ch,mut spots)=if let Some(h)=self.content.fixed_height(){
            (None,h,Vec::new())
        }else{loop {
            let Some(mut scratch)=Pixmap::new(pw,rows) else {return};
            let mut hits=Vec::new();
            let mut ui=Ui{pm: scratch.as_mut(),s,ox,oy,mouse:self.mouse,pressed:self.press,spots:&mut hits,w:cw,fs:s,still:true};
            let ch=self.content.draw(&mut ui);
            if self.pointer_light() {ui.panel_light(padx,pady,ch);}
            if rows<ph_max && ((ch+2.*oy)*s).ceil() as u32>rows {
                rows=ph_max;
                continue;
            }
            break ((!self.kind.centred()).then_some(scratch),ch,hits);
        }};
        // no taller than the room left between its top and the bottom of the work area (above the dock): at
        // 1080p and 150% the screen is 720 DIPs, so Settings is cut there and scrolls (issue #7)
        let requested_y = self.moved.map_or(self.top_px - (7.0 * s) as i32, |m| m.1);
        let (top_y,room)=if let Some(area)=self.notice_area.filter(|_|self.kind==Extra::IslandWindow){
            island_room(area,requested_y,s)
        }else{
            let available=(self.notice_area.map_or_else(work_bottom_px,|r|r.bottom)-requested_y) as f32/s-2.*MARGIN;
            (requested_y,available.max(160.))
        };
        let panel_h = if self.full && self.kind == Extra::Settings {
            // 全屏没有滚动区。按真实内容高度适配，勿沿用小窗中已被裁短的可见高度。
            ch + 2. * pady
        } else { (ch + 2.0 * pady).min(max_h).min(room) };
        self.overflow = if self.full { 0.0 } else { (ch + 2.0 * pady - panel_h).max(0.0) };
        self.scroll = self.scroll.clamp(0.0, self.overflow);
        if self.full {
            return self.render_full(w, panel_h, padx, pady);
        }
        let total_h = ((panel_h + 2.0 * MARGIN) * s).ceil() as u32;
        // right-align under the anchor, inside the screen
        let win_w = pw as i32;
        let x = if self.kind==Extra::Island {
            self.right_px-win_w/2
        } else if self.kind.centred() {
            (self.screen_w_px - win_w) / 2 // a window of its own, not under a menu bar item
        } else {
            self.right_px + (MARGIN * s) as i32 - win_w
        };
        let x = x.min(self.screen_w_px - win_w - (4.0 * s) as i32).max((8.0 * s) as i32);
        let x=self.notice_area.map_or(x,|r|if self.kind.is_window() {
            r.left+((r.right-r.left-win_w)/2).max(0)
        }else{(r.right-win_w-(4.*s) as i32).max(r.left)});
        let y = if self.from_dock {let r=self.notice_area.unwrap();(r.bottom-total_h as i32).max(r.top)}else{self.top_px - (7.0 * s) as i32};
        let (mut x,mut y) = self.moved.unwrap_or((x, y));
        // 记忆的屏幕坐标可能来自已拔出的副屏。宽度切换及再次打开都保证标题栏可见。
        if self.kind==Extra::IslandWindow {
            if let Some(area)=self.notice_area{
                x=x.min(area.right-win_w).max(area.left);
                y=top_y.min(area.bottom-total_h as i32).max(area.top);
                if self.moved.is_some(){self.moved=Some((x,y));}
            }
        }
        // Capture once before showing the panel. Reuse this strip on subpages
        // so resizing never feeds a copy of the visible panel into its own lens.
        if control && style.is_none_or(PanelStyle::uses_backdrop) && self.under.is_none() && self.surface.is_none() {
            let max_px = ((room.max(160.).min(if matches!(self.kind,Extra::Ai|Extra::Wifi|Extra::Notifications) {1000.} else {680.})+2.*MARGIN)*s).ceil() as u32;
            let seed_h=match self.kind {
                Extra::Calendar=>total_h,
                Extra::Tray=>total_h.max(max_px.min((340.*s).ceil() as u32)),
                _=>total_h.max(max_px)
            };
            // Store the raw pre-open image. Both opening and live frames
            // must pass through exactly one blur of the same size.
            self.under=Self::raw_under(x,y,pw,if self.from_dock{total_h}else{seed_h});
        }
        if control && (self.glass.is_none() || self.glass_h != panel_h) {
            self.glass=None;
            let blurred=self.under.as_ref().and_then(|bg|{
                let mut pm=Pixmap::new(pw,total_h)?;
                pm.fill(Color::from_rgba8(48,48,52,255));
                gfx::blit_over(&mut pm.as_mut(),bg,0,0);
                gfx::blur(&mut pm,gfx::frost(17.)*s);
                Some(pm)
            });
            self.glass=Self::panel_background(style,blurred.as_ref(),pw,total_h,w,panel_h,s);
            if self.kind==Extra::Calendar && !crate::backdrop::PANEL_LIVE.load(std::sync::atomic::Ordering::Relaxed) && self.glass.is_some() {self.under=None;}
            self.glass_h = panel_h;
            if self.surface.is_none() { self.born = std::time::Instant::now()-std::time::Duration::from_secs_f32(self.resume_ms/1000.); }
        }
        if control && self.overflow==0. && !self.full {
            if let (Some(glass),Some(layer))=(&self.glass,&foreground) {
                if self.surface.as_ref().is_none_or(|sf|sf.w!=pw || sf.h!=total_h) {
                    self.surface=None;
                    self.surface=Surface::new(pw,total_h);
                }
                if let Some(sf)=&mut self.surface {
                    self.spots=spots;
                    self.pos=(x,y);
                    self.view=(s,ox,oy);
                    self.content.placed(&self.spots,(x+(ox*s) as i32,y+(oy*s) as i32),s);
                    let t=if motion() && self.content.motion() && self.moved.is_none() {(self.born.elapsed().as_secs_f32()*1000./PANEL_IN_MS).min(1.)} else {1.};
                    compose_panel(sf,glass,layer,s,t,style.is_some());
                    sf.present(self.hwnd,x,y);
                    self.anim_timer = t < 1.;
                    if t<1. && !self.content.animating() {self.opening_layer=foreground;}
                    return;
                }
            }
        }
        let Some(mut pm)=Pixmap::new(pw,total_h) else {return};
        if let Some(lens) = self.glass.as_ref().filter(|_|control) {
            pm.data_mut().copy_from_slice(lens.data());
        } else {
            // shadow + panel
            if let Some(path) = gfx::rrect(MARGIN * s, MARGIN * s, w * s, panel_h * s, 16.0 * s) {
                if let Some((sh, sx, sy)) = gfx::shadow(&path, 13.0 * s, (0, 0, 0, 0x80)) {
                    pm.draw_pixmap(sx.round() as i32, (sy + 6.0 * s).round() as i32, sh.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
                }
                // clear the panel area so the translucent fill isn't darkened by the shadow under it
                let mut clear = Paint::default();
                clear.blend_mode = tiny_skia::BlendMode::Clear;
                pm.fill_path(&path, &clear, FillRule::Winding, Transform::identity(), None);
                let mut paint = Paint::default();
                paint.set_color(rgba(self.content.panel_fill()));
                paint.anti_alias = true;
                pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
            }
            if let Some(p) = gfx::rrect(MARGIN * s + 0.5 * s, MARGIN * s + 0.5 * s, w * s - s, panel_h * s - s, 15.5 * s) {
                let mut paint = Paint::default();
                paint.set_color(rgba(white(0x2A)));
                paint.anti_alias = true;
                pm.stroke_path(&p, &paint, &Stroke { width: s, ..Default::default() }, Transform::identity(), None);
            }
        }
        let oy = oy - self.scroll;
        let foreground=foreground.filter(|_|self.overflow==0.);
        if foreground.is_none() {
            spots.clear();
            let mut ui = Ui { pm: pm.as_mut(), s, ox, oy, mouse: self.mouse, pressed: self.press, spots: &mut spots, w: cw, fs: s, still: true };
            if self.overflow > 0.0 {
                // clipped to the panel, its edges fading where more is to scroll to
                let (sc, ov) = (self.scroll, self.overflow);
                let fade = [if sc > 0.5 { 18.0 } else { 0.0 }, if sc < ov - 0.5 { 18.0 } else { 0.0 }, 0.0, 0.0];
                let content = &mut self.content;
                ui.layer(-padx, sc - pady + 1.0, w, panel_h - 2.0, 1.0, 1.0, fade, |ui| {
                    content.draw(ui);
                });
            } else {
                self.content.draw(&mut ui);
            }
        }
        self.spots = spots;
        self.view = (s, ox, oy);


        self.pos = (x, y);
        self.content.placed(&self.spots, (x + (ox * s) as i32, y + (oy * s) as i32), s);

        if self.surface.as_ref().is_none_or(|sf| sf.w != pw || sf.h != total_h) {
            self.surface = Surface::new(pw, total_h);
        }
        // opening: fade in and grow from 96% towards the menu bar item (or the middle, for centred panels)
        let t = if motion() && self.content.motion() && self.moved.is_none() { (self.born.elapsed().as_secs_f32() * 1000.0 / PANEL_IN_MS).min(1.0) } else { 1.0 };
        self.anim_timer = t < 1.;
        if t < 1.0 {
            let e = crate::gfx::reveal(t);
            let z = 0.96 + 0.04 * e;
            let ax = if self.kind.centred() || self.kind==Extra::Island { pw as f32 / 2.0 } else { pw as f32 - MARGIN * s };
            let ay = if self.kind.centred() { total_h as f32 / 2.0 } else { MARGIN * s };
            if let Some(mut out) = Pixmap::new(pw, total_h) {
                let paint = PixmapPaint { opacity: e, quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
                out.draw_pixmap(0, 0, pm.as_ref(), &paint, Transform::from_row(z, 0.0, 0.0, z, ax - ax * z, ay - ay * z), None);
                pm = out;
            }
        }
        if let Some(sf) = self.surface.as_mut() {
            if let Some(layer)=foreground {
                if t<1. {
                    let paint=PixmapPaint{opacity:crate::gfx::reveal(t),..Default::default()};
                    pm.draw_pixmap(0,0,layer.as_ref(),&paint,Transform::identity(),None);
                } else {gfx::blit_over(&mut pm.as_mut(),&layer,0,0);}
            }
            let src = &pm.data()[..(pw * total_h * 4) as usize];
            sf.bytes().copy_from_slice(src);
            sf.present(self.hwnd, x, y);
        }
    }

    /// Full screen: an opaque backdrop over the whole monitor, the panel's content scaled up in its middle.
    fn render_full(&mut self, w: f32, panel_h: f32, padx: f32, pady: f32) {
        let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let (pw, ph) = (sw as u32, sh as u32);
        if self.surface.as_ref().is_none_or(|sf| sf.w != pw || sf.h != ph) {
            self.surface = Surface::new(pw, ph);
        }
        let Some(sf) = self.surface.as_mut() else { return };
        sf.pixmap().fill(Color::from_rgba8(0x1C, 0x1C, 0x1E, 0xFF));
        let s0 = self.dpi;
        let fit = fullscreen_scale(sw, sh, w, panel_h, s0);
        let s = if self.kind == crate::menubar::Extra::Settings { fit } else { fit.max(s0) };
        let ox = (sw as f32 / s - w) / 2.0 + padx;
        let oy = (sh as f32 / s - panel_h) / 2.0 + pady;
        self.spots.clear();
        {
            let cw = w - 2.0 * padx;
            let mut ui = Ui { pm: sf.pixmap(), s, ox, oy, mouse: self.mouse, pressed: self.press, spots: &mut self.spots, w: cw, fs: s, still: true };
            self.content.draw(&mut ui);
        }
        self.view = (s, ox, oy);
        self.pos = (0, 0);
        self.content.placed(&self.spots, ((ox * s).round() as i32, (oy * s).round() as i32), s);
        sf.present(self.hwnd, 0, 0);
    }
}

/// Test aid: a full-screen panel over the blurred wallpaper at `w` x `h` DIPs and scale `s`.
#[cfg(test)]
pub fn snapshot_stage(content: &mut dyn Content, w: f32, h: f32, s: f32) -> (u32, u32, Vec<u8>) {
    let (pw, ph) = ((w * s) as u32, (h * s) as u32);
    assert!(content.stage(w, h));
    let back = stage_backdrop(pw, ph);
    let mut pm = (*back).clone();
    let mut spots = Vec::new();
    let mut ui = Ui { pm: pm.as_mut(), s, ox: 0.0, oy: 0.0, mouse: None, pressed: None, spots: &mut spots, w, fs: s, still: true };
    content.draw(&mut ui);
    (pw, ph, pm.data().to_vec())
}

/// Test aid: a glass window the way `render_glass` paints it, over what is on screen in the middle right now.
#[cfg(test)]
pub fn snapshot_glass(content: &mut dyn Content, s: f32) -> (u32, u32, Vec<u8>) {
    let w = content.width() - 2.0 * MARGIN;
    let (padx, pady) = content.padding();
    let panel_h = content.glass().unwrap() + 2.0 * pady;
    let (pw, ph) = (((w + 2.0 * MARGIN) * s).ceil() as u32, ((panel_h + 2.0 * MARGIN) * s).ceil() as u32);
    let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let (x, y) = ((sw - pw as i32) / 2, (sh - ph as i32) / 2);
    let mut pm = Flyout::build_glass(x, y, pw, ph, w, panel_h, s).unwrap();
    let mut spots = Vec::new();
    let mut ui = Ui { pm: pm.as_mut(), s, ox: MARGIN + padx, oy: MARGIN + pady, mouse: None, pressed: None, spots: &mut spots, w: w - 2.0 * padx, fs: s, still: true };
    content.draw(&mut ui);
    // on a mid-grey so the shadow and the rim show
    let mut out = Pixmap::new(pw, ph).unwrap();
    out.fill(Color::from_rgba8(0x80, 0x80, 0x80, 255));
    out.draw_pixmap(0, 0, pm.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    (pw, ph, out.data().to_vec())
}

#[cfg(test)]
pub fn control_preview(content: &mut dyn Content, s: f32) -> (Pixmap,Vec<Spot>) {
    pointer_preview(content,s,None,None)
}

#[cfg(test)]
pub fn pointer_preview(content:&mut dyn Content,s:f32,mouse:Option<(f32,f32)>,pressed:Option<u32>)->(Pixmap,Vec<Spot>) {
    let w = content.width()-2.*MARGIN;
    let (px,py) = content.padding();
    let pw = (content.width()*s).ceil() as u32;
    let mut layer=Pixmap::new(pw,(800.*s) as u32).unwrap();
    let mut spots=Vec::new();
    let mut ui=Ui{pm: layer.as_mut(),s,ox:MARGIN+px,oy:MARGIN+py,
        mouse,pressed,spots:&mut spots,w:w-2.*px,fs:s,still:true};
    let ch=content.draw(&mut ui);
    ui.panel_light(px,py,ch);
    let h=ch+2.*py;
    let ph = ((h+2.*MARGIN)*s).ceil() as u32;
    let mut bg=Pixmap::new(pw,ph).unwrap();
    for (i,p) in bg.data_mut().chunks_exact_mut(4).enumerate() {
        let x=(i as u32%pw) as f32/pw as f32;
        let y=(i as u32/pw) as f32/ph as f32;
        let glow=(1.-((x-0.9).powi(2)+(y-0.17).powi(2))*2.).max(0.).powi(2);
        let blue=(1.-((x-0.14).powi(2)+(y-0.57).powi(2))*2.).max(0.).powi(2);
        p.copy_from_slice(&[(43.+92.*glow+85.*blue) as u8,(26.+39.*glow+47.*blue) as u8,(21.+68.*glow+8.*blue) as u8,255]);
    }
    let mut pm=Flyout::panel_background(content.island_style(),Some(&bg),pw,ph,w,h,s).unwrap();
    gfx::blit_over(&mut pm.as_mut(),&layer,0,0);
    (pm,spots)
}

/// Test aid: paint a panel the way `Flyout::render` does, on a dark backdrop, and return (w, h, BGRA).
#[cfg(test)]
pub fn snapshot(content: &mut dyn Content, s: f32) -> (u32, u32, Vec<u8>) {
    let w = content.width() - 2.0 * MARGIN;
    let (padx, pady) = content.padding();
    let cw = w - 2.0 * padx;
    let pw = ((w + 2.0 * MARGIN) * s).ceil() as u32;
    let mut spots = Vec::new();
    let mut scratch = Pixmap::new(pw, (1200.0 * s) as u32).unwrap();
    let ch = {
        let mut ui = Ui { pm: scratch.as_mut(), s, ox: MARGIN + padx, oy: MARGIN + pady, mouse: None, pressed: None, spots: &mut spots, w: cw, fs: s, still: true };
        content.draw(&mut ui)
    };
    let panel_h = ch + 2.0 * pady;
    let ph = ((panel_h + 2.0 * MARGIN) * s).ceil() as u32;
    let mut pm = Pixmap::new(pw, ph).unwrap();
    pm.fill(Color::from_rgba8(0x40, 0x30, 0x28, 255));
    if let Some(style)=content.island_style(){
        // 只用合成色块作为测试背景，不能采集正在运行的桌面或其他应用内容。
        let mut background=pm.clone();
        for (i,pixel) in background.data_mut().chunks_exact_mut(4).enumerate(){
            let u=(i%pw as usize) as f32/pw as f32;
            let v=(i/pw as usize) as f32/ph as f32;
            let glow=(1.-((u-0.16).powi(2)+(v-0.43).powi(2))*2.6).max(0.);
            pixel.copy_from_slice(&[(62.+130.*glow) as u8,(52.+34.*glow) as u8,(38.+56.*v) as u8,255]);
        }
        let plate=Flyout::panel_background(Some(style),Some(&background),pw,ph,w,panel_h,s).unwrap();
        gfx::blit_over(&mut pm.as_mut(),&plate,0,0);
    }else if let Some(path) = gfx::rrect(MARGIN * s, MARGIN * s, w * s, panel_h * s, 16.0 * s) {
        let mut paint = Paint::default();
        paint.set_color(rgba(content.panel_fill()));
        paint.anti_alias = true;
        pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
    let mut ui = Ui { pm: pm.as_mut(), s, ox: MARGIN + padx, oy: MARGIN + pady, mouse: None, pressed: None, spots: &mut spots, w: cw, fs: s, still: true };
    content.draw(&mut ui);
    (pw, ph, pm.data().to_vec())
}


#[cfg(test)]
#[test]
fn smooth_labels_measure_the_text_that_is_drawn() {
    for s in [1.0, 1.25, 1.5, 2.0] {
        let mut pm = Pixmap::new(500, 80).unwrap();
        let mut spots = Vec::new();
        let mut ui = Ui { pm: pm.as_mut(), s, ox: 0.0, oy: 0.0, mouse: None, pressed: None, spots: &mut spots, w: 200.0, fs: s, still: true };
        let chip = "开发工具";
        assert_eq!(ui.smooth_label_mid(8.0, 14.0, chip, 14.0, white(255), None), ui.smooth_label_width(chip, 14.0));
        let limit = ui.smooth_label_width("应用 A…", 17.0);
        assert_eq!(ui.smooth_label_mid(0.0, 14.0, "应用 ABCDEFG", 17.0, white(255), Some(limit)), limit);
    }
}

#[cfg(test)]
mod glass_bench {
    /// How long cutting Spotlight's glass takes at its tallest (it is re-cut every frame while it grows).
    #[test]
    #[ignore]
    fn glass_cut_time() {
        let s = 1.25;
        let (w, h) = (660.0, 400.0);
        let (pw, ph) = (((w + 2.0 * super::MARGIN) * s) as u32, ((h + 2.0 * super::MARGIN) * s) as u32);
        let t = std::time::Instant::now();
        let under = super::Flyout::glass_under(400, 300, pw, ph, s).unwrap();
        let cap = t.elapsed();
        let _ = super::Flyout::glass_body(&under, pw, ph, w, 60.0, s); // the shadow's base, once
        let t = std::time::Instant::now();
        for k in 0..20 {
            let _ = super::Flyout::glass_body(&under, pw, ph, w, 60.0 + k as f32 * 17.0, s);
        }
        println!("capture+blur {:?}, cut {:?} per frame", cap, t.elapsed() / 20);
        let (gx, gy, gw, gh, r) = (super::MARGIN * s, super::MARGIN * s, w * s, 300.0 * s, super::GLASS_R * s);
        let t = std::time::Instant::now();
        let _ = crate::gfx::rrect_shadow(gx, gy, gw, gh, r, 12.0 * s, (0, 0, 0, 0x70));
        println!("shadow {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let (mut g, _, _) = crate::gfx::liquid_glass(&under, gx, gy, gw, gh, r, 16.0 * s, (0.0, 0.0), (0.0, 0.0)).unwrap();
        println!("lens {:?}", t.elapsed());
        let t = std::time::Instant::now();
        crate::gfx::white_wash(&mut g, gy, gh, 0x20, 0x0E);
        println!("wash {:?}", t.elapsed());
    }
}
