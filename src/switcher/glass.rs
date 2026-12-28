//! Only the active Alt+Tab session may present a captured desktop background.

use super::{finish_glass, gfx, post, Pixmap, WM_SW_GLASS};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, Thread};

const CAPTURING: u8 = 0;
const VISIBLE: u8 = 1;
const CLOSED: u8 = 2;

/// 一轮切换共享同一个背景。面板出现后不能再截屏，但允许此前的截图完成模糊。
pub(super) struct GlassJob {
    session: usize,
    pos: (i32, i32),
    size: (u32, u32),
    scale: f32,
    panel: (f32, f32, f32, f32),
    phase: AtomicU8,
    pixels: OnceLock<Pixmap>,
}

impl GlassJob {
    fn new(
        session: usize,
        pos: (i32, i32),
        size: (u32, u32),
        scale: f32,
        panel: (f32, f32, f32, f32),
    ) -> Self {
        Self {
            session,
            pos,
            size,
            scale,
            panel,
            phase: AtomicU8::new(CAPTURING),
            pixels: OnceLock::new(),
        }
    }

    /// 单个后台线程最多保留一份待处理请求，连按时只保留最新一轮。
    pub(super) fn start(
        session: usize,
        pos: (i32, i32),
        size: (u32, u32),
        scale: f32,
        panel: (f32, f32, f32, f32),
    ) -> Option<Arc<Self>> {
        static PENDING: Mutex<Option<Arc<GlassJob>>> = Mutex::new(None);
        static WORKER: OnceLock<Option<Thread>> = OnceLock::new();
        let worker = WORKER
            .get_or_init(|| {
                thread::Builder::new()
                    .name("switcher-glass".into())
                    .spawn(|| loop {
                        thread::park();
                        let next = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
                        if let Some(job) = next {
                            job.run();
                        }
                    })
                    .ok()
                    .map(|handle| handle.thread().clone())
            })
            .as_ref()?;
        let request = Arc::new(Self::new(session, pos, size, scale, panel));
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(request.clone());
        worker.unpark();
        Some(request)
    }

    pub(super) fn showing(&self) {
        let _ =
            self.phase
                .compare_exchange(CAPTURING, VISIBLE, Ordering::AcqRel, Ordering::Acquire);
    }

    pub(super) fn cancel(&self) {
        self.phase.store(CLOSED, Ordering::Release);
    }

    pub(super) fn image(&self, session: usize, size: (u32, u32)) -> Option<&Pixmap> {
        if self.session != session
            || self.size != size
            || self.phase.load(Ordering::Acquire) == CLOSED
        {
            return None;
        }
        self.pixels.get()
    }

    fn run(&self) {
        if self.phase.load(Ordering::Acquire) != CAPTURING {
            return;
        }
        let Some(mut under) = gfx::capture_screen(self.pos.0, self.pos.1, self.size.0, self.size.1)
        else {
            return;
        };
        // 截图跨过首帧时可能已经包含面板自身，舍弃它避免画面重影。
        if self.phase.load(Ordering::Acquire) != CAPTURING {
            return;
        }
        gfx::blur(&mut under, 30.0 * self.scale);
        if self.phase.load(Ordering::Acquire) == CLOSED {
            return;
        }
        if let Some(image) = finish_glass(&under, self.scale, self.panel) {
            if self.phase.load(Ordering::Acquire) != CLOSED && self.pixels.set(image).is_ok() {
                post(WM_SW_GLASS, self.session);
            }
        }
    }
}

#[test]
fn background_is_scoped_to_session_and_layout() {
    let job = GlassJob::new(3, (0, 0), (8, 4), 1., (0., 0., 8., 4.));
    job.showing();
    assert!(job.image(3, (8, 4)).is_none());
    assert!(job.pixels.set(Pixmap::new(8, 4).unwrap()).is_ok());
    assert!(job.image(3, (8, 4)).is_some());
    assert!(job.image(3, (4, 8)).is_none());
    assert!(job.image(5, (8, 4)).is_none());
    job.cancel();
    job.showing();
    assert!(job.image(3, (8, 4)).is_none());
}
