//! A transient top-level DIB. It has no content of its own, uses no timers
//! and never participates in keyboard focus or mouse hit testing.
use super::Scene;
use crate::gfx::Surface;
use crate::island::metrics::{self, Lane};
use std::sync::{
    atomic::{AtomicIsize, Ordering},
    OnceLock,
};
use windows::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    },
};

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match message {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        // The host owns physical desktop coordinates and the monitor layout.
        WM_DPICHANGED => LRESULT(0),
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

pub(super) struct Layer {
    hwnd: HWND,
    cookie: isize,
    position: POINT,
    surface: Surface,
    #[cfg(not(test))]
    shown: bool,
}

impl Layer {
    pub(super) fn hidden((x, y, w, h): (i32, i32, u32, u32)) -> Option<Self> {
        static CLASS: OnceLock<bool> = OnceLock::new();
        static NEXT: AtomicIsize = AtomicIsize::new(1);
        let surface = Surface::new(w, h)?;
        let class = w!("WinDockIslandMusicTransition");
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            if !*CLASS.get_or_init(|| {
                RegisterClassW(&WNDCLASSW {
                    hInstance: instance.into(),
                    lpszClassName: class,
                    lpfnWndProc: Some(procedure),
                    ..Default::default()
                }) != 0
            }) {
                return None;
            }
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_TOPMOST,
                class,
                w!(""),
                WS_POPUP,
                x,
                y,
                w as i32,
                h as i32,
                None,
                None,
                instance,
                None,
            )
            .ok()?;
            // A WM_CLOSE or teardown outside this module may destroy the
            // window. Never update or close a different owner of a reused HWND.
            let cookie = NEXT.fetch_add(1, Ordering::Relaxed).max(1);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cookie);
            if GetWindowLongPtrW(hwnd, GWLP_USERDATA) != cookie {
                let _ = DestroyWindow(hwnd);
                return None;
            }
            Some(Self {
                hwnd,
                cookie,
                position: POINT { x, y },
                surface,
                #[cfg(not(test))]
                shown: false,
            })
        }
    }

    fn owned(&self) -> bool {
        unsafe { GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) == self.cookie }
    }

    pub(super) fn front(&self) -> bool {
        if !self.owned() {
            return false;
        }
        #[cfg(test)]
        {
            true
        }
        #[cfg(not(test))]
        unsafe {
            self.shown
                && IsWindowVisible(self.hwnd).as_bool()
                && SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE | SWP_NOSIZE,
                )
                .is_ok()
        }
    }

    pub(super) fn submit(&mut self, scene: &Scene, progress: f32) -> bool {
        if !self.owned() {
            return false;
        }
        self.surface.bytes().fill(0);
        if !scene.paint(
            &mut self.surface.pixmap(),
            progress,
            (self.position.x, self.position.y),
        ) {
            return false;
        }
        let ok = self.commit();
        metrics::present(Lane::Shared, ok, true);
        ok
    }

    fn commit(&mut self) -> bool {
        // Submit to the hidden HWND first. A failed update never publishes
        // an empty window and the host immediately unmasks the endpoints.
        if !self
            .surface
            .try_present_alpha(self.hwnd, self.position.x, self.position.y, 255)
        {
            return false;
        }
        unsafe {
            #[cfg(not(test))]
            {
                if !self.shown {
                    if SetWindowPos(
                        self.hwnd,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                    )
                    .is_err()
                    {
                        return false;
                    }
                    self.shown = true;
                }
                IsWindowVisible(self.hwnd).as_bool()
            }
            #[cfg(test)]
            {
                !IsWindowVisible(self.hwnd).as_bool()
            }
        }
    }

    #[cfg(test)]
    pub(super) fn handle(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        if self.owned() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}
