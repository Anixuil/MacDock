//! 在当前动画完全覆盖恢复区域后才让目标在其下方恢复。整个准备过程只轮询，不阻塞输入线程。
//! 背景只属于当前一次操作，不能成为窗口快照、写入缓存或在下次手势复用。

use super::{
    hwnd_of, live_frame::LiveFrame, restore_bounds, same_app_window, virtual_screen,
    visible_content, window_rect, Anim, Genie, Then, R,
};
use crate::{gfx, shell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::task::Poll;
use std::time::{Duration, Instant};
use tiny_skia::Pixmap;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowDisplayAffinity, IsIconic, IsWindowVisible,
};

const BACKGROUND_WAIT: Duration = Duration::from_millis(32);
const PRESENT_WAIT: Duration = Duration::from_millis(34);
const MAX_PIXELS: f64 = 9_000_000.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RevealStep {
    Wait,
    Animate,
    Fallback,
    Retire,
}

enum State {
    Capturing(mpsc::Receiver<Pixmap>),
    Submitted {
        at: Instant,
        syncs: u8,
    },
    Restoring {
        at: Instant,
        visible_since: Option<Instant>,
    },
}

pub(super) struct EarlyRestore {
    pub(super) bounds: R,
    state: State,
    attempts: u8,
    live_origin: Option<(i32, i32)>,
    live: Option<LiveFrame>,
    pub(super) updated: Option<Arc<Pixmap>>,
    pub(super) reclose: bool,
}

fn covers(outer: R, inner: R) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.right() >= inner.right()
        && outer.bottom() >= inner.bottom()
}

/// 计算截图、系统恢复矩形及阴影的并集。跨显示器迁移或明显改变了尺寸时不能提前还原。
fn cover_bounds(snap: R, placement: R, desktop: R, padding: f64) -> Option<R> {
    if [
        snap.x - placement.x,
        snap.y - placement.y,
        snap.right() - placement.right(),
        snap.bottom() - placement.bottom(),
    ]
    .iter()
    .any(|d| !d.is_finite() || d.abs() > 96.)
    {
        return None;
    }
    let expanded = snap.union(&placement).grow(padding.clamp(16., 96.));
    let x = expanded.x.floor().max(desktop.x);
    let y = expanded.y.floor().max(desktop.y);
    let w = expanded.right().ceil().min(desktop.right()) - x;
    let h = expanded.bottom().ceil().min(desktop.bottom()) - y;
    let r = R { x, y, w, h };
    (w >= 80.
        && h >= 60.
        && w <= 8192.
        && h <= 8192.
        && w * h <= MAX_PIXELS
        && covers(r, snap)
        && covers(r, placement))
    .then_some(r)
}

fn capture(bounds: R, previous: HWND, target: HWND, pid: u32) -> Option<mpsc::Receiver<Pixmap>> {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return None;
    }
    struct Permit;
    impl Drop for Permit {
        fn drop(&mut self) {
            BUSY.store(false, Ordering::Release);
        }
    }
    let permit = Permit;
    let (tx, rx) = mpsc::sync_channel(1);
    let (from, key) = (previous.0 as isize, target.0 as isize);
    std::thread::Builder::new()
        .name("restore-background".into())
        .spawn(move || {
            let _permit = permit;
            let valid = || unsafe {
                GetForegroundWindow() == hwnd_of(from)
                    && shell::window_pid(hwnd_of(key)) == pid
                    && IsIconic(hwnd_of(key)).as_bool()
            };
            if !valid() {
                return;
            }
            let Some(image) = gfx::capture_screen(
                bounds.x as i32,
                bounds.y as i32,
                bounds.w as u32,
                bounds.h as u32,
            ) else {
                return;
            };
            if valid()
                && image
                    .data()
                    .chunks_exact(4)
                    .step_by(509)
                    .any(|pixel| pixel[..3] != [0, 0, 0])
            {
                let _ = tx.try_send(image);
            }
        })
        .ok()?;
    Some(rx)
}

fn display_allowed(hwnd: HWND) -> bool {
    let mut affinity = 0;
    unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity).is_err() || affinity == 0 }
}

