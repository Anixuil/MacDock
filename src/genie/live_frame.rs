//! One optional update from the restored window while the Genie still covers it.
//! A stalled PrintWindow may keep the single worker busy. The animation always
//! continues independently, and a discarded gesture owns no pending results.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::task::Poll;
use std::time::{Duration, Instant};

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowDisplayAffinity, GetWindowRect, IsHungAppWindow,
};

use super::{grab_window_bounded, hwnd_of, visible_content, window_rect, R};
use crate::shell;

const MAX_PIXELS: i64 = 9_000_000;
const MAX_EDGE: i32 = 8192;
const MAX_AGE: Duration = Duration::from_millis(96);
static BUSY: AtomicBool = AtomicBool::new(false);

struct Permit<'a>(&'a AtomicBool);

impl<'a> Permit<'a> {
    fn claim(busy: &'a AtomicBool) -> Option<Self> {
        busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()?;
        Some(Self(busy))
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy)]
struct Target {
    hwnd: isize,
    pid: u32,
    rect: R,
}

fn fits(expected: R, frame: RECT, outer: RECT) -> bool {
    let width = i64::from(outer.right) - i64::from(outer.left);
    let height = i64::from(outer.bottom) - i64::from(outer.top);
    let edge = 1..=i64::from(MAX_EDGE);
    edge.contains(&width)
        && edge.contains(&height)
        && width * height <= MAX_PIXELS
        && outer.left <= frame.left
        && outer.top <= frame.top
        && outer.right >= frame.right
        && outer.bottom >= frame.bottom
        && expected.x == f64::from(frame.left)
        && expected.y == f64::from(frame.top)
        && expected.w > 0.
        && expected.h > 0.
        && expected.w == f64::from(frame.right) - expected.x
        && expected.h == f64::from(frame.bottom) - expected.y
}

impl Target {
    fn bounds(self) -> Option<RECT> {
        let h = hwnd_of(self.hwnd);
        if shell::window_pid(h) != self.pid || !visible_content(h) {
            return None;
        }
        let mut outer = RECT::default();
        unsafe {
            if IsHungAppWindow(h).as_bool() {
                return None;
            }
            let mut affinity = 0;
            if GetWindowDisplayAffinity(h, &mut affinity).is_ok() && affinity != 0 {
                return None;
            }
            GetWindowRect(h, &mut outer).ok()?;
        }
        let frame = window_rect(h)?;
        fits(self.rect, frame, outer).then_some(frame)
    }

    fn read(self, previous: Weak<Pixmap>, deadline: Instant) -> Option<Arc<Pixmap>> {
        let frame = self.bounds()?;
        if Instant::now() >= deadline {
            return None;
        }
        // Only ask this HWND for its pixels. A desktop fallback would include
        // the animated overlay or another application above the target.
        let image = grab_window_bounded(hwnd_of(self.hwnd), frame, MAX_EDGE, MAX_PIXELS)?;
        if Instant::now() >= deadline || self.bounds()? != frame {
            return None;
        }
        let old = previous.upgrade()?;
        usable_update(&old, &image).then(|| Arc::new(image))
    }
}

pub(super) fn usable_update(old: &Pixmap, image: &Pixmap) -> bool {
    // During activation the title bar can repaint a frame before the client.
    // Compare the interior, even when the saved snapshot was downsampled.
    let (w, h) = (image.width() as usize, image.height() as usize);
    let (ow, oh) = (old.width() as usize, old.height() as usize);
    let mut samples = 0;
    let mut painted = 0;
    let mut changed = 0;
    // DWM can return a successful, uniformly gray redirected surface before
    // the client has painted. Keep the retry for black, white and gray alike.
    let center = ((h / 2) * w + w / 2) * 4;
    let base = image.data()[center];
    let mut distinct = 0;
    for y in (h / 6..h - h / 12).step_by((h / 96).max(1)) {
        let old_y = y * oh / h;
        for x in (w / 12..w - w / 12).step_by((w / 96).max(1)) {
            let i = (y * w + x) * 4;
            let j = (old_y * ow + x * ow / w) * 4;
            let p = &image.data()[i..i + 4];
            let q = &old.data()[j..j + 4];
            samples += 1;
            if p[3] == 0 { continue; }
            if (p[0] | p[1] | p[2]) >= 16 { painted += 1; }
            if (0..3).any(|c| p[c].abs_diff(base) > 7) { distinct += 1; }
            if (0..3).any(|c| p[c].abs_diff(q[c]) > 3) { changed += 1; }
        }
    }
    // Very small changes or a truly empty page will still become visible through
    // the GPU reveal. They do not justify switching textures partway through.
    painted * 100 > samples && distinct * 1000 > samples && changed > 0
}

type Reply = OnceLock<Option<Arc<Pixmap>>>;

pub(super) struct LiveFrame {
    target: Target,
    deadline: Instant,
    reply: Option<Arc<Reply>>,
}

