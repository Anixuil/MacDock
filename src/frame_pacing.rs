//! 各界面共用帧率偏好和显示器缓存。绘制时钟只决定本轮是否重画，不持有应用或输入状态。
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_FAILED};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, HMONITOR, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForMultipleObjects, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{MsgWaitForMultipleObjectsEx, MWMO_INPUTAVAILABLE, QS_ALLINPUT};

static FPS_LIMIT: AtomicU32 = AtomicU32::new(0);
static ADAPTIVE: AtomicBool = AtomicBool::new(false);
static REDUCED_UNTIL: AtomicU64 = AtomicU64::new(0);
static EPOCH: OnceLock<Instant> = OnceLock::new();
static SCREENS: RwLock<Vec<(isize, Option<Duration>)>> = RwLock::new(Vec::new());
static MIXED_RATES: AtomicBool = AtomicBool::new(false);
const FALLBACK: Duration = Duration::from_nanos(16_666_667);

/// 配置由 App 发布，预览线程只读取偏好。关闭智能调节立即撤销旧的降频请求。
pub fn configure(fps: u32, adaptive: bool) {
    let changed = FPS_LIMIT.swap(fps, Ordering::Relaxed) != fps;
    if ADAPTIVE.swap(adaptive, Ordering::AcqRel) != adaptive || changed {
        REDUCED_UNTIL.store(0, Ordering::Release);
    }
}

/// 枚举和驱动调用均在写锁外。模式切换期间保留仍在场的显示器上次有效值。
pub fn refresh_displays() {
    let latest = crate::display::refresh_periods();
    if latest.is_empty() { return; }
    let mut screens = SCREENS.write().unwrap_or_else(|e| e.into_inner());
    let updated: Vec<_> = latest.into_iter().map(|(id, period)| {
        let previous = || screens.iter().find(|(key, _)| *key == id).and_then(|v| v.1);
        // 不能丢掉查询失败的显示器，否则只有一块屏读到时序时会误走单屏路径。
        (id, period.or_else(previous))
    }).collect();
    let mixed = updated.windows(2).any(|w| w[0].1 != w[1].1);
    *screens = updated;
    MIXED_RATES.store(mixed, Ordering::Release);
}

pub fn mixed_rates() -> bool {
    MIXED_RATES.load(Ordering::Acquire)
}

/// 仅用于原本已有低频计时器的装饰。高刷设置不提高数据轮询频率，0 仍表示停用计时器。
pub fn decoration_period(ms: u32) -> u32 {
    capped_period(ms, FPS_LIMIT.load(Ordering::Relaxed))
}

fn capped_period(ms: u32, fps: u32) -> u32 {
    if ms == 0 || fps == 0 { ms } else { ms.max(1_000u32.div_ceil(fps)) }
}

fn monitor(hwnd: HWND) -> HMONITOR {
    unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }
}

#[derive(Clone, Copy, Debug)]
struct Timing {
    period: Duration,
    // 同步等待在屏幕刷新边界返回。允许相邻的刷新边界有少量抖动，不能把它误判为需要再等一帧。
    tolerance: Duration,
}

impl Timing {
    fn new(native: Option<Duration>, limit: u32, sync: bool) -> Self {
        let requested = if limit == 0 { Duration::ZERO } else {
            Duration::from_secs_f64(1. / limit as f64)
        };
        // 无时序信息时由合成器提供节拍，不将未知的高刷屏强行锁在 60 Hz。
        let display = native.unwrap_or(if sync { Duration::ZERO } else { FALLBACK });
        let period = display.max(requested);
        let tolerance = if sync { display / 2 } else { Duration::ZERO };
        Self { period, tolerance }
    }

    fn on(id: HMONITOR) -> Self {
        let screens = SCREENS.read().unwrap_or_else(|e| e.into_inner());
        let native = screens.iter().find(|(key, _)| *key == id.0 as isize).and_then(|v| v.1);
        Self::new(native, FPS_LIMIT.load(Ordering::Relaxed), !mixed_rates())
    }

    fn window(hwnd: HWND) -> Self {
        // 单屏无需逐帧查询窗口位置。
        let screens = SCREENS.read().unwrap_or_else(|e| e.into_inner());
        if screens.len() <= 1 {
            return Self::new(screens.first().and_then(|v| v.1), FPS_LIMIT.load(Ordering::Relaxed), true);
        }
        drop(screens);
        Self::on(monitor(hwnd))
    }

