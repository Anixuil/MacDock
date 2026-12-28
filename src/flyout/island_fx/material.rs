//! 背景在显示前取一次。折射与模糊在后台按最终尺寸准备，动画只裁切与合成已完成的底图。
//! 每个弹层至多一个正在生成和一个待处理的请求。新设置替代尚未开始的旧请求。
use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex,
};
use windows::Win32::Foundation::{LPARAM, WPARAM};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Key {
    pub(super) style: PanelStyle,
    pub(super) dpi: f32,
    pub(super) w: u32,
    pub(super) h: u32,
    optics: [u8; 8],
    live: bool,
    pos: (i32, i32),
}

impl Key {
    pub(super) fn radius(self) -> f32 {
        (if self.style.material == Material::Liquid {
            GLASS_R
        } else {
            17.
        }) * self.dpi
    }
    fn new(style: PanelStyle, dpi: f32, w: u32, h: u32, pos: (i32, i32)) -> Self {
        let live = style.uses_backdrop() && crate::backdrop::PANEL_LIVE.load(Ordering::Relaxed);
        Self {
            style,
            dpi,
            w,
            h,
            pos,
            live,
            optics: gfx::material(),
        }
    }
    // 位图只有无字的玻璃和阴影。九宫格合成允许沿用旧尺寸，直至新底图就绪。
    fn may_reuse(self, next: Self) -> bool {
        self.dpi == next.dpi && (!self.live || next.live)
    }
}

impl Visual {
    pub(in crate::flyout) fn material_dirty(&self, style: Option<PanelStyle>, dpi: f32) -> bool {
        self.style.is_none_or(|old| {
            Some(old.style) != style
                || old.dpi != dpi
                || old.optics != gfx::material()
                || old.live
                    != (old.style.uses_backdrop() && crate::backdrop::PANEL_LIVE.load(Ordering::Relaxed))
        })
    }
}

struct Request {
    key: Key,
    serial: u64,
    raw: Option<Arc<Pixmap>>,
}

struct Reply {
    key: Key,
    serial: u64,
    plate: Option<Pixmap>,
}

#[derive(Default)]
struct Mailbox {
    latest: Mutex<Option<Request>>,
    result: Mutex<Option<Reply>>,
    closed: AtomicBool,
}

#[derive(Default)]
pub(super) struct Worker {
    sender: Option<mpsc::SyncSender<()>>,
    mailbox: Option<Arc<Mailbox>>,
    serial: u64,
    pending: bool,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(mail) = self.mailbox.take() {
            mail.closed.store(true, Ordering::Release);
            mail.latest.lock().unwrap_or_else(|e| e.into_inner()).take();
            mail.result.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
}

impl Worker {
    fn start(&mut self, hwnd: HWND) -> bool {
        if self.sender.is_some() {
            return true;
        }
        let mailbox = Arc::new(Mailbox::default());
        let thread_mail = mailbox.clone();
        let dest = hwnd.0 as isize;
        let (tx, rx) = mpsc::sync_channel(1);
        if std::thread::Builder::new()
            .name("island-material".into())
            .spawn(move || {
                #[cfg(not(test))]
                let com = unsafe {
                    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
                    CoInitializeEx(None, COINIT_MULTITHREADED).is_ok()
                };
                while rx.recv().is_ok() {
                    let request = thread_mail
                        .latest
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                    let Some(request) = request else { continue };
                    if thread_mail.closed.load(Ordering::Acquire) {
                        break;
                    }
                    let reply = Reply {
                        serial: request.serial,
                        key: request.key,
                        plate: render(request.key, request.raw.as_deref()),
                    };
                    let mut slot = thread_mail.result.lock().unwrap_or_else(|e| e.into_inner());
                    if thread_mail.closed.load(Ordering::Acquire) {
                        break;
                    }
                    *slot = Some(reply);
                    drop(slot);
                    // 只唤醒 UI。结果仍归发起请求的窗口所有，句柄被复用时不会泄漏图像。
                    unsafe {
                        let _ =
                            PostMessageW(HWND(dest as _), crate::flyout::WM_FLY_DATA, WPARAM(0), LPARAM(0));
                    }
                }
                #[cfg(not(test))]
                if com {
                    unsafe {
                        windows::Win32::System::Com::CoUninitialize();
                    }
                }
            })
            .is_err()
        {
            return false;
        }
        self.mailbox = Some(mailbox);
        self.sender = Some(tx);
        true
    }

    fn request(&mut self, hwnd: HWND, key: Key, raw: Option<Arc<Pixmap>>) {
        if !self.start(hwnd) {
            return;
        }
        let (Some(mail), Some(sender)) = (&self.mailbox, &self.sender) else {
            return;
        };
        self.serial = self.serial.wrapping_add(1);
        // 窗口关闭或显示来源变化时，不能让退役的图像滞留到下一次取件。
        mail.result.lock().unwrap_or_else(|e| e.into_inner()).take();
        *mail.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(Request {
            key,
            serial: self.serial,
            raw,
        });
        self.pending = !matches!(sender.try_send(()), Err(mpsc::TrySendError::Disconnected(_)));
    }

