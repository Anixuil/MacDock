//! Alt+Tab 的显示线程只负责等待和投递一次绘制请求。输入线程和面板线程都不等屏幕刷新。
use super::{Switcher, WM_SW_FRAME};
use crate::frame_pacing::{self, Pacer};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Request {
    session: usize,
    start: Instant,
    end: Instant,
}

/// 正在等待时只更新截止时间，已经投递时由该帧读取最新选择。旧轮次不能取走新帧。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Slot {
    Idle,
    Waiting(Request),
    Posted(usize),
}

impl Slot {
    fn request(&mut self, mut next: Request) -> bool {
        let wake = match *self {
            Self::Posted(session) if session == next.session => return false,
            Self::Waiting(old) if old.session == next.session => {
                next.start = old.start;
                next.end < old.end
            }
            _ => true,
        };
        *self = Self::Waiting(next);
        wake
    }

    fn post(&mut self, session: usize, now: Instant, due: bool) -> bool {
        let Self::Waiting(latest) = *self else { return false };
        if session != latest.session || (!due && now < latest.end) { return false; }
        *self = Self::Posted(session);
        true
    }

    fn receive(&mut self, session: usize) -> bool {
        if *self != Self::Posted(session) { return false; }
        *self = Self::Idle;
        true
    }

    fn cancel(&mut self, session: usize) {
        match *self {
            Self::Posted(id) if id == session => *self = Self::Idle,
            Self::Waiting(req) if req.session == session => *self = Self::Idle,
            _ => {}
        }
    }
}

/// 锁只覆盖一个请求槽位的复制或替换，不跨越绘制、系统调用、等待或线程唤醒。
fn slot() -> MutexGuard<'static, Slot> {
    static SLOT: Mutex<Slot> = Mutex::new(Slot::Idle);
    SLOT.lock().unwrap_or_else(|e| e.into_inner())
}

/// 自动重置事件和显示线程同寿命。仅借出句柄，面板关闭时不销毁正在等待的事件。
fn wake_event() -> Option<HANDLE> {
    static EVENT: OnceLock<Option<OwnedHandle>> = OnceLock::new();
    let owned = EVENT.get_or_init(|| unsafe {
        let handle = CreateEventW(None, false, false, PCWSTR::null()).ok()?;
        Some(OwnedHandle::from_raw_handle(handle.0))
    });
    owned.as_ref().map(|handle| HANDLE(handle.as_raw_handle()))
}

fn wait(event: Option<HANDLE>, delay: Option<Duration>) {
    match (event, delay) {
        (Some(event), Some(delay)) => frame_pacing::wait_signal(event, delay),
        (Some(event), None) => unsafe { let _ = WaitForSingleObject(event, INFINITE); },
        (None, Some(delay)) => thread::park_timeout(delay),
        (None, None) => thread::park(),
    }
}

pub(super) fn request(session: usize, start: Instant, end: Instant) {
    if session == 0 { return; }
    let wake = slot().request(Request { session, start, end });
    if wake {
        static WORKER: OnceLock<thread::Thread> = OnceLock::new();
        let worker = WORKER.get_or_init(|| thread::spawn(run).thread().clone());
        if let Some(event) = wake_event() {
            unsafe { let _ = SetEvent(event); }
        } else {
            worker.unpark();
        }
    }
}

pub(super) fn receive(session: usize) -> bool { slot().receive(session) }

pub(super) fn cancel(session: usize) { slot().cancel(session); }

/// 混刷按窗口所在屏幕单独定时。唤醒可能来自旧令牌或抢先到达的输入，始终重新检查截止时间。
fn run() {
    let event = wake_event();
    let mut session = 0;
    let mut clock = Pacer::default();
    loop {
        let pending = *slot();
        let Slot::Waiting(req) = pending else {
            wait(event, None);
            continue;
        };
        let hwnd = Switcher::hwnd();
        if session != req.session {
            session = req.session;
            clock.reset();
            // 首帧已由 show 同步画出，用其时间作为手动帧率的第一个基准。
            clock.timer_due(hwnd, req.start);
        }

        let start = Instant::now();
        let remaining = req.end.saturating_duration_since(start);
        let until_frame = clock.remaining();
        let due = if remaining.is_zero() {
            false
        } else if !frame_pacing::mixed_rates() && until_frame < remaining
            && unsafe { DwmFlush() }.is_ok() && start.elapsed() >= Duration::from_micros(250)
        {
            clock.due(hwnd, Instant::now())
        } else {
            // 显示器关闭或远程会话中 DwmFlush 可能立即返回，需要避免空转。
            let delay = clock.remaining().min(req.end.saturating_duration_since(Instant::now()));
            if !delay.is_zero() {
                wait(event, Some(delay));
                continue;
            }
            clock.timer_due(hwnd, Instant::now())
        };
        if !slot().post(session, Instant::now(), due) { continue; }
        if unsafe { PostMessageW(hwnd, WM_SW_FRAME, WPARAM(session), LPARAM(0)) }.is_err() {
            // 队列满时只重试仍有效的那一轮，不能覆盖用户刚刚开始的新会话。
            {
                let mut state = slot();
                if state.receive(session) { state.request(req); }
            }
            wait(event, Some(Duration::from_millis(4)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_frames_cannot_replace_or_consume_a_new_session() {
        let start = Instant::now();
        let first = Request { session: 1, start, end: start + Duration::from_millis(110) };
        let next = Request { session: 3, ..first };
        let mut frames = Slot::Idle;
        assert!(frames.request(first));
        assert!(frames.post(1, start, true));
        assert!(!frames.request(first));
        frames.cancel(1);
        assert!(frames.request(next));
        assert!(!frames.post(1, first.end, true));
        assert!(frames.post(3, start, true));
        assert!(!frames.receive(1));
        frames.cancel(1);
        assert!(frames.receive(3));
        assert!(!frames.receive(3));
        assert_eq!(frames, Slot::Idle);
    }

    #[test]
    fn pending_selection_replaces_deadline_and_low_fps_still_paints_the_end() {
        let start = Instant::now();
        let first = Request { session: 11, start, end: start + Duration::from_millis(110) };
        let fast = Request { end: start + Duration::from_millis(46), ..first };
        let mut frames = Slot::Idle;
        assert!(frames.request(first));
        assert!(frames.request(fast));
        assert!(!frames.post(11, start, false));
        assert!(!frames.request(first));
        assert!(!frames.post(11, fast.end, false));
        assert!(frames.post(11, first.end, false));
        assert!(!frames.post(11, first.end, true));
        assert!(frames.receive(11));
        assert!(frames.request(fast));
        frames.cancel(11);
        assert!(!frames.post(11, fast.end, true));
    }
}