    /// 非整数分频会交替用长、短两个周期。诊断只将超出较长计划间隔的画面计作迟到。
    fn longest_gap(self) -> Duration {
        if self.period.is_zero() { return FALLBACK; }
        let native = self.tolerance * 2;
        if native.is_zero() { return self.period; }
        // 周期换算到纳秒时有取整误差，不能让 120/60 变成三次刷新。
        let ticks = (self.period.as_secs_f64() / native.as_secs_f64() - 0.000_1).ceil().max(1.);
        native * ticks as u32
    }
}

/// 非合成器驱动的独立控件使用此周期安排下一次唤醒。
pub fn interval(hwnd: HWND) -> Duration {
    let period = Timing::window(hwnd).period;
    if period.is_zero() { FALLBACK } else { period }
}

pub fn screen_interval(screen: HMONITOR) -> Duration {
    let period = Timing::on(screen).period;
    if period.is_zero() { FALLBACK } else { period }
}

pub fn longest_planned_gap(screen: HMONITOR) -> Duration {
    Timing::on(screen).longest_gap()
}

/// 预览窗口有独立消息线程。静止时只检测离开预览区，运动中按目标节奏唤醒，
/// 即使用户只选择 1 FPS，也不能让关闭动画把窗口多挡一秒。
pub fn preview_wait(pacer: &Pacer, moving: bool, endpoint: Option<Instant>) {
    let mut delay = Duration::from_millis(32);
    if moving {
        delay = delay.min(pacer.remaining());
        if let Some(end) = endpoint {
            delay = delay.min(end.saturating_duration_since(Instant::now()));
        }
    }
    wait_messages(delay);
}

pub fn preview_end(last: Instant, open: f32, closing: bool, duration: f32, close_ratio: f32) -> Option<Instant> {
    let fraction = if closing { open * close_ratio } else if open < 1. { 1. - open } else { return None };
    Some(last + Duration::from_secs_f32((fraction * duration).max(0.)))
}

/// 用上一次的计划时刻推进。遇到阻塞越过过期帧，不补画，也不把一次迟到永久累积到之后的帧。
#[derive(Default)]
pub struct Pacer {
    next: Option<Instant>,
    last: Option<Instant>,
    period: Duration,
}

impl Pacer {
    fn advance(&mut self, now: Instant, timing: Timing) -> bool {
        let period = timing.period;
        if period.is_zero() {
            self.reset();
            return true;
        }
        let planned = match self.next {
            Some(at) if self.period == period => at,
            _ => now,
        };
        let Some(late) = (now + timing.tolerance).checked_duration_since(planned) else { return false };
        let mut next = planned + period;
        if late >= period {
            let remainder = (late.as_nanos() % period.as_nanos()) as u64;
            next = now + timing.tolerance + (period - Duration::from_nanos(remainder));
        }
        self.period = period;
        self.last = Some(now);
        self.next = Some(next);
        true
    }

    pub fn reset(&mut self) {
        self.next = None;
        self.last = None;
    }

    pub fn due(&mut self, hwnd: HWND, now: Instant) -> bool {
        self.advance(now, Timing::window(hwnd))
    }

    /// 专用消息循环由可中断的时钟唤醒，不会在等待期间错过键盘或鼠标消息。
    pub fn timer_due(&mut self, hwnd: HWND, now: Instant) -> bool {
        self.advance(now, Timing { period: interval(hwnd), tolerance: Duration::ZERO })
    }

    pub fn remaining(&self) -> Duration {
        self.next.map_or(Duration::ZERO, |at| at.saturating_duration_since(Instant::now()))
    }
}

/// 每个活动窗口各有一个截止时间。一个绘制周期内所有成员共享同一个时间点。
#[derive(Default)]
pub struct Frames {
    clocks: Vec<(HWND, Pacer, bool)>,
    first: Option<Instant>,
    wake: Option<Instant>,
    budget: Option<Duration>,
    composition: bool,
    load: Load,
}

impl Frames {
    pub fn begin(&mut self, now: Instant) {
        self.first = Some(now);
        self.wake = None;
        self.budget = None;
        self.composition = false;
        for (_, _, used) in &mut self.clocks { *used = false; }
    }

