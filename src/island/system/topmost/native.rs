//! The window property is attached to the live window, not just its numeric HWND.
use crate::{i18n::t, shell};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{GetLastError, SetLastError, ERROR_SUCCESS, HANDLE, HWND, LPARAM, RECT, WPARAM},
        Graphics::{
            Dwm::{
                DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CLOAKED,
                DWMWA_VISIBLE_FRAME_BORDER_THICKNESS, DWMWINDOWATTRIBUTE,
            },
            Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONULL},
        },
        UI::WindowsAndMessaging::*,
    },
};

const OWNER: PCWSTR = w!("WinDock.Island.Topmost.3CF5AE92-41FB-48FE-9EAB-17A06400F809");

#[derive(PartialEq, Eq, Hash)]
pub(super) struct Target {
    handle: isize,
    pid: u32,
    thread: u32,
    pub app: String,
}

fn attribute(hwnd: HWND, key: DWMWINDOWATTRIBUTE) -> Option<u32> {
    let mut value = 0u32;
    unsafe { DwmGetWindowAttribute(hwnd, key, (&mut value as *mut u32).cast(), 4) }.ok()?;
    Some(value)
}

fn covers_display(window: RECT, monitor: RECT, caption: bool) -> bool {
    !caption
        && window.left <= monitor.left
        && window.right >= monitor.right
        && window.top <= monitor.top
        && window.bottom >= monitor.bottom
}

fn unclaimed(topmost: Option<bool>, marker: usize) -> bool {
    topmost == Some(false) && marker == 0
}

impl Target {
    fn window(&self) -> HWND {
        HWND(self.handle as _)
    }

    pub fn candidate(handle: isize) -> Option<Self> {
        let h = HWND(handle as _);
        unsafe {
            if h.is_invalid()
                || !IsWindowVisible(h).as_bool()
                || GetAncestor(h, GA_ROOT) != h
                || h == GetDesktopWindow()
                || h == GetShellWindow()
            {
                return None;
            }
            let mut pid = 0;
            let thread = GetWindowThreadProcessId(h, Some(&mut pid));
            if thread == 0 || pid == 0 || pid == std::process::id() {
                return None;
            }
            let mut name = [0u16; 128];
            let n = GetClassNameW(h, &mut name).max(0) as usize;
            if matches!(
                String::from_utf16_lossy(&name[..n]).as_str(),
                "" | "Progman"
                    | "WorkerW"
                    | "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "#32768"
                    | "tooltips_class32"
            ) {
                return None;
            }
            let app = super::app_name(&shell::exe_name(pid)?)?;
            let target = Self {
                handle,
                pid,
                thread,
                app,
            };
            target.current().then_some(target)
        }
    }

