//! 共用一帧的时间，确保顶栏、弹层及共享图层按相同位置合成。业务计时仍然使用自己的时钟。
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

thread_local! {
    static FRAME:Cell<Option<Instant>>=const{Cell::new(None)};
}

pub(crate) fn now() -> Instant {
    FRAME.get().unwrap_or_else(Instant::now)
}

/// 有嵌套绘制时恢复外层时钟，不把事件处理或后台查询的时间带入下一帧。
pub(crate) struct FrameTime(Option<Instant>);

impl Drop for FrameTime {
    fn drop(&mut self) {
        FRAME.set(self.0);
    }
}

pub(crate) fn frame(at: Instant) -> FrameTime {
    FrameTime(FRAME.replace(Some(at)))
}

pub(crate) fn with_time<T>(at: Instant, draw: impl FnOnce() -> T) -> T {
    let _frame = frame(at);
    draw()
}

pub(crate) const OPEN_MS: f32 = 410.;
pub(crate) const CLOSE_MS: f32 = 320.;
pub(crate) const LAYOUT_MS: f32 = 220.;
pub(crate) const STYLE_MS: f32 = 155.;

/// 解析阻尼弹簧。用实际经过的时间求解，不积累上一帧的积分误差。速度为每秒变化量。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Spring {
    start: Option<Instant>,
    duration: Duration,
    from: f32,
    to: f32,
    velocity: f32,
    bounce: bool,
}