    pub fn idle(&mut self) {
        // 一次性悬停反馈后可能马上收到下一条移动消息。保留未到期的节拍，但不为它唤醒。
        self.expire(Instant::now());
        self.load.reset();
    }

    fn expire(&mut self, now: Instant) {
        self.clocks.retain(|(_, clock, _)| clock.next.is_some_and(|at| at > now));
    }

    /// 只有窗口交接等明确依赖真实合成结果的动作才要求这一轮同步。
    pub fn require_composition(&mut self) {
        self.composition = true;
    }

    pub fn needs_composition(&self) -> bool {
        self.composition
    }

    /// 即使下一张动画画面还未到期，也应按时处理控件终态和窗口交接。
    pub fn wake_by(&mut self, at: Instant) {
        // 已经到期的回调在本轮处理。重复提交同一旧时限不能让消息泵空转。
        if self.first.is_some_and(|now| at <= now) { return; }
        self.wake = Some(self.wake.map_or(at, |prior| prior.min(at)));
    }

    /// 只为尚未画过的终点加一次唤醒，避免开场结束后持续绕开手动帧率上限。
    pub fn crosses(&self, end: Instant, hwnd: HWND) -> bool {
        self.clocks.iter().find(|(key, _, _)| *key == hwnd)
            .and_then(|(_, clock, _)| clock.last)
            .is_some_and(|last| last < end)
    }

    pub fn due_by(&mut self, hwnd: HWND, end: Instant) -> bool {
        self.wake_by(end);
        self.request_at(hwnd, Timing::window(hwnd), Some(end))
    }

    pub fn due(&mut self, hwnd: HWND) -> bool {
        self.request(hwnd, Timing::window(hwnd))
    }

    pub fn due_on(&mut self, hwnd: HWND, screen: HMONITOR) -> bool {
        self.request(hwnd, Timing::on(screen))
    }

    /// Dock 已经知道自己属于哪一屏。隐藏在屏幕边缘时不根据当前窗口位置重新猜测。
    pub fn dock_due(&mut self, hwnd: HWND, screen: HMONITOR, deadline: Option<Instant>) -> bool {
        if let Some(at) = deadline { self.wake_by(at); }
        self.request_at(hwnd, Timing::on(screen), deadline)
    }

    fn request(&mut self, hwnd: HWND, timing: Timing) -> bool {
        self.request_at(hwnd, timing, None)
    }

    fn request_at(&mut self, hwnd: HWND, timing: Timing, end: Option<Instant>) -> bool {
        let now = self.first.expect("begin precedes frame requests");
        let index = self.clocks.iter().position(|(id, _, _)| *id == hwnd).unwrap_or_else(|| {
            self.clocks.push((hwnd, Pacer::default(), false));
            self.clocks.len() - 1
        });
        let (_, clock, used) = &mut self.clocks[index];
        if *used { return false; }
        *used = true;
        let final_frame = end.is_some_and(|at| now >= at && clock.last.is_none_or(|last| last < at));
        let due = clock.advance(now, timing) || final_frame;
        if let Some(at) = clock.next {
            self.wake = Some(self.wake.map_or(at, |old| old.min(at)));
        }
        if due {
            clock.last = Some(now);
            let budget = if timing.period.is_zero() { FALLBACK } else { timing.period };
            self.budget = Some(self.budget.map_or(budget, |old| old.min(budget)));
        }
        due
    }

    /// 仅在确实推进了动画时统计工作量，等待屏幕和有意的限帧不参与过载判断。
    pub fn finish(&mut self, now: Instant) -> bool {
        self.clocks.retain(|(_, clock, used)| *used || clock.next.is_some_and(|at| at > now));
        if let Some(budget) = self.budget {
            // 本轮已经用完一个刷新周期时，先回消息泵读取最新输入，避免再阻塞到下一次合成。
            // 仅省去额外等待，不丢掉已提交的画面。窗口交接显式要求的同步不可省略。
            let busy = now.saturating_duration_since(self.first.unwrap());
            if !mixed_rates() && (busy < budget || self.wake.is_none_or(|at| at > now)) {
                self.composition = true;
            }
            if ADAPTIVE.load(Ordering::Acquire) {
                if self.load.observe(now, busy, budget) {
                    REDUCED_UNTIL.store(millis() + RECOVER_MS, Ordering::Release);
                }
            } else {
                self.load.reset();
            }
            true
        } else { false }
    }

