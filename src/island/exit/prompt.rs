//! 保存期间的备用取消入口。使用普通 Win32 按钮，不开启第二个消息循环，也不主动抢走前台焦点。
use super::Event;
use crate::{i18n::t, shell::wide};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::SetFocus,
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

const STAY: i32 = 101;

pub(super) struct Prompt {
    hwnd: HWND,
    font: HFONT,
}

impl Prompt {
    pub(super) fn matches(&self, hwnd: isize) -> bool {
        self.hwnd.0 as isize == hwnd
    }

    pub(super) fn open(anchor: HWND) -> Option<Self> {
        unsafe {
            let inst = GetModuleHandleW(None).ok()?;
            let class = w!("MacDockIslandSaveProgress");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: inst.into(),
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: GetSysColorBrush(COLOR_WINDOW),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(MonitorFromWindow(anchor, MONITOR_DEFAULTTOPRIMARY), &mut info).as_bool() {
                return None;
            }
            let area = info.rcWork;
            let dpi = GetDpiForWindow(anchor).max(96) as f32 / 96.;
            let width = ((368. * dpi) as i32).min(area.right - area.left);
            let height = ((118. * dpi) as i32).min(area.bottom - area.top);
            let x = (area.left + area.right - width) / 2;
            let y = (area.top + (42. * dpi) as i32).min(area.bottom - height);
            let title = wide(&format!("WinDock · {}", t("Finishing file operations…")));
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_APPWINDOW,
                class,
                PCWSTR(title.as_ptr()),
                WS_POPUP | WS_CAPTION | WS_SYSMENU,
                x,
                y,
                width,
                height,
                None,
                None,
                inst,
                None,
            )
            .ok()?;
            let mut face = LOGFONTW {
                lfHeight: -(15. * dpi) as i32,
                ..Default::default()
            };
            let name = wide(crate::gfx::ui_face());
            let n = name.len().min(face.lfFaceName.len() - 1);
            face.lfFaceName[..n].copy_from_slice(&name[..n]);
            let prompt = Self {
                hwnd,
                font: CreateFontIndirectW(&face),
            };
            let mut client = RECT::default();
            GetClientRect(hwnd, &mut client).ok()?;
            let pad = ((16. * dpi) as i32).min(client.bottom / 4);
            let label = wide(t("Keep WinDock open"));
            let child = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                PCWSTR(label.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                pad,
                pad,
                client.right - 2 * pad,
                client.bottom - 2 * pad,
                hwnd,
                HMENU(STAY as usize as _),
                inst,
                None,
            )
            .ok()?;
            SendMessageW(child, WM_SETFONT, WPARAM(prompt.font.0 as usize), LPARAM(1));
            if !SetWindowSubclass(child, Some(button), STAY as usize, 0).as_bool() {
                return None;
            }
            #[cfg(not(test))]
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            Some(prompt)
        }
    }
}

impl Drop for Prompt {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font);
            }
        }
    }
}

unsafe extern "system" fn button(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    if matches!(msg, WM_KEYDOWN | WM_CHAR) && matches!(wp.0, 13 | 27) {
        if msg == WM_KEYDOWN && lp.0 & (1 << 30) == 0 {
            if let Ok(parent) = GetParent(h) {
                crate::island::send(Event::StayOpen(parent.0 as isize));
            }
        }
        return LRESULT(0);
    }
    DefSubclassProc(h, msg, wp, lp)
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SETFOCUS => {
            if let Ok(control) = GetDlgItem(h, STAY) {
                let _ = SetFocus(control);
            }
        }
        WM_CLOSE | WM_COMMAND
            if msg == WM_CLOSE
                || wp.0 == STAY as usize
                    && lp.0 != 0
                    && GetDlgItem(h, STAY).ok() == Some(HWND(lp.0 as _)) =>
        {
            crate::island::send(Event::StayOpen(h.0 as isize));
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(h, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Ev;

    #[test]
    fn hidden_native_prompt_routes_only_its_own_cancel_action_and_releases_controls() {
        unsafe {
            let prompt = Prompt::open(HWND::default()).unwrap();
            let hwnd = prompt.hwnd;
            let control = GetDlgItem(hwnd, STAY).unwrap();
            assert!(!IsWindowVisible(hwnd).as_bool());
            let mut exit = super::super::Exit {
                waiting: true,
                prompt: Some(prompt),
                ..Default::default()
            };
            assert!(!exit.cancel_on(&Ev::Island(Event::StayOpen(0)), |_| false));
            // 隐藏测试不得激活桌面窗口。直接投递原生按钮的 BN_CLICKED 通知。
            for (target, msg, key, param) in [
                (hwnd, WM_COMMAND, STAY as usize, control.0 as isize),
                (control, WM_KEYDOWN, 13, 0),
                (control, WM_KEYDOWN, 27, 0),
                (hwnd, WM_CLOSE, 0, 0),
            ] {
                SendMessageW(target, msg, WPARAM(key), LPARAM(param));
                let event = crate::EVENTS
                    .with(|q| q.borrow_mut().pop())
                    .unwrap_or_else(|| panic!("missing event for message {msg}, key {key}"));
                assert!(exit.cancel_on(&event, |_| false));
                exit.forced = true;
                assert!(!exit.cancel_on(&event, |_| false));
                exit.forced = false;
            }
            exit.reset();
            assert!(!IsWindow(hwnd).as_bool());
            assert!(!IsWindow(control).as_bool());
            assert!(!exit.cancel_on(&Ev::Island(Event::StayOpen(hwnd.0 as isize)), |_| false));
        }
    }
}