impl Spring {
    pub(crate) fn new(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            ..Self::default()
        }
    }
    pub(crate) fn jump(&mut self, value: f32) {
        *self = Self::new(value);
    }
    pub(crate) fn target(&self) -> f32 {
        self.to
    }
    /// 布局、首次字体栅格化和隐藏窗口的准备时间不占用可见轨迹。
    /// 与 jump 不同，反向时仍保留接手的位移和初速度。
    pub(crate) fn begin_visible(&mut self, at: Instant) {
        if let Some(start) = &mut self.start {
            *start = at;
        }
    }
    pub(crate) fn end(&self) -> Option<Instant> {
        self.start?.checked_add(self.duration)
    }
    pub(crate) fn running(&self, at: Instant) -> bool {
        self.start
            .is_some_and(|start| at.saturating_duration_since(start) < self.duration)
    }
    pub(crate) fn value(&self, at: Instant) -> f32 {
        self.sample(at).0
    }
    pub(crate) fn retarget(&mut self, target: f32, ms: f32, bounce: bool, at: Instant) {
        if !target.is_finite() {
            return;
        }
        if !ms.is_finite() || ms <= 0. {
            self.jump(target);
            return;
        }
        if self.to == target {
            return;
        }
        let (from, velocity) = self.sample(at);
        if from == target && velocity.abs() < 0.0001 {
            self.jump(target);
            return;
        }
        *self = Self {
            start: Some(at),
            duration: Duration::from_micros((ms.clamp(1., 60_000.) * 1000.).round() as u64),
            from,
            to: target,
            velocity,
            bounce,
        };
    }

    pub(crate) fn sample(&self, at: Instant) -> (f32, f32) {
        let Some(start) = self.start else {
            return (self.to, 0.);
        };
        let elapsed = at.saturating_duration_since(start);
        if elapsed >= self.duration {
            return (self.to, 0.);
        }
        if elapsed.is_zero() {
            return (self.from, self.velocity);
        }
        let seconds = self.duration.as_secs_f32();
        let t = elapsed.as_secs_f32() / seconds;
        let x = self.from - self.to;
        let v = self.velocity * seconds;
        // 轻弹只给容器用，初速为零时只越过终点约 2.1%。控件使用临界阻尼。
        let k = if self.bounce { 6.6 } else { 8. };
        let decay = (-k * t).exp();
        let u = v + k * x;
        let (offset, speed) = if self.bounce {
            let omega = k * 0.82;
            let (sin, cos) = (omega * t).sin_cos();
            (
                x * cos + u / omega * sin,
                v * cos - (omega * x + k * u / omega) * sin,
            )
        } else {
            (x + u * t, v - k * u * t)
        };
        // 在最后四分之一平滑消掉数值尾差。末帧位置和速度都精确落位。
        let a = ((t - 0.75) * 4.).clamp(0., 1.);
        let taper = 1. - a * a * (3. - 2. * a);
        let slope = -24. * a * (1. - a);
        (
            self.to + offset * decay * taper,
            (speed * taper + offset * slope) * decay / seconds,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_same_sample_is_used_by_nested_layout_and_composition() {
        let origin = Instant::now();
        with_time(origin, || {
            assert_eq!(now(), origin);
            with_time(origin + Duration::from_millis(20), || assert!(now() > origin));
            assert_eq!(now(), origin);
        });
        assert!(FRAME.get().is_none());
    }
    #[test]
    fn panel_lands_once_with_small_overshoot_and_an_exact_last_frame() {
        let start = Instant::now();
        let mut panel = Spring::default();
        panel.retarget(1., OPEN_MS, true, start);
        let mut max = 0f32;
        let mut crossings = 0;
        let mut previous = 0.;
        for ms in 0..=410 {
            let current = panel.value(start + Duration::from_millis(ms));
            if previous <= 1. && current > 1. {
                crossings += 1;
            }
            previous = current;
            max = max.max(current);
        }
        assert!((1.015..1.027).contains(&max));
        assert_eq!(crossings, 1);
        assert_eq!(panel.sample(start + Duration::from_millis(411)), (1., 0.));
        assert!(!panel.running(start + Duration::from_millis(411)));
    }
    #[test]
    fn reversing_keeps_current_position_and_velocity_at_any_refresh_rate() {
        let origin = Instant::now();
        let mut panel = Spring::default();
        panel.retarget(1., OPEN_MS, true, origin);
        for rate in [60u32, 120, 144, 165] {
            for fraction in [0.25, 0.5, 0.75] {
                let mut version = panel;
                let at = origin + Duration::from_secs_f32(fraction * OPEN_MS / 1000.);
                for n in 0..=(fraction * rate as f32 * 0.410) as u32 {
                    let sample = origin + Duration::from_secs_f64(n as f64 / rate as f64);
                    version.retarget(1., OPEN_MS, true, sample);
                }
                let old = panel.sample(at);
                version.retarget(0., CLOSE_MS, false, at);
                assert_eq!(version.sample(at), old);
                let reopen = at + Duration::from_millis(37);
                let mid = version.sample(reopen);
                version.retarget(1., OPEN_MS, true, reopen);
                assert_eq!(version.sample(reopen), mid);
                assert_eq!(version.sample(reopen + Duration::from_secs(1)), (1., 0.));
            }
        }
    }
    #[test]
    fn hidden_preparation_does_not_consume_the_first_visible_reverse_frame() {
        let now = Instant::now();
        let mut s = Spring::new(1.);
        s.retarget(0., CLOSE_MS, false, now);
        let turn = now + Duration::from_millis(65);
        let before = s.sample(turn);
        assert!(before.1 < 0.);
        s.retarget(1., OPEN_MS, true, turn);
        let visible = turn + Duration::from_millis(92);
        s.begin_visible(visible);
        assert_eq!(s.sample(visible), before);
        assert_eq!(s.sample(visible + Duration::from_millis(411)), (1., 0.));
    }
    #[test]
    fn repeated_target_and_reduced_motion_do_not_schedule_extra_frames() {
        let start = Instant::now();
        let mut spring = Spring::new(22.);
        spring.retarget(77., STYLE_MS, false, start);
        let mut last = 22.;
        for tick in 0..=160 {
            let time = start + Duration::from_millis(tick);
            spring.retarget(77., STYLE_MS, false, time);
            let p = spring.value(time);
            assert!(p >= last && p <= 77.);
            last = p;
        }
        assert!(!spring.running(start + Duration::from_millis(161)));
        spring.retarget(0., LAYOUT_MS, false, start + Duration::from_millis(180));
        spring.retarget(0., 0., false, start + Duration::from_millis(190));
        assert_eq!(spring.target(), 0.);
        assert!(!spring.running(start + Duration::from_millis(190)));
    }
}