    pub fn remaining(&self) -> Duration {
        self.wake.map_or(FALLBACK, |at| at.saturating_duration_since(Instant::now()))
    }
}

const OVERLOAD: Duration = Duration::from_millis(180);
const RECOVER_MS: u64 = 650;

fn millis() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// 开关和暂时的压力状态相互独立。静置后自然恢复，无需常驻监测线程。
pub fn decorations_reduced() -> bool {
    if !ADAPTIVE.load(Ordering::Acquire) { return false; }
    let deadline = REDUCED_UNTIL.load(Ordering::Acquire);
    deadline != 0 && millis() < deadline
}

#[derive(Default)]
struct Load {
    since: Option<Instant>,
    last: Option<Instant>,
}

impl Load {
    fn reset(&mut self) { *self = Self::default(); }

    fn observe(&mut self, now: Instant, work: Duration, budget: Duration) -> bool {
        if work <= budget {
            self.reset();
            return false;
        }
        // 非绘制间隙才属于空闲。一次昂贵的合成有可能耗费数个周期，本身不能重置连续过载。
        if self.last.is_none_or(|last| now.saturating_duration_since(last).saturating_sub(work) > budget * 5) {
            self.since = Some(now);
        }
        self.last = Some(now);
        now.saturating_duration_since(*self.since.get_or_insert(now)) >= OVERLOAD
    }
}

/// 每个有消息泵的线程至多持有一个高精度单次计时器。旧系统回退到带超时的消息等待。
struct WakeTimer(HANDLE);
impl Drop for WakeTimer {
    fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } }
}

thread_local! {
    static TIMER: Option<WakeTimer> = unsafe {
        CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).ok().map(WakeTimer)
    };
}

/// 等待窗口消息或单次截止时间，避免固定周期计时器在静止时继续唤醒。
pub fn wait_messages(delay: Duration) {
    wait_until(delay, None);
}

/// 无消息泵的预览工作线程用自动重置事件中断等待，调用者在等待期间持有事件。
pub fn wait_signal(event: HANDLE, delay: Duration) {
    wait_until(delay, Some(event));
}

