//! 动画层与真实窗口交接。所有判断由主循环逐帧推进，不在输入或绘制线程等待窗口。

use std::time::{Duration, Instant};

/// 系统通知可能在另一轮动画之后才被处理。只有仍有连续遮罩，或通知足够新时才可从整窗开始。
pub(super) fn native_can_start(covered: bool, iconic: bool, age: Duration) -> bool {
    covered || (!iconic && age <= Duration::from_millis(80)) || age <= Duration::from_millis(16)
}

pub(super) fn event_age(now: u32, event: u32) -> Duration {
    let ticks = now.wrapping_sub(event);
    // WinEvent 和进程时钟的读数可能正好位于一次系统计时跳变的两侧。
    Duration::from_millis(if ticks > i32::MAX as u32 { 0 } else { u64::from(ticks) })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Start {
    Submit,
    Wait,
    Handoff,
    Move,
    Cancel,
}

/// 初始静止图只在显示后再提交一次。确认合成后请求收起，等真实窗口让位再推动网格。
pub(super) struct Entrance {
    state: Start,
    since: Instant,
    synced: u8,
}

impl Entrance {
    pub(super) fn new(restore: bool, now: Instant) -> Self {
        Self { state: if restore { Start::Move } else { Start::Submit }, since: now, synced: 0 }
    }

    pub(super) fn composed(&mut self) {
        self.synced = self.synced.saturating_add(1);
    }

    pub(super) fn awaiting_surface(&self) -> bool {
        self.state == Start::Wait
    }

    pub(super) fn moving(&self) -> bool { self.state == Start::Move }

    pub(super) fn waiting_for_window(&self) -> bool { self.state == Start::Handoff }

    pub(super) fn window_wait(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.since)
    }


    pub(super) fn step(&mut self, now: Instant, presented: Option<bool>, hidden: bool) -> Start {
        let elapsed = now.saturating_duration_since(self.since);
        match self.state {
            Start::Submit => {
                self.state = Start::Wait;
                self.since = now;
                self.synced = 0;
                Start::Submit
            }
            Start::Wait => {
                // DXGI 对部分显示器不提供统计，此时以成功的 DwmFlush 为准。
                // 统计停滞时至少跨两次真实合成，不能将 sleep 的退避当作已显示。
                let ready = match presented {
                    Some(true) => true,
                    None => self.synced > 0,
                    Some(false) => self.synced >= 2 && elapsed >= Duration::from_millis(32),
                };
                if !ready {
                    return if elapsed < Duration::from_millis(64) { Start::Wait } else { Start::Cancel };
                }
                self.since = now;
                self.state = Start::Handoff;
                Start::Handoff
            }
            Start::Handoff if !hidden => {
                if elapsed < Duration::from_millis(220) { Start::Wait } else { Start::Cancel }
            }
            Start::Handoff => {
                self.state = Start::Move;
                Start::Move
            }
            Start::Move => Start::Move,
            Start::Cancel => Start::Cancel,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Exit {
    Hold,
    Finish,
}

/// 只跟踪所选前台窗口。其他窗口尚未响应时不能把整张置顶旧图继续留在前台。
#[derive(Default)]
pub(super) struct Landing {
    ready: Option<Instant>,
    composed: bool,
    retried: bool,
}

impl Landing {
    pub(super) fn composed(&mut self) {
        if self.ready.is_some() { self.composed = true; }
    }

    /// 真实窗口已经可见、拥有前台且至少经过一次合成。此后不能再用旧图遮住它。
    pub(super) fn ready_to_reveal(&self) -> bool { self.ready.is_some() && self.composed }

    pub(super) fn observed_target(&self) -> bool { self.ready.is_some() }

    /// 只允许对原前台仍占用焦点的迟到恢复补一次激活。用户改选后不可重试。
    pub(super) fn retry_focus(&mut self, elapsed: Duration, still_original: bool, visible: bool) -> bool {
        if self.retried || self.observed_target() || !still_original || !visible
            || elapsed < Duration::from_millis(48) || elapsed >= Duration::from_millis(300) {
            return false;
        }
        self.retried = true;
        true
    }


    pub(super) fn step(&mut self, now: Instant, since: Instant, at_front: bool, visible: bool) -> Exit {
        let elapsed = now.saturating_duration_since(since);
        if !at_front || !visible {
            // 已经交接后又切走，立即撤掉残留画面。未就绪的窗口也不能无限遮住桌面。
            if self.ready.is_some() || elapsed >= Duration::from_millis(180) {
                return Exit::Finish;
            }
            return Exit::Hold;
        }
        let entered = *self.ready.get_or_insert(now);
        // 合成信号不可用时不长时间保留静态旧图。正常路径在下一次合成后直接交接。
        if self.composed || now.saturating_duration_since(entered) >= Duration::from_millis(32) {
            Exit::Finish
        } else {
            Exit::Hold
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_native_events_do_not_replay_disappeared_windows() {
        assert_eq!(event_age(4, u32::MAX - 5), Duration::from_millis(10));
        assert_eq!(event_age(70, 71), Duration::ZERO);
        assert!(native_can_start(false, true, Duration::from_millis(10)));
        assert!(!native_can_start(false, true, Duration::from_millis(43)));
        assert!(!native_can_start(false, false, Duration::from_millis(1400)));
        assert!(native_can_start(true, true, Duration::from_millis(52)));
    }

    #[test]
    fn never_move_the_mesh_until_the_window_has_left() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut gate = Entrance::new(false, start);
        assert_eq!(gate.step(start, None, false), Start::Submit);
        assert_eq!(gate.step(at(8), Some(false), false), Start::Wait);
        gate.composed();
        assert_eq!(gate.step(at(16), Some(false), false), Start::Wait);
        assert_eq!(gate.step(at(24), Some(true), false), Start::Handoff);
        assert_eq!(gate.step(at(32), None, false), Start::Wait);
        assert_eq!(gate.step(at(41), None, true), Start::Move);
        assert!(gate.moving());
        assert_eq!(gate.step(at(50), None, false), Start::Move);
    }

    #[test]
    fn unavailable_statistics_use_a_real_compositor_tick_or_a_bounded_fallback() {
        let start = Instant::now();
        let mut gate = Entrance::new(false, start);
        gate.step(start, None, false);
        assert_eq!(gate.step(start + Duration::from_millis(8), None, false), Start::Wait);
        gate.composed();
        assert_eq!(gate.step(start + Duration::from_millis(16), None, false), Start::Handoff);
        assert_eq!(gate.step(start + Duration::from_millis(250), None, false), Start::Cancel);
        let mut no_sync = Entrance::new(false, start);
        no_sync.step(start, None, true);
        assert_eq!(no_sync.step(start + Duration::from_millis(70), None, true), Start::Cancel);
        assert!(Entrance::new(true, start).moving());
    }

    #[test]
    fn landing_reveals_real_window_on_first_confirmed_frame() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut landing = Landing::default();
        assert_eq!(landing.step(at(15), start, false, true), Exit::Hold);
        landing.composed();
        assert_eq!(landing.step(at(30), start, true, false), Exit::Hold);
        assert_eq!(landing.step(at(40), start, true, true), Exit::Hold);
        assert_eq!(landing.step(at(48), start, true, true), Exit::Hold);
        assert!(!landing.ready_to_reveal());
        landing.composed();
        assert!(landing.ready_to_reveal());
        assert_eq!(landing.step(at(50), start, true, true), Exit::Finish);
    }

    #[test]
    fn focus_change_or_failed_restore_cannot_leave_an_overlay() {
        let start = Instant::now();
        let mut landing = Landing::default();
        assert_eq!(landing.step(start, start, true, true), Exit::Hold);
        assert_eq!(landing.step(start, start, false, true), Exit::Finish);
        let mut blocked = Landing::default();
        assert_eq!(blocked.step(start + Duration::from_millis(180), start, false, false), Exit::Finish);
        let mut no_sync = Landing::default();
        assert_eq!(no_sync.step(start, start, true, true), Exit::Hold);
        assert_eq!(no_sync.step(start + Duration::from_millis(32), start, true, true), Exit::Finish);
    }

    #[test]
    fn only_retry_activation_once_if_the_original_window_is_still_in_front() {
        let mut landing = Landing::default();
        assert!(!landing.retry_focus(Duration::from_millis(12), true, true));
        assert!(!landing.retry_focus(Duration::from_millis(60), true, false));
        assert!(!landing.retry_focus(Duration::from_millis(65), false, true));
        assert!(landing.retry_focus(Duration::from_millis(72), true, true));
        assert!(!landing.retry_focus(Duration::from_millis(88), true, true));
        let mut stale = Landing::default();
        assert!(!stale.retry_focus(Duration::from_millis(600), true, true));
    }

}
