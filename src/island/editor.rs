//! 独立的原生 EDIT 承接输入法、选择区、粘贴和撤销。编辑过程不进入嵌套消息循环。
use super::api::{InputKind, Page};
use super::Event;
use crate::{i18n::t, shell::wide};
use std::cell::Cell;
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{EM_SETLIMITTEXT, EM_SETSEL},
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_SHIFT},
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

const INPUT_ID: i32 = 100;
const SAVE_ID: i32 = 101;
const CANCEL_ID: i32 = 102;
thread_local! {static COMPOSING:Cell<bool>=const{Cell::new(false)};}

pub struct Editor {
    pub hwnd: HWND,
    pub owner: isize,
    pub page: Page,
    pub action: u32,
    edit: HWND,
    font: HFONT,
    kind: InputKind,
}

impl Editor {
    pub fn alive(&self) -> bool {
        unsafe {
            IsWindow(self.hwnd).as_bool()
                && IsWindow(self.edit).as_bool()
                && GetParent(self.edit).ok() == Some(self.hwnd)
        }
    }
    pub fn open(
        owner: isize,
        page: Page,
        action: u32,
        title: &str,
        initial: &str,
        kind: InputKind,
    ) -> Option<Self> {
        COMPOSING.set(false);
        let parent = HWND(owner as _);
        unsafe {
            let inst = GetModuleHandleW(None).ok()?;
            let class = w!("MacDockIslandInput");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: inst.into(),
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: GetSysColorBrush(COLOR_WINDOW),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let mut rect = RECT::default();
            GetWindowRect(parent, &mut rect).ok()?;
            let dpi = GetDpiForWindow(parent).max(96) as f32 / 96.;
            let multi = kind == InputKind::Multiline;
            let w = (448. * dpi) as i32;
            let h = (if multi { 280. } else { 152. } * dpi) as i32;
            let mut monitor = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(MonitorFromWindow(parent, MONITOR_DEFAULTTONEAREST), &mut monitor).as_bool() {
                return None;
            }
            let bounds = monitor.rcWork;
            let x = ((rect.left + rect.right - w) / 2)
                .min(bounds.right - w)
                .max(bounds.left);
            let y = (rect.top + (36. * dpi) as i32)
                .min(bounds.bottom - h)
                .max(bounds.top);
            let caption = wide(title);
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class,
                PCWSTR(caption.as_ptr()),
                WS_CAPTION | WS_POPUP | WS_SYSMENU,
                x,
                y,
                w,
                h,
                parent,
                None,
                inst,
                None,
            )
            .ok()?;
            let mut lf = LOGFONTW {
                lfHeight: -(15. * dpi) as i32,
                ..Default::default()
            };
            let family = wide(crate::gfx::ui_face());
            let len = family.len().min(lf.lfFaceName.len() - 1);
            lf.lfFaceName[..len].copy_from_slice(&family[..len]);
            let font = CreateFontIndirectW(&lf);
            let mut result = Self {
                hwnd,
                owner,
                page,
                action,
                edit: HWND::default(),
                font,
                kind,
            };
            let mut client = RECT::default();
            GetClientRect(hwnd, &mut client).ok()?;
            let pad = (14. * dpi) as i32;
            let bh = (32. * dpi) as i32;
            let bw = (100. * dpi) as i32;
            let base = WS_CHILD | WS_TABSTOP | WS_VISIBLE;
            let style = match kind {
                InputKind::Line => WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                InputKind::Multiline => {
                    WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32)
                }
                InputKind::Secret => WINDOW_STYLE((ES_PASSWORD | ES_AUTOHSCROLL) as u32),
            };
            let initial = if kind == InputKind::Secret {
                String::new()
            } else {
                initial.replace("\r\n", "\n").replace('\n', "\r\n")
            };
            let edit = CreateWindowExW(
                WS_EX_CLIENTEDGE,
                w!("EDIT"),
                PCWSTR(wide(&initial).as_ptr()),
                base | style,
                pad,
                pad,
                client.right - 2 * pad,
                (client.bottom - 3 * pad - bh).max((25. * dpi) as i32),
                hwnd,
                HMENU(INPUT_ID as usize as _),
                inst,
                None,
            )
            .ok()?;
            result.edit = edit;
            SendMessageW(
                edit,
                EM_SETLIMITTEXT,
                WPARAM(if multi { 262144 } else { 8192 }),
                LPARAM(0),
            );
            SendMessageW(edit, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            if !SetWindowSubclass(edit, Some(child), INPUT_ID as usize, multi as usize).as_bool() {
                return None;
            }
            for (id, key, left) in [
                (SAVE_ID, "Save", client.right - pad - bw),
                (CANCEL_ID, "Cancel", client.right - 2 * pad - 2 * bw),
            ] {
                let button = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("BUTTON"),
                    PCWSTR(wide(t(key)).as_ptr()),
                    base | WINDOW_STYLE(if id == SAVE_ID {
                        BS_DEFPUSHBUTTON as u32
                    } else {
                        BS_PUSHBUTTON as u32
                    }),
                    left,
                    client.bottom - pad - bh,
                    bw,
                    bh,
                    hwnd,
                    HMENU(id as usize as _),
                    inst,
                    None,
                )
                .ok()?;
                SendMessageW(button, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
                if !SetWindowSubclass(button, Some(child), id as usize, 0).as_bool() {
                    return None;
                }
            }
            // 定向测试只创建隐藏控件，绝不能改变正在编辑的真实窗口。
            #[cfg(not(test))]
            {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                let _ = SetFocus(edit);
            }
            SendMessageW(edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
            Some(result)
        }
    }