fn wait_until(delay: Duration, event: Option<HANDLE>) {
    if delay.is_zero() { return; }
    let ms = delay.as_millis().saturating_add(1).min(u32::MAX as u128 - 1) as u32;
    TIMER.with(|timer| unsafe {
        if let Some(timer) = timer {
            let due = -(delay.as_nanos().div_ceil(100).min(i64::MAX as u128) as i64);
            if SetWaitableTimer(timer.0, &due, 0, None, None, false).is_ok() {
                let result = match event {
                    Some(signal) => WaitForMultipleObjects(&[signal, timer.0], false, ms + 1),
                    None => MsgWaitForMultipleObjectsEx(Some(&[timer.0]), ms + 1, QS_ALLINPUT, MWMO_INPUTAVAILABLE),
                };
                if result != WAIT_FAILED { return; }
            }
        }
        if let Some(signal) = event {
            let _ = WaitForSingleObject(signal, ms);
        } else {
            let _ = MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 使用虚拟刷新边界验证长期帧数和局部帧距，避免真实桌面负载干扰结果。
    #[test]
    fn caps_preserve_fractional_cadence_and_never_exceed_native() {
        let start = Instant::now();
        for hz in [59.94, 60., 90., 120., 144., 165., 240.] {
            let native = Duration::from_secs_f64(1. / hz);
            for limit in [0, 1, 24, 30, 60, 72, 75, 90, 120, 144, 165, 240, u32::MAX] {
                let timing = Timing::new(Some(native), limit, true);
                let mut pacer = Pacer::default();
                let fps = if limit == 0 { hz } else { hz.min(limit as f64) };
                let mut last = None;
                let mut count: u32 = 0;
                for i in 0..3600 {
                    let now = start + native * i;
                    if pacer.advance(now, timing) {
                        if let Some(previous) = last {
                            let gap = i - previous;
                            assert!(gap >= (hz / fps).floor() as u32 && gap <= (hz / fps).ceil() as u32,
                                "hz={hz}, limit={limit}, gap={gap}");
                        }
                        last = Some(i);
                        count += 1;
                    }
                }
                assert!((count as f64 - 3600. * fps / hz).abs() <= 1.01, "{hz} Hz, {limit} FPS: {count}");
            }
        }
    }

    #[test]
    fn skip_missed_deadlines_without_burst_and_reset_on_mode_change() {
        let mut pacer = Pacer::default();
        let now = Instant::now();
        let t = Timing::new(Some(Duration::from_millis(8)), 0, false);
        assert!(pacer.advance(now, t));
        assert!(!pacer.advance(now + Duration::from_millis(7), t));
        let after = now + Duration::from_millis(1001);
        assert!(pacer.advance(after, t));
        assert!(!pacer.advance(after, t));
        assert_eq!(pacer.next, Some(now + Duration::from_millis(1008)));
        assert!(pacer.advance(after, Timing::new(Some(Duration::from_millis(8)), 60, false)));
        pacer.reset();
        assert!(pacer.advance(after, t));
    }

    #[test]
    fn mixed_screens_keep_their_own_deadlines_across_short_input_bursts() {
        let mut frames = Frames::default();
        let start = Instant::now();
        let slow = Timing::new(Some(Duration::from_millis(16)), 0, false);
        let fast = Timing::new(Some(Duration::from_millis(8)), 0, false);
        let first = HWND(1usize as _);
        let second = HWND(2usize as _);
        for i in 0..=16 {
            let now = start + Duration::from_millis(i * 8);
            frames.begin(now);
            assert_eq!(frames.request(first, slow), i % 2 == 0);
            assert!(frames.request(second, fast));
            assert!(!frames.request(second, fast));
            assert!(frames.finish(now));
        }
        frames.expire(start + Duration::from_millis(129));
        frames.begin(start + Duration::from_millis(129));
        assert!(!frames.request(first, slow));
        frames.expire(start + Duration::from_millis(145));
        frames.begin(start + Duration::from_millis(145));
        assert!(frames.request(first, slow));
    }

    #[test]
    fn pressure_requires_sustained_work_and_ignores_idle_gaps() {
        let mut load = Load::default();
        let start = Instant::now();
        let budget = Duration::from_millis(8);
        let busy = Duration::from_millis(10);
        for i in 0..=20 {
            let now = start + Duration::from_millis(i * 10);
            assert_eq!(load.observe(now, busy, budget), i >= 18);
        }
        assert!(!load.observe(start + Duration::from_secs(2), busy, budget));
        assert!(!load.observe(start + Duration::from_secs(2), budget, budget));
        assert!(load.since.is_none());
    }

    #[test]
    fn low_caps_preserve_each_endpoint_without_spinning_on_stale_deadlines() {
        let start = Instant::now();
        let hwnd = HWND(1usize as _);
        let timing = Timing::new(Some(FALLBACK), 1, true);
        let mut frames = Frames::default();
        let first = start + Duration::from_millis(90);
        let second = start + Duration::from_millis(490);
        for (ms, end, due) in [
            (0, first, true), (9, first, false), (90, first, true), (91, first, false),
            (100, second, false), (490, second, true), (491, second, false), (1000, second, true),
        ] {
            let now = start + Duration::from_millis(ms);
            frames.begin(now);
            frames.wake_by(end);
            assert_eq!(frames.request_at(hwnd, timing, Some(end)), due, "t={ms}");
            assert!(!frames.request_at(hwnd, timing, Some(end)));
            assert!(frames.wake.is_some_and(|at| at > now));
            assert_eq!(frames.finish(now), due);
        }
    }

    #[test]
    fn preview_completion_and_closing_use_only_the_unfinished_motion() {
        let start = Instant::now();
        let until = |open, closing| preview_end(start, open, closing, 0.26, 0.6)
            .map(|end| end.duration_since(start).as_secs_f32());
        assert!((until(0.25, false).unwrap() - 0.195).abs() < 1e-6);
        assert!((until(0.25, true).unwrap() - 0.039).abs() < 1e-6);
        assert_eq!(until(1., false), None);
        assert_eq!(until(0., true), Some(0.));
    }

    #[test]
    fn disabled_timers_stay_off_and_decorations_never_speed_up() {
        assert_eq!(capped_period(0, 5), 0);
        assert_eq!(capped_period(90, 0), 90);
        assert_eq!(capped_period(90, 240), 90);
        assert_eq!(capped_period(90, 10), 100);
        assert_eq!(capped_period(22, 30), 34);
        assert_eq!(capped_period(160, 1), 1000);
    }

    #[test]
    fn planned_non_integer_gaps_are_not_dropped_frames() {
        for (hz, fps, ticks) in [(120, 0, 1), (120, 60, 2), (120, 75, 2), (144, 60, 3), (60, 240, 1)] {
            let period = Duration::from_secs_f64(1. / hz as f64);
            let longest = Timing::new(Some(period), fps, true).longest_gap();
            assert!(longest.abs_diff(period * ticks) <= Duration::from_nanos(4));
        }
    }

    #[test]
    fn controlled_handoff_requires_real_composition_without_a_due_animation() {
        let mut frames = Frames::default();
        let now = Instant::now();
        frames.begin(now);
        frames.require_composition();
        assert!(!frames.finish(now));
        assert!(frames.needs_composition());
        frames.begin(now + FALLBACK);
        assert!(!frames.needs_composition());
    }

    #[test]
    fn overdue_frames_return_to_input_but_handoffs_still_synchronize() {
        let start = Instant::now();
        let t = Timing::new(Some(Duration::from_millis(8)), 0, true);
        for required in [false, true] {
            let mut frames = Frames::default();
            frames.begin(start);
            assert!(frames.request(HWND::default(), t));
            if required { frames.require_composition(); }
            let late = start + Duration::from_millis(12);
            assert!(frames.finish(late));
            assert_eq!(frames.needs_composition(), required);
            frames.begin(late);
            assert!(frames.request(HWND::default(), t));
            assert!(frames.finish(late + Duration::from_millis(2)));
            assert!(frames.needs_composition());
        }
    }

    #[test]
    #[ignore = "changes process-local frame policy and clock state; run alone"]
    fn full_effects_are_default_and_switching_off_clears_load() {
        let mut frames = Frames::default();
        let t = Timing::new(Some(Duration::from_millis(8)), 0, false);
        let mut time = Instant::now();
        let mut busy = |count| {
            for _ in 0..count {
                frames.begin(time);
                assert!(frames.request(HWND(1usize as _), t));
                time += Duration::from_millis(52);
                frames.finish(time);
            }
        };
        assert!(!ADAPTIVE.load(Ordering::Acquire));
        busy(10);
        assert!(!decorations_reduced());
        configure(120, true);
        busy(2);
        assert!(!decorations_reduced());
        busy(6);
        assert!(decorations_reduced());
        configure(120, false);
        assert!(!decorations_reduced());
        configure(75, true);
        assert!(!decorations_reduced());
        assert_eq!(FPS_LIMIT.load(Ordering::Relaxed), 75);
        configure(0, false);
    }

    #[test]
    #[ignore = "uses the active Windows display clock; no screen capture, run separately"]
    fn observe_composition_cadence_on_current_monitor() {
        use windows::Win32::Graphics::Dwm::DwmFlush;
        let primary = crate::display::Display::primary();
        let mode = crate::display::refresh_periods().into_iter()
            .find(|(id, _)| *id == primary.id.0 as isize).and_then(|(_, rate)| rate)
            .expect("primary display did not report a mode");
        println!("primary={:.3}Hz scale={:.2} period={:.3}ms",
            1. / mode.as_secs_f64(), primary.scale, mode.as_secs_f64() * 1000.);
        for limit in [0, 60, 75] {
            let t = Timing::new(Some(mode), limit, true);
            let mut clock = Pacer::default();
            let mut samples = Vec::new();
            let mut last = None;
            for _ in 0..121 {
                unsafe { DwmFlush().unwrap(); }
                let now = Instant::now();
                if clock.advance(now, t) {
                    if let Some(prev) = last {
                        samples.push(now.duration_since(prev).as_secs_f64() * 1000.);
                    }
                    last = Some(now);
                }
            }
            samples.sort_unstable_by(f64::total_cmp);
            if samples.is_empty() {
                println!("limit={limit} no measurable compositor pacing in this session");
                continue;
            }
            let percentile = |p: usize| samples[(p * samples.len()).div_ceil(100) - 1];
            println!("limit={limit} scheduler intervals={} p50={:.3}ms p95={:.3}ms p99={:.3}ms",
                samples.len(), percentile(50), percentile(95), percentile(99));
        }
    }
}