fn submitted_ready(accepted: bool, presented: Option<bool>, syncs: u8) -> bool {
    accepted && syncs > 0 && (presented == Some(true) || (presented.is_none() && syncs >= 2))
}

fn refresh_due(attempts: u8, visible: Duration, progress: f64) -> bool {
    let threshold = match attempts {
        0 => 32,
        1 => 145,
        _ => return false,
    };
    progress < 0.60 && visible >= Duration::from_millis(threshold)
}

// 标题栏和最大化还原时，系统外框与 DWM 可见边界可能相差几个像素。
// 只能在图像仍靠近图标时修正，用户已能看到大部分窗口后就直接交给真实界面。
fn fitted_window(expected: R, actual: RECT, progress: f64) -> Option<R> {
    if super::matches_frame(expected, actual) {
        return Some(expected);
    }
    let window = R {
        x: actual.left as f64,
        y: actual.top as f64,
        w: f64::from(actual.right) - f64::from(actual.left),
        h: f64::from(actual.bottom) - f64::from(actual.top),
    };
    let delta = [
        window.x - expected.x,
        window.y - expected.y,
        window.right() - expected.right(),
        window.bottom() - expected.bottom(),
    ];
    (progress <= 0.25 && delta.iter().all(|d| d.abs() <= 48.)).then_some(window)
}

impl EarlyRestore {
    pub(super) fn prepare(
        target: HWND,
        pid: u32,
        previous: HWND,
        win: R,
        margin: f64,
    ) -> Option<Self> {
        if target.is_invalid()
            || previous.is_invalid()
            || previous == target
            || pid == 0
            || pid == std::process::id()
            || !unsafe { IsIconic(target).as_bool() }
            || !display_allowed(previous)
            || !display_allowed(target)
        {
            return None;
        }
        let bounds = cover_bounds(win, restore_bounds(target)?, virtual_screen(), margin)?;
        let state = State::Capturing(capture(bounds, previous, target, pid)?);
        Some(Self {
            bounds,
            state,
            attempts: 0,
            live_origin: None,
            live: None,
            updated: None,
            reclose: false,
        })
    }

    pub(super) fn composed(&mut self) {
        if let State::Submitted { syncs, .. } = &mut self.state {
            *syncs = syncs.saturating_add(1);
        }
    }

    pub(super) fn active(&self) -> bool {
        matches!(self.state, State::Restoring { .. })
    }

    pub(super) fn cancel_refresh(&mut self) {
        self.live = None;
        self.attempts = 0;
        self.live_origin = None;
    }

    fn covers_window(&self, rect: RECT) -> bool {
        covers(
            self.bounds,
            R {
                x: rect.left as f64,
                y: rect.top as f64,
                w: f64::from(rect.right) - f64::from(rect.left),
                h: f64::from(rect.bottom) - f64::from(rect.top),
            },
        )
    }

