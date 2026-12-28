//! Opt-in auto scrolling is tied to the original visible window. Deliver a
//! normal mouse-wheel message to that control only; never move the cursor,
//! inject global input, follow a changed foreground app or force focus.
use super::image::Area;
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    UI::WindowsAndMessaging::*,
};

#[derive(Clone, Copy)]
pub(super) struct Target {
    root: HWND,
    point: POINT,
    bounds: RECT,
    pid: u32,
    thread: u32,
}

fn packed(point: POINT) -> Option<LPARAM> {
    let x = i16::try_from(point.x).ok()?;
    let y = i16::try_from(point.y).ok()?;
    Some(LPARAM(((x as u16 as u32) | ((y as u16 as u32) << 16)) as isize))
}

impl Target {
    pub fn find(area: Area) -> Option<Self> {
        let point = POINT {
            x: area.x + area.w as i32 / 2,
            y: area.y + area.h as i32 / 2,
        };
        packed(point)?;
        unsafe {
            let control = WindowFromPoint(point);
            let root = GetAncestor(control, GA_ROOT);
            if root.is_invalid()
                || root == GetDesktopWindow()
                || root == GetShellWindow()
                || !IsWindowVisible(root).as_bool()
            {
                return None;
            }
            let mut pid = 0;
            let thread = GetWindowThreadProcessId(root, Some(&mut pid));
            if pid == 0 || pid == std::process::id() || thread == 0 {
                return None;
            }
            let mut bounds = RECT::default();
            GetWindowRect(root, &mut bounds).ok()?;
            Some(Self {
                root,
                point,
                bounds,
                pid,
                thread,
            })
        }
    }

    fn alive(&self) -> bool {
        unsafe {
            let mut pid = 0;
            let mut rect = RECT::default();
            GetWindowThreadProcessId(self.root, Some(&mut pid)) == self.thread
                && pid == self.pid
                && IsWindowVisible(self.root).as_bool()
                && !IsIconic(self.root).as_bool()
                && GetWindowRect(self.root, &mut rect).is_ok()
                && rect == self.bounds
        }
    }

    fn control(&self, owner: HWND) -> Option<HWND> {
        if !self.alive() {
            return None;
        }
        unsafe {
            let front = GetForegroundWindow();
            let target = WindowFromPoint(self.point);
            if (front != owner && front != self.root)
                || target.is_invalid()
                || GetAncestor(target, GA_ROOT) != self.root
            {
                return None;
            }
            Some(target)
        }
    }

    pub fn ready(&self, owner: HWND) -> bool {
        self.control(owner).is_some()
    }

    pub fn scroll(&self, owner: HWND) -> bool {
        let Some(target) = self.control(owner) else {
            return false;
        };
        let Some(point) = packed(self.point) else {
            return false;
        };
        let wheel = WPARAM(((-120i16) as u16 as usize) << 16);
        unsafe {
            SendMessageTimeoutW(
                target,
                WM_MOUSEWHEEL,
                wheel,
                point,
                SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
                160,
                None,
            )
            .0 != 0
        }
    }

    pub fn restore_if_ours(&self, owner: HWND) {
        unsafe {
            if GetForegroundWindow() == owner && self.alive() {
                let _ = SetForegroundWindow(self.root);
            }
        }
    }
}

/// A wheel step, then a capture after the destination window settles. The
/// controller only schedules work while explicitly enabled.
#[derive(Default)]
pub(super) struct Sequence {
    active: bool,
    waiting: bool,
    pub steps: usize,
}
impl Sequence {
    pub fn start(&mut self) {
        self.active = true;
        self.waiting = false;
        self.steps = 0;
    }
    pub fn stop(&mut self) {
        self.active = false;
        self.waiting = false;
    }
    pub fn active(&self) -> bool {
        self.active
    }
    pub fn advance(&mut self) -> bool {
        if !self.active {
            return false;
        }
        if self.waiting {
            self.waiting = false;
            false
        } else {
            self.waiting = true;
            self.steps += 1;
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_auto_capture_cannot_schedule_an_extra_scroll() {
        let mut seq = Sequence::default();
        assert!(!seq.advance());
        seq.start();
        assert!(seq.advance());
        assert!(!seq.advance());
        assert!(seq.advance());
        seq.stop();
        assert!(!seq.active());
        assert!(!seq.advance());
        seq.start();
        assert_eq!(seq.steps, 0);
        assert!(seq.advance());
    }
    #[test]
    fn wheel_coordinates_retain_negative_screen_origins_without_wrapping() {
        let p = packed(POINT { x: -1070, y: -45 }).unwrap();
        assert_eq!((p.0 as i16, (p.0 >> 16) as i16), (-1070, -45));
        assert!(packed(POINT { x: 41742, y: 0 }).is_none());
    }
}