    fn take(&mut self, key: Key) -> Option<Pixmap> {
        let reply = self
            .mailbox
            .as_ref()?
            .result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()?;
        if reply.serial != self.serial {
            return None;
        }
        self.pending = false;
        if reply.key != key {
            return None;
        }
        reply.plate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Key {
        Key::new(
            PanelStyle::read(&serde_json::json!({"panel_material":2})),
            1.,
            140,
            96,
            (10, 0),
        )
    }

    #[test]
    fn changing_size_can_reuse_glass_but_disabling_live_background_or_changing_scale_cannot() {
        let old = Key { live: true, ..key() };
        assert!(old.may_reuse(Key { h: 200, ..old }));
        assert!(!old.may_reuse(Key { live: false, ..old }));
        assert!(!old.may_reuse(Key { dpi: 1.25, ..old }));
    }

    #[test]
    fn queued_plates_use_the_latest_request_and_release_held_pixels_on_teardown() {
        // A single-slot channel with no consumer makes the out-of-order callbacks deterministic.
        let mail = Arc::new(Mailbox::default());
        let (tx, rx) = mpsc::sync_channel(1);
        let mut worker = Worker {
            sender: Some(tx),
            mailbox: Some(mail.clone()),
            ..Default::default()
        };
        let old = key();
        let new = Key {
            pos: (-120, 72),
            ..old
        };
        let raw = Arc::new(Pixmap::new(4, 4).unwrap());
        worker.request(HWND::default(), old, Some(raw.clone()));
        assert_eq!(Arc::strong_count(&raw), 2);
        worker.request(HWND::default(), new, None);
        assert_eq!(Arc::strong_count(&raw), 1);
        assert!(rx.try_recv().is_ok() && rx.try_recv().is_err());
        let request = mail.latest.lock().unwrap().take().unwrap();
        assert!(request.key == new);
        let deliver = |serial, key| {
            *mail.result.lock().unwrap() = Some(Reply {
                serial,
                key,
                plate: Pixmap::new(4, 4),
            });
        };
        deliver(request.serial - 1, old);
        assert!(worker.take(new).is_none() && worker.pending);
        deliver(request.serial, new);
        assert!(worker.take(new).is_some() && !worker.pending);
        worker.request(HWND::default(), old, Some(raw.clone()));
        deliver(worker.serial, old);
        drop(worker);
        assert!(mail.closed.load(Ordering::Acquire));
        assert_eq!(Arc::strong_count(&raw), 1);
        assert!(mail.result.lock().unwrap().is_none());
    }
}

/// 即使玻璃尚未准备好，第一帧也有可读的底色。不会借用旧页面的文字或拍到当前弹层。
fn initial(k: Key) -> Option<Pixmap> {
    let mut plate = Pixmap::new(k.w, k.h)?;
    let m = MARGIN * k.dpi;
    let panel = gfx::rrect(m, m, k.w as f32 - 2. * m, k.h as f32 - 2. * m, k.radius())?;
    let mut pen = tiny_skia::Paint {
        anti_alias: true,
        ..Default::default()
    };
    pen.set_color(crate::flyout::rgba(k.style.fill));
    plate.fill_path(
        &panel,
        &pen,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );
    Some(plate)
}

fn render(k: Key, source: Option<&Pixmap>) -> Option<Pixmap> {
    let start = crate::frame_stats::now_us();
    let mut scene = None;
    if k.style.uses_backdrop() {
        let mut under = if let Some(raw) = source {
            let mut image = Pixmap::new(k.w, k.h)?;
            image.fill(Color::from_rgba8(48, 48, 52, 255));
            gfx::blit_over(&mut image.as_mut(), raw, 0, 0);
            image
        } else {
            // 静态模式只用壁纸。测试完全使用内存中的合成色，禁止读取用户的壁纸或桌面。
            #[cfg(not(test))]
            let image = gfx::widget_wallpaper(k.pos, k.w, k.h)?;
            #[cfg(test)]
            let image = super::synthetic_background(k.pos, k.w, k.h)?;
            image
        };
        crate::frame_stats::since("island_background", 0, start);
        let begin = crate::frame_stats::now_us();
        gfx::blur(&mut under, gfx::frost(17.) * k.dpi);
        crate::frame_stats::since("island_blur", 0, begin);
        scene = Some(under);
    }
    let begin = crate::frame_stats::now_us();
    let result = Flyout::panel_background(
        Some(k.style),
        scene.as_ref(),
        k.w,
        k.h,
        k.w as f32 / k.dpi - 2. * MARGIN,
        k.h as f32 / k.dpi - 2. * MARGIN,
        k.dpi,
    );
    crate::frame_stats::since("island_refraction", 0, begin);
    result
}

impl Flyout {
    pub(super) fn update_island_material(
        &mut self,
        fx: &mut Visual,
        style: PanelStyle,
        size: (u32, u32),
        animate: bool,
        at: Instant,
    ) -> bool {
        let k = Key::new(style, self.dpi, size.0, size.1, self.pos);
        let old = fx.style;
        let changed = old != Some(k) || self.glass.is_none();
        let immediate = !animate || theme::high_contrast();
        let mut ready = None;
        if changed {
            if let Some((key, background)) = fx.resumed_plate.take() {
                if key.may_reuse(k) && !immediate {
                    self.glass = Some(background);
                } else {
                    fx.settle_layout |= key.dpi != k.dpi;
                    fx.seed = None;
                }
            }
            if fx.live != k.live {
                fx.live = k.live;
                if k.live {
                    #[cfg(not(test))]
                    crate::backdrop::PanelFeed::arm(self.hwnd);
                } else {
                    self.feed = Default::default();
                    unsafe {
                        let _ = KillTimer(self.hwnd, crate::backdrop::PANEL_TIMER);
                    }
                    fx.seed = None;
                }
            }
            if !k.live || fx.last_backdrop.is_some_and(|pos| pos != self.pos) {
                fx.seed = None;
            }
            if k.live && self.surface.is_none() && fx.last_backdrop.is_none() {
                let begin = crate::frame_stats::now_us();
                #[cfg(not(test))]
                let capture = Self::raw_under(self.pos.0, self.pos.1, k.w, k.h);
                #[cfg(test)]
                let capture = super::synthetic_background(k.pos, k.w, k.h);
                fx.seed = capture.map(Arc::new);
                crate::frame_stats::since("island_capture", 0, begin);
            }
            fx.last_backdrop = Some(self.pos);
            fx.style = Some(k);
            self.island_style = Some(style);
            let fresh = self.glass.is_none() || immediate || old.is_some_and(|o| !o.may_reuse(k));
            if fresh {
                // 明确撤销实时取景、换屏缩放或高对比度不能借用原来的像素。
                fx.previous = None;
                fx.skin.jump(1.);
                fx.plate_radius = k.radius();
                self.glass = initial(k);
            } else if old.is_some_and(|o| o.style.light != style.light) {
                // 前景配色已从本帧开始翻转。不能等壁纸线程返回后才调整底色的明度。
                if let Some(tinted) = initial(k) {
                    fx.previous = self.glass.replace(tinted);
                    fx.previous_radius = fx.plate_radius;
                    fx.plate_radius = k.radius();
                    fx.skin.jump(0.);
                    fx.skin.retarget(1., STYLE_MS, false, at);
                }
            }
            if theme::high_contrast() {
                fx.worker = Default::default();
                return self.glass.is_some();
            }
            if !cfg!(test) {
                fx.worker.request(self.hwnd, k, fx.seed.clone());
            }
            #[cfg(test)]
            {
                // 隐藏窗口的测试不启动后台采集。渲染样例显式使用合成场景。
                if std::env::var_os("WINDOCK_ISLAND_PREVIEW").is_some() || fx.synthetic {
                    if let Some(image) = render(k, fx.seed.as_deref()) {
                        if fresh || old.is_some_and(|o| o.style.light != style.light) {
                            self.glass = Some(image);
                        } else {
                            ready = Some(image);
                        }
                    }
                }
            }
        }
        // 旧底图混合期间，后台结果留在单槽邮箱，最后一次请求获胜。
        if immediate || !fx.skin.running(at) {
            ready = ready.or_else(|| fx.worker.take(k));
        }
        if let Some(image) = ready {
            if !immediate && self.glass.is_some() {
                fx.previous = self.glass.take();
                fx.previous_radius = fx.plate_radius;
                fx.skin.jump(0.);
                fx.skin.retarget(1., STYLE_MS, false, at);
            }
            fx.plate_radius = k.radius();
            self.glass = Some(image);
        }
        if !fx.skin.running(at) {
            fx.previous = None;
        }
        self.glass.is_some()
    }

    pub(in crate::flyout) fn refresh_island_glass(&mut self) {
        let Some(fx) = self.island_fx.as_mut() else { return };
        let Some(k) = fx.style else { return };
        if !k.live || fx.worker.pending || fx.active(motion::now()) || self.content.animating() {
            return;
        }
        if !crate::backdrop::PANEL_LIVE.load(Ordering::Relaxed) {
            self.request_frame();
            return;
        }
        if crate::frame_pacing::decorations_reduced()
            && self
                .last_glass
                .is_some_and(|(last, _, _, _)| last.elapsed().as_millis() < 150)
        {
            return;
        }
        #[cfg(not(test))]
        if let Some(raw) = self.feed.frame(self.hwnd, self.pos, k.w, k.h, fx.seed.as_deref()) {
            self.last_glass = Some((Instant::now(), self.pos, k.w, k.h));
            fx.worker.request(self.hwnd, k, Some(Arc::new(raw)));
        }
    }
}