    /// 只在当前目标持有前台且几何位置符合时允许透出。改选或移出覆盖区时立即结束本轮。
    fn refresh(&mut self, a: &mut Anim, elapsed: Duration, now: Instant) -> RevealStep {
        self.live_origin = None;
        let fg = unsafe { GetForegroundWindow() };
        let at_front = fg == a.target;
        if a.superseded(fg)
            || (!at_front && !fg.is_invalid() && fg != a.previous_front && !a.includes(fg))
        {
            return RevealStep::Retire;
        }
        let visible = visible_content(a.target);
        if a.restore && self.reclose && !visible && unsafe { IsIconic(a.target).as_bool() } {
            // 系统先收起而用户又改选展开。重新发出一次有效请求，不让已消耗的 done 丢掉最后意图。
            if a.target_valid() {
                self.reclose = false;
                self.state = State::Restoring {
                    at: now,
                    visible_since: None,
                };
                a.done = Then::Nothing;
                shell::activate(a.target);
                return RevealStep::Animate;
            }
            return RevealStep::Retire;
        }
        if a.restore
            && a.landing
                .retry_focus(elapsed, !at_front && fg == a.previous_front, visible)
        {
            shell::activate_visible(a.target, a.target_pid);
        }
        if !visible || !at_front {
            if a.restore && a.landing.observed_target() && !self.reclose {
                return RevealStep::Retire;
            }
            if !at_front && !fg.is_invalid() && same_app_window(a.target, fg) {
                return RevealStep::Retire;
            }
            return RevealStep::Animate;
        }
        let Some(real) = window_rect(a.target).filter(|&r| self.covers_window(r)) else {
            return RevealStep::Retire;
        };
        let progress = a.head.time / a.duration.max(0.001);
        let item = &mut a.items[0];
        if !super::matches_frame(item.win, real) {
            let Some(corrected) = fitted_window(item.win, real, progress) else {
                return RevealStep::Retire;
            };
            item.win = corrected;
            a.looks[0] = super::look_of(corrected);
            self.cancel_refresh();
            self.updated = None;
        }
        let State::Restoring { at, visible_since } = &mut self.state else {
            return RevealStep::Fallback;
        };
        let visible_age = now.saturating_duration_since(*visible_since.get_or_insert(now));
        let _ = a.landing.step(now, *at, true, true);
        if !a.landing.ready_to_reveal() {
            return RevealStep::Animate;
        }
        self.live_origin = Some((real.left, real.top));
        if !a.restore {
            return RevealStep::Animate;
        }
        if self.updated.is_none()
            && self.live.is_none()
            && refresh_due(self.attempts, visible_age, progress)
        {
            self.attempts += 1;
            self.live = LiveFrame::start(a.target, a.target_pid, item.win, &item.img);
        }
        if let Some(job) = self.live.as_mut() {
            if let Poll::Ready(image) = job.poll() {
                self.live = None;
                if progress < 0.71 {
                    self.updated = image;
                }
                if super::diagnostics() {
                    super::log_stats(format!(
                        "restore content attempt {} updated={} after {:.2}ms",
                        self.attempts,
                        self.updated.is_some(),
                        elapsed.as_secs_f64() * 1000.
                    ));
                }
            }
        }
        RevealStep::Animate
    }
}

impl Genie {
    /// 只有遮罩的可见提交已确认、目标仍为原窗口且用户没有改选，才提前激活。
    pub(super) fn advance_restore(&mut self, a: &mut Anim) -> RevealStep {
        let Some(mut early) = a.early.take() else {
            return RevealStep::Animate;
        };
        let now = Instant::now();
        let active = early.active();
        let Some(gpu) = self.gpu.as_mut() else {
            a.early = Some(early);
            return if active {
                RevealStep::Retire
            } else {
                RevealStep::Animate
            };
        };
        if !active
            && (!a.restore
                || a.previous_front != unsafe { GetForegroundWindow() }
                || !unsafe { IsIconic(a.target).as_bool() })
        {
            gpu.clear_restore_background();
            return if a.restore {
                RevealStep::Retire
            } else {
                RevealStep::Animate
            };
        }
        let step = match &early.state {
            State::Capturing(rx) => match rx.try_recv() {
                Ok(image) => {
                    let pos = (early.bounds.x as i32, early.bounds.y as i32);
                    if gpu.set_restore_background(&image, pos).is_err() {
                        RevealStep::Fallback
                    } else {
                        self.draw_set(&a.items, &a.looks, 1., a.icon, 1., a.pour);
                        early.state = State::Submitted {
                            at: Instant::now(),
                            syncs: 0,
                        };
                        RevealStep::Wait
                    }
                }
                Err(mpsc::TryRecvError::Empty)
                    if now.saturating_duration_since(a.start) < BACKGROUND_WAIT =>
                {
                    RevealStep::Wait
                }
                Err(_) => RevealStep::Fallback,
            },
            State::Submitted { at, syncs } => {
                let accepted = gpu.has_restore_background()
                    && gpu.submitted()
                    && unsafe { IsWindowVisible(gpu.hwnd).as_bool() };
                if submitted_ready(accepted, gpu.presented(), *syncs) {
                    let safe = restore_bounds(a.target).is_some_and(|r| covers(early.bounds, r))
                        && a.target_valid()
                        && unsafe { GetForegroundWindow() } == a.previous_front;
                    if safe {
                        a.done = Then::Nothing;
                        early.state = State::Restoring {
                            at: now,
                            visible_since: None,
                        };
                        shell::activate(a.target);
                        if super::diagnostics() {
                            super::log_stats(format!(
                                "restore requested under cover {:.2}ms after overlay",
                                a.start.elapsed().as_secs_f64() * 1000.
                            ));
                        }
                        RevealStep::Animate
                    } else {
                        RevealStep::Fallback
                    }
                } else if !accepted || now.saturating_duration_since(*at) >= PRESENT_WAIT {
                    RevealStep::Fallback
                } else {
                    RevealStep::Wait
                }
            }
            State::Restoring { at, .. } => {
                if !gpu.has_restore_background() || !gpu.submitted() {
                    RevealStep::Retire
                } else {
                    early.refresh(a, now.saturating_duration_since(*at), now)
                }
            }
        };
        if step == RevealStep::Fallback {
            if super::diagnostics() {
                super::log_stats("restore using endpoint handoff".into());
            }
            if let Some(gpu) = &mut self.gpu {
                gpu.clear_restore_background();
            }
            return RevealStep::Animate;
        }
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.set_live_reveal(early.live_origin);
        }
        a.early = Some(early);
        step
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_clients_get_one_retry_but_no_late_frame_replacement() {
        let age = Duration::from_millis;
        assert!(!refresh_due(0, age(12), 0.02));
        assert!(refresh_due(0, age(48), 0.10));
        assert!(!refresh_due(1, age(90), 0.20));
        assert!(refresh_due(1, age(155), 0.35));
        assert!(!refresh_due(2, age(200), 0.45));
        assert!(!refresh_due(1, age(325), 0.68));
    }