    pub fn value(&self) -> Option<String> {
        if COMPOSING.get() {
            return None;
        }
        unsafe {
            let size = GetWindowTextLengthW(self.edit);
            if !(0..=262144).contains(&size) {
                return None;
            }
            let mut buf = vec![0u16; size as usize + 1];
            if GetWindowTextW(self.edit, &mut buf) != size {
                return None;
            }
            let text = String::from_utf16(&buf[..size as usize]).ok();
            if self.kind == InputKind::Secret {
                buf.fill(0);
            }
            text.map(|s| s.replace("\r\n", "\n"))
        }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(self.hwnd).as_bool() {
                if self.kind == InputKind::Secret && !self.edit.is_invalid() {
                    let _ = SetWindowTextW(self.edit, w!(""));
                }
                let _ = DestroyWindow(self.hwnd);
            }
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font);
            }
        }
        COMPOSING.set(false);
    }
}

unsafe extern "system" fn child(
    h: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    multi: usize,
) -> LRESULT {
    if id == INPUT_ID as usize {
        if msg == WM_IME_STARTCOMPOSITION {
            COMPOSING.set(true);
        }
        if msg == WM_IME_ENDCOMPOSITION {
            let r = DefSubclassProc(h, msg, wp, lp);
            COMPOSING.set(false);
            return r;
        }
    }
    if !COMPOSING.get() && matches!(msg, WM_KEYDOWN | WM_CHAR) {
        let key = wp.0 as u32;
        let submit = key == 13 && (multi == 0 || GetKeyState(VK_CONTROL.0 as i32) < 0);
        if key == 27 || submit || key == 9 {
            if msg == WM_KEYDOWN {
                if let Ok(parent) = GetParent(h) {
                    if key == 9 {
                        let reverse = GetKeyState(VK_SHIFT.0 as i32) < 0;
                        let order = [INPUT_ID, CANCEL_ID, SAVE_ID];
                        let i = order.iter().position(|n| *n == id as i32).unwrap_or(0);
                        if let Ok(next) = GetDlgItem(parent, order[(i + if reverse { 2 } else { 1 }) % 3]) {
                            let _ = SetFocus(next);
                        }
                    } else {
                        super::send(Event::Edited(
                            parent.0 as isize,
                            submit && id != CANCEL_ID as usize,
                        ));
                    }
                }
            }
            return LRESULT(0);
        }
    }
    DefSubclassProc(h, msg, wp, lp)
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let id = (wp.0 & 0xffff) as i32;
    match msg {
        WM_COMMAND if matches!(id, SAVE_ID | CANCEL_ID) && wp.0 >> 16 == 0 => {
            super::send(Event::Edited(h.0 as isize, id == SAVE_ID));
            return LRESULT(0);
        }
        WM_CLOSE => {
            super::send(Event::Edited(h.0 as isize, false));
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(h, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 使用隐藏的 Win32 原生控件验证 UTF-16、组合输入保护和父窗口消失时的清理。
    #[test]
    fn hidden_editor_preserves_multiline_unicode_and_never_prefills_secrets() {
        unsafe {
            let owner = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("Island fixture"),
                WS_POPUP,
                0,
                0,
                640,
                480,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let parent = owner.0 as isize;
            {
                let text = "示例行\n备注 🙂\nLine 3";
                let edit = Editor::open(parent, Page::Notes, 15, "Edit", text, InputKind::Multiline).unwrap();
                assert!(!IsWindowVisible(edit.hwnd).as_bool());
                assert!(edit.alive());
                assert_eq!(edit.value().as_deref(), Some(text));
                COMPOSING.set(true);
                assert_eq!(edit.value(), None);
                COMPOSING.set(false);
                assert_eq!(edit.value().as_deref(), Some(text));
            }
            let edit = Editor::open(
                parent,
                Page::Mail,
                7,
                "Secret",
                "not a credential",
                InputKind::Secret,
            )
            .unwrap();
            assert!(edit.alive());
            assert_eq!(edit.value().as_deref(), Some(""));
            let _ = DestroyWindow(owner);
            assert!(!edit.alive());
        }
    }
}