impl LiveFrame {
    pub(super) fn start(h: HWND, pid: u32, rect: R, previous: &Arc<Pixmap>) -> Option<Self> {
        if h.is_invalid() || pid == std::process::id() || !shell::visible_target(h, pid) {
            return None;
        }
        let permit = Permit::claim(&BUSY)?;
        let target = Target {
            hwnd: h.0 as isize,
            pid,
            rect,
        };
        let deadline = Instant::now() + MAX_AGE;
        let reply = Arc::new(Reply::new());
        let destination = Arc::downgrade(&reply);
        let previous = Arc::downgrade(previous);
        std::thread::Builder::new()
            .name("genie-live-frame".into())
            .spawn(move || {
                // The permit stays on this thread, including after a UI timeout.
                let _permit = permit;
                if destination.strong_count() == 0 {
                    return;
                }
                let result = target.read(previous, deadline);
                if let Some(slot) = destination.upgrade() {
                    let _ = slot.set(result);
                }
            })
            .ok()?;
        Some(Self {
            target,
            deadline,
            reply: Some(reply),
        })
    }

    pub(super) fn poll(&mut self) -> Poll<Option<Arc<Pixmap>>> {
        let target = self.target;
        let visible = shell::visible_target(hwnd_of(target.hwnd), target.pid);
        match self.take(Instant::now(), visible) {
            Poll::Ready(Some(_))
                if target.bounds().is_none() || Instant::now() >= self.deadline =>
            {
                Poll::Ready(None)
            }
            result => result,
        }
    }

    fn take(&mut self, now: Instant, visible: bool) -> Poll<Option<Arc<Pixmap>>> {
        if !visible || now >= self.deadline {
            self.reply = None;
        }
        let Some(slot) = self.reply.as_ref() else {
            return Poll::Ready(None);
        };
        let Some(image) = slot.get().cloned() else {
            return Poll::Pending;
        };
        self.reply = None;
        Poll::Ready(image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> R {
        R {
            x: -3120.,
            y: 0.,
            w: 3120.,
            h: 2080.,
        }
    }

    #[test]
    fn bounds_accept_laptop_frame_and_reject_moved_or_oversized_windows() {
        let inner = RECT {
            left: -3120,
            top: 0,
            right: 0,
            bottom: 2080,
        };
        let outer = RECT {
            left: -3128,
            top: -8,
            right: 8,
            bottom: 2088,
        };
        assert!(fits(frame(), inner, outer));
        assert!(!fits(frame(), RECT { top: 1, ..inner }, outer));
        assert!(!fits(frame(), inner, RECT { right: -1, ..outer }));
        assert!(!fits(
            frame(),
            inner,
            RECT {
                bottom: 3800,
                ..outer
            }
        ));
        assert!(!fits(
            frame(),
            inner,
            RECT {
                left: i32::MIN,
                right: i32::MAX,
                ..outer
            }
        ));
    }

    #[test]
    fn duplicates_and_bright_borders_around_black_clients_are_rejected() {
        let mut old = Pixmap::new(160, 120).unwrap();
        old.fill(tiny_skia::Color::from_rgba8(36, 83, 186, 255));
        assert!(!usable_update(&old, &old.clone()));
        let mut new = old.clone();
        new.fill(tiny_skia::Color::BLACK);
        assert!(!usable_update(&old, &new));
        new.data_mut()[..160 * 16 * 4].fill(255);
        assert!(!usable_update(&old, &new));
        new.fill(tiny_skia::Color::from_rgba8(215, 102, 20, 255));
        assert!(usable_update(&old, &new));
    }

    #[test]
    fn repainting_only_the_caption_or_returning_a_blank_page_does_not_consume_the_retry() {
        let mut old = Pixmap::new(160, 120).unwrap();
        let color = tiny_skia::Color::from_rgba8(25, 95, 180, 255);
        old.fill(color);
        let mut frame = Pixmap::new(320, 240).unwrap();
        frame.fill(color);
        frame.data_mut()[..320 * 32 * 4].fill(255);
        assert!(!usable_update(&old, &frame));
        for shade in [0, 9, 32, 160, 248, 255] {
            frame.fill(tiny_skia::Color::from_rgba8(shade, shade, shade, 255));
            assert!(!usable_update(&old, &frame));
        }
        for pixel in frame.data_mut()[320 * 95 * 4..320 * 115 * 4].chunks_exact_mut(4) {
            pixel.copy_from_slice(&[25, 25, 25, 255]);
        }
        assert!(usable_update(&old, &frame));
    }

    #[test]
    fn expired_or_hidden_targets_discard_late_results_without_releasing_the_worker() {
        let busy = AtomicBool::new(false);
        let permit = Permit::claim(&busy).unwrap();
        let now = Instant::now();
        let make = || LiveFrame {
            target: Target {
                hwnd: 1,
                pid: 2,
                rect: frame(),
            },
            deadline: now + MAX_AGE,
            reply: Some(Arc::new(Reply::new())),
        };
        for (at, visible) in [(now + MAX_AGE, true), (now, false)] {
            let mut job = make();
            let sender = Arc::downgrade(job.reply.as_ref().unwrap());
            assert!(job.take(now, true).is_pending());
            assert!(matches!(job.take(at, visible), Poll::Ready(None)));
            assert!(sender.upgrade().is_none());
            assert!(Permit::claim(&busy).is_none());
        }
        drop(permit);
        assert!(Permit::claim(&busy).is_some());
        let mut job = make();
        let image = Arc::new(Pixmap::new(1, 1).unwrap());
        assert!(job.reply.as_ref().unwrap().set(Some(image.clone())).is_ok());
        assert!(matches!(job.take(now, true), Poll::Ready(Some(got)) if Arc::ptr_eq(&image, &got)));
        assert!(matches!(job.take(now, true), Poll::Ready(None)));
    }
}