    #[test]
    fn only_correct_early_small_frame_insets() {
        let saved = R {
            x: 0.,
            y: 0.,
            w: 1000.,
            h: 800.,
        };
        let actual = RECT {
            left: 14,
            top: 0,
            right: 986,
            bottom: 786,
        };
        let adapted = fitted_window(saved, actual, 0.1).unwrap();
        assert!(super::super::matches_frame(adapted, actual));
        assert!(fitted_window(saved, actual, 0.67).is_none());
        assert!(fitted_window(
            saved,
            RECT {
                left: 170,
                ..actual
            },
            0.1
        )
        .is_none());
        assert!(fitted_window(adapted, actual, 0.9).is_some());
    }

    #[test]
    fn mask_covers_restore_position_and_respects_monitor_and_pixel_limits() {
        let monitor = R {
            x: -3120.,
            y: 0.,
            w: 3120.,
            h: 2080.,
        };
        let window = R {
            x: -3000.,
            y: 90.,
            w: 1700.,
            h: 1000.,
        };
        let outer = window.grow(14.);
        let safe = cover_bounds(window, outer, monitor, 42.).unwrap();
        assert!(covers(safe, outer) && covers(safe, window));
        assert!(cover_bounds(monitor, monitor, monitor, 64.).is_some());
        assert!(cover_bounds(window, R { x: -1500., ..outer }, monitor, 42.).is_none());
        let huge = R {
            x: 0.,
            y: 0.,
            w: 7680.,
            h: 4320.,
        };
        assert!(cover_bounds(huge, huge, huge, 64.).is_none());
        assert!(cover_bounds(
            window,
            R {
                w: f64::NAN,
                ..window
            },
            monitor,
            24.
        )
        .is_none());
    }

    #[test]
    fn only_presented_backgrounds_allow_early_activation() {
        assert!(!submitted_ready(false, Some(true), 2));
        assert!(!submitted_ready(true, None, 1));
        assert!(!submitted_ready(true, Some(false), 4));
        assert!(!submitted_ready(true, Some(true), 0));
        assert!(submitted_ready(true, Some(true), 1));
        assert!(submitted_ready(true, None, 2));
    }
}