    fn identity(&self) -> (u32, u32) {
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(self.window(), Some(&mut pid)) };
        (pid, thread)
    }

    fn current(&self) -> bool {
        self.identity() == (self.pid, self.thread)
    }

    pub fn active(&self) -> Option<bool> {
        if !self.current() {
            return None;
        }
        unsafe {
            SetLastError(ERROR_SUCCESS);
            let style = GetWindowLongPtrW(self.window(), GWL_EXSTYLE) as u32;
            (style != 0 || GetLastError() == ERROR_SUCCESS).then_some(style & WS_EX_TOPMOST.0 != 0)
        }
    }

    pub fn visible(&self, border: bool) -> bool {
        let h = self.window();
        unsafe {
            if !self.current()
                || !IsWindowVisible(h).as_bool()
                || IsIconic(h).as_bool()
                || border && IsZoomed(h).as_bool()
                || attribute(h, DWMWA_CLOAKED).is_some_and(|v| v != 0)
            {
                return false;
            }
            let mut bounds = RECT::default();
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let monitor = MonitorFromWindow(h, MONITOR_DEFAULTTONULL);
            if GetWindowRect(h, &mut bounds).is_err() || !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return false;
            }
            let caption = GetWindowLongPtrW(h, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0;
            !covers_display(bounds, info.rcMonitor, caption)
        }
    }

    pub fn title(&self) -> String {
        if !self.current() {
            return t("Window unavailable").into();
        }
        let mut buf = [0u16; 260];
        let n = unsafe { GetWindowTextW(self.window(), &mut buf) }.max(0) as usize;
        if n == 0 {
            self.app.clone()
        } else {
            String::from_utf16_lossy(&buf[..n])
        }
    }

    fn marker(&self) -> usize {
        unsafe { GetPropW(self.window(), OWNER) }.0 as usize
    }

    fn matches(&self, expected: usize, actual: usize, identity: (u32, u32)) -> bool {
        expected != 0 && expected == actual && identity == (self.pid, self.thread)
    }

    pub fn owned(&self, token: usize) -> bool {
        self.matches(token, self.marker(), self.identity())
    }

    pub fn detach(&self, token: usize) {
        if self.owned(token) {
            unsafe {
                let _ = RemovePropW(self.window(), OWNER);
            }
        }
    }

    pub fn pin(&self, token: usize) -> bool {
        if !unclaimed(self.active(), self.marker()) || !self.visible(false) {
            return false;
        }
        if unsafe { SetPropW(self.window(), OWNER, HANDLE(token as _)) }.is_err() {
            return false;
        }
        if self.apply(token, true, false) {
            return true;
        }
        self.detach(token);
        false
    }

    pub fn apply(&self, token: usize, on: bool, asynchronous: bool) -> bool {
        let mut flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER;
        if asynchronous {
            flags |= SWP_ASYNCWINDOWPOS;
        } else if unsafe {
            SendMessageTimeoutW(
                self.window(),
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
                60,
                None,
            )
        }
        .0 == 0
        {
            return false;
        }
        if !self.owned(token) || self.active() != Some(!on) {
            return false;
        }
        unsafe {
            SetWindowPos(
                self.window(),
                if on { HWND_TOPMOST } else { HWND_NOTOPMOST },
                0,
                0,
                0,
                0,
                flags,
            )
        }
        .is_ok()
            && (asynchronous || self.owned(token) && self.active() == Some(on))
    }

    pub fn border(&self, token: usize, painted: bool) -> Option<u32> {
        if !self.owned(token) {
            return None;
        }
        if !painted && attribute(self.window(), DWMWA_VISIBLE_FRAME_BORDER_THICKNESS) == Some(0) {
            return None;
        }
        attribute(self.window(), DWMWA_BORDER_COLOR)
    }

    pub fn set_border(&self, token: usize, color: u32) -> bool {
        self.owned(token)
            && unsafe {
                DwmSetWindowAttribute(
                    self.window(),
                    DWMWA_BORDER_COLOR,
                    (&color as *const u32).cast(),
                    4,
                )
            }
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_claim_an_existing_pin_or_a_reused_window() {
        let target = Target {
            handle: 21,
            pid: 12,
            thread: 7,
            app: "a.exe".into(),
        };
        assert!(unclaimed(Some(false), 0));
        assert!(!unclaimed(Some(true), 0));
        assert!(!unclaimed(None, 0));
        assert!(!unclaimed(Some(false), 11));
        assert!(target.matches(27, 27, (12, 7)));
        assert!(!target.matches(27, 0, (12, 7)));
        assert!(!target.matches(27, 28, (12, 7)));
        assert!(!target.matches(27, 27, (13, 7)));
        assert!(!target.matches(27, 27, (12, 3)));
    }

    #[test]
    fn captionless_fullscreen_is_recognized_on_a_secondary_monitor() {
        let monitor = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        assert!(covers_display(monitor, monitor, false));
        assert!(!covers_display(monitor, monitor, true));
        assert!(!covers_display(
            RECT {
                bottom: 1000,
                ..monitor
            },
            monitor,
            false
        ));
    }
}
