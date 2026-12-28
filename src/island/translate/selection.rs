//! Read only the active selection in the source window identified by the
//! user's shortcut. No clipboard fallback, simulated keystrokes or text scans.
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, IUIAutomationElement, IUIAutomationTextPattern, UIA_TextPatternId,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const TIMEOUT: Duration = Duration::from_millis(1800);
const SELECTION_UNITS: i32 = 16_384;

#[derive(Clone, Copy)]
pub(super) struct Source {
    pub root: isize,
    focus: isize,
    pid: u32,
    thread: u32,
}

fn window_pid(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(window, Some(&mut pid));
    }
    pid
}

fn thread_focus(thread: u32) -> Option<HWND> {
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        GetGUIThreadInfo(thread, &mut info).ok()?;
    }
    (!info.hwndFocus.is_invalid()).then_some(info.hwndFocus)
}

impl Source {
    pub fn capture(root: isize) -> Option<Self> {
        if root == 0 {
            return None;
        }
        let window = HWND(root as _);
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        if thread == 0 || pid == 0 || pid == std::process::id() {
            return None;
        }
        let focus = thread_focus(thread).unwrap_or(window);
        let source = Self {
            root,
            focus: focus.0 as isize,
            pid,
            thread,
        };
        source.valid().then_some(source)
    }

    fn valid(&self) -> bool {
        let root = HWND(self.root as _);
        let focus = HWND(self.focus as _);
        let active = unsafe { GetForegroundWindow() };
        if active != root && window_pid(active) != std::process::id() {
            return false;
        }
        if window_pid(root) != self.pid
            || window_pid(focus) != self.pid
            || unsafe { GetAncestor(focus, GA_ROOT) } != root
            || !unsafe { IsWindowVisible(root).as_bool() }
        {
            return false;
        }
        if thread_focus(self.thread).is_some_and(|current| current != focus) {
            return false;
        }
        let mut class = [0; 96];
        let count = unsafe { GetClassNameW(focus, &mut class) }.max(0) as usize;
        let name = String::from_utf16_lossy(&class[..count]).to_ascii_lowercase();
        if (name == "edit" || name.starts_with("richedit"))
            && unsafe { GetWindowLongW(focus, GWL_STYLE) } & ES_PASSWORD as i32 != 0
        {
            return false;
        }
        true
    }

    pub fn read(self, cancelled: &AtomicBool) -> Option<String> {
        let start = Instant::now();
        let live = || !cancelled.load(Ordering::Acquire) && start.elapsed() < TIMEOUT && self.valid();
        if !live() {
            return None;
        }
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        }
        let result = (|| unsafe {
            let automation: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
            automation.SetConnectionTimeout(500).ok()?;
            automation.SetTransactionTimeout(500).ok()?;
            let focused: IUIAutomationElement = automation.ElementFromHandle(HWND(self.focus as _)).ok()?;
            if !live()
                || focused.CurrentProcessId().ok()? as u32 != self.pid
                || focused.CurrentIsPassword().ok()?.as_bool()
            {
                return None;
            }
            let pattern: IUIAutomationTextPattern = focused.GetCurrentPatternAs(UIA_TextPatternId).ok()?;
            let selection = pattern.GetSelection().ok()?;
            if selection.Length().ok()? != 1 || !live() {
                return None;
            }
            let text = selection.GetElement(0).ok()?.GetText(SELECTION_UNITS + 1).ok()?;
            if text.len() > SELECTION_UNITS as usize || !live() {
                return None;
            }
            let text = String::from_utf16(text.as_wide()).ok()?;
            (!text.trim().is_empty() && !text.contains('\0')).then_some(text)
        })();
        unsafe {
            CoUninitialize();
        }
        result
    }
}
