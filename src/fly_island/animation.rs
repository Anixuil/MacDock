//! Per-window geometry, colours and control values. Drawing twice at the same frame time is
//! idempotent. No bitmaps or view contents live here, including while a card is disappearing.
use super::{
    identity::{token, Key, Role},
    Opening, Page, Palette, Rgba, Ui, View,
};
use crate::island::motion::{self, Spring, LAYOUT_MS, STYLE_MS};
use std::{collections::HashMap, time::Instant};

pub(super) type Rect = (f32, f32, f32, f32);

pub(super) fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub(super) fn blend(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let channel = |a: u8, b: u8| mix(a as f32, b as f32, t.clamp(0., 1.)).round() as u8;
    (
        channel(a.0, b.0),
        channel(a.1, b.1),
        channel(a.2, b.2),
        channel(a.3, b.3),
    )
}

pub(super) fn fade(mut color: Rgba, opacity: f32) -> Rgba {
    color.3 = (color.3 as f32 * opacity.clamp(0., 1.)).round() as u8;
    color
}

pub(super) fn sense(v: &View, theme: Palette) -> bool {
    crate::flyout::motion() && !super::settings::flag(&v.options, "motion_off") && !theme.contrast
}

fn colors_match(a: Palette, b: Palette) -> bool {
    a.foreground == b.foreground
        && a.secondary == b.secondary
        && a.background == b.background
        && a.accent == b.accent
        && a.on_accent == b.on_accent
        && a.highlight == b.highlight
        && a.light == b.light
        && a.contrast == b.contrast
}

struct Colors {
    start: Palette,
    target: Palette,
    amount: Spring,
}

impl Colors {
    fn at(&self, at: Instant) -> Palette {
        let p = self.amount.value(at).clamp(0., 1.);
        let a = self.start;
        let b = self.target;
        let background = blend(a.background, b.background, p);
        // Do not interpolate ink through the same grey as an inverting background.
        let ink = if a.light == b.light {
            p
        } else {
            let brightness =
                0.21 * background.0 as f32 + 0.72 * background.1 as f32 + 0.07 * background.2 as f32;
            if (brightness > 131.) == b.light {
                1.
            } else {
                0.
            }
        };
        Palette {
            background,
            foreground: blend(a.foreground, b.foreground, ink),
            secondary: blend(a.secondary, b.secondary, ink),
            accent: blend(a.accent, b.accent, p),
            on_accent: blend(a.on_accent, b.on_accent, p),
            highlight: blend(a.highlight, b.highlight, ink),
            light: if ink < 0.5 { a.light } else { b.light },
            contrast: b.contrast,
        }
    }

    fn update(&mut self, target: Palette, enabled: bool, at: Instant) -> Palette {
        if !enabled || self.target.contrast {
            self.amount.jump(1.);
            self.start = target;
            self.target = target;
        } else if !colors_match(self.target, target) {
            self.start = self.at(at);
            self.target = target;
            self.amount.jump(0.);
            self.amount.retarget(1., STYLE_MS, false, at);
        }
        self.at(at)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Screen {
    pub page: Page,
    depth: usize,
    inner: usize,
    pub step: usize,
    detached: bool,
    date: i32,
    drag: bool,
}

impl Screen {
    fn of(view: &View) -> Self {
        let date = if matches!(view.page, Page::Calendar | Page::Notes | Page::Tasks) {
            view.rows
                .iter()
                .find_map(|row| {
                    let super::Row::Heading(s) = row else { return None };
                    let mut parts = s.split_whitespace().next()?.split('-');
                    let y = parts.next()?.parse::<i32>().ok()?;
                    let m = parts.next()?.parse::<i32>().ok()?;
                    let day = parts.next().map_or(Some(0), |d| d.parse::<i32>().ok())?;
                    ((1..=9999).contains(&y) && (1..=12).contains(&m) && (0..=31).contains(&day))
                        .then(|| y * 10000 + m * 100 + day)
                })
                .unwrap_or_default()
        } else {
            0
        };
        Self {
            page: view.page,
            depth: view.stack.len(),
            inner: view.page_scroll.iter().filter(|(p, _)| *p == view.page).count(),
            step: if view.page == Page::Wizard { view.step } else { 0 },
            detached: view.detached,
            date,
            drag: view.opening == Opening::Drag,
        }
    }
    fn direction(self, old: Self) -> f32 {
        if self.page == old.page {
            let a = (self.step, self.inner, self.date);
            let b = (old.step, old.inner, old.date);
            if a > b {
                1.
            } else if a < b {
                -1.
            } else {
                0.
            }
        } else if self.depth > old.depth {
            1.
        } else if self.depth < old.depth {
            -1.
        } else {
            0.
        }
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) enum Prop {
    X,
    Y,
    Width,
    Height,
    Hot,
    Down,
    On,
    Focus,
    Value,
    Reveal,
    Change,
    Space,
}
#[derive(Clone, Copy, Default)]
pub(super) struct Feedback {
    pub hot: f32,
    pub down: f32,
    pub on: f32,
    pub focus: f32,
    pub appear: f32,
}

struct Channel {
    value: Spring,
    seen: bool,
}

#[derive(Debug, Clone, Copy)]
struct Card {
    rect: Rect,
    radius: f32,
    seen: bool,
}
struct Leaving {
    rect: Rect,
    radius: f32,
    progress: Spring,
}

pub(super) struct Motion {
    pub at: Instant,
    pub enabled: bool,
    pub running: bool,
    /// 在本帧遍历可见控件时顺带记录最近的结束时刻，避免消息泵高频扫描所有通道。
    pub deadline: Option<Instant>,
    pub moving: bool,
    pub entered: bool,
    pub fresh: bool,
    settle: bool,
    pub previous: Option<Screen>,
    screen: Option<Screen>,
    size: (u32, u32),
    channels: HashMap<(Key, Prop), Channel>,
    cards: HashMap<Key, Card>,
    removals: Vec<Leaving>,
    colors: Colors,
    entrance: Spring,
    axis: Spring,
    permissions: u64,
    pub invalidate: bool,
}

#[test]
fn earliest_control_deadline_survives_mixed_channel_durations() {
    let mut state = Motion::new(Palette::from_options(&serde_json::Value::Null));
    state.enabled = true;
    state.settle = false;
    let key = Key::new(Role::Item, 9);
    state.value(key, Prop::X, 1., 0., 220.);
    state.value(key, Prop::Hot, 1., 0., 120.);
    state.value(key, Prop::Focus, 1., 0., 150.);
    assert_eq!(state.deadline, Some(state.at + std::time::Duration::from_millis(120)));
    assert!(state.running && state.moving);
}

impl Motion {
    pub fn new(theme: Palette) -> Self {
        Self {
            at: motion::now(),
            enabled: false,
            running: false,
            deadline: None,
            moving: false,
            entered: false,
            fresh: true,
            settle: true,
            previous: None,
            screen: None,
            size: (0, 0),
            channels: HashMap::new(),
            cards: HashMap::new(),
            removals: Vec::new(),
            colors: Colors {
                start: theme,
                target: theme,
                amount: Spring::new(1.),
            },
            entrance: Spring::new(1.),
            axis: Spring::default(),
            permissions: 0,
            invalidate: false,
        }
    }
    pub fn begin(&mut self, v: &View, ui: &Ui) -> Palette {
        self.at = motion::now();
        let theme = Palette::from_options(&v.options);
        let was_enabled = self.enabled;
        self.enabled = sense(v, theme);
        let size = (ui.w.to_bits(), ui.island_scale().to_bits());
        let screen = Screen::of(v);
        let permissions = token(
            [
                "enabled",
                "clipboard",
                "clipboard_rich",
                "messages",
                "notifications",
                "agents",
                "approvals",
                "mail",
                "translate",
                "music",
                "lyrics",
                "music_cover",
                "devices",
                "tools_shelf_off",
                "tools_notes_off",
                "tools_tasks_off",
            ]
            .map(|key| super::settings::flag(&v.options, key)),
        );
        self.previous = self.screen.replace(screen);
        self.entered = self.previous.is_some_and(|old| old != screen);
        let source_changed = !v.page.is_setting() && !self.entered && self.permissions != permissions;
        // 工具菜单比详情页窄。两页之间同一缩放下的伸缩属于导航，不能中断名称交接。
        let tool_route = self.previous.is_some_and(|old| {
            !old.detached && !screen.detached && (old.page == Page::Home) != (screen.page == Page::Home)
        });
        let resized = self.size.1 != size.1 || self.size.0 != size.0 && !tool_route;
        self.invalidate = resized || source_changed || self.previous.is_none();
        self.fresh = self.entered || self.invalidate;
        // Re-enabling motion must not reveal every live control from zero again.
        self.settle = self.fresh || !was_enabled;
        self.size = size;
        self.permissions = permissions;
        if self.fresh || !self.enabled {
            self.channels.clear();
            self.cards.clear();
            self.removals.clear();
        }
        let can_enter = self.enabled
            && !self.invalidate
            && self.entered
            && !screen.drag
            && !self.previous.is_some_and(|old| old.drag)
            && v.opening != Opening::Request;
        if can_enter {
            let direction = screen.direction(self.previous.unwrap());
            let remaining = self.entrance.value(self.at).clamp(0., 1.);
            self.entrance.jump(0.28 + 0.16 * (1. - remaining));
            self.entrance.retarget(1., LAYOUT_MS, false, self.at);
            self.axis
                .jump(direction * if screen.page == Page::Wizard { 15. } else { 9. });
            self.axis.retarget(0., LAYOUT_MS, false, self.at);
        } else if self.fresh || !self.enabled {
            self.entrance.jump(1.);
            self.axis.jump(0.);
        }
        let current = self
            .colors
            .update(theme, self.enabled && !self.invalidate, self.at);
        self.moving = self.axis.running(self.at);
        self.deadline = [self.axis, self.entrance, self.colors.amount].iter()
            .filter_map(Spring::end).filter(|&end| end > self.at).min();
        self.running = self.deadline.is_some();
        current
    }

    pub fn opacity(&self) -> f32 {
        self.entrance.value(self.at).clamp(0., 1.)
    }
    pub fn shift(&self) -> f32 {
        self.axis.value(self.at)
    }
    pub fn transitioning(&self) -> bool {
        self.entrance.running(self.at)
    }

    pub fn value(&mut self, key: Key, property: Prop, to: f32, initial: f32, ms: f32) -> f32 {
        if !self.enabled {
            return to;
        }
        let channel = self.channels.entry((key, property)).or_insert_with(|| Channel {
            value: Spring::new(if self.settle { to } else { initial }),
            seen: false,
        });
        channel.seen = true;
        channel.value.retarget(to, ms, false, self.at);
        let running = channel.value.running(self.at);
        self.running |= running;
        if let Some(end) = channel.value.end().filter(|&end| end > self.at) {
            self.deadline = Some(self.deadline.map_or(end, |last| last.min(end)));
        }
        self.moving |= running && matches!(property, Prop::X | Prop::Y | Prop::Space);
        channel.value.value(self.at)
    }

    pub fn smooth(&mut self, key: Key, property: Prop, to: f32) -> f32 {
        self.value(key, property, to, to, LAYOUT_MS)
    }

    pub fn progress(&mut self, key: Key, to: f32, width_px: f32, ms: f32) -> f32 {
        let to = if to.is_finite() { to.clamp(0., 1.) } else { 0. };
        let tiny = self
            .channels
            .get(&(key, Prop::Value))
            .is_some_and(|ch| !ch.value.running(self.at) && (ch.value.target() - to).abs() * width_px < 0.4);
        // A day-long timer must not schedule a new series of frames for a subpixel tick.
        self.value(key, Prop::Value, to, to, if tiny { 0. } else { ms })
            .clamp(0., 1.)
    }

    pub fn offset(&mut self, key: Key, x: f32, y: f32, hold: bool) -> (f32, f32) {
        // Capture takes over the displayed position. Never finish a spring under the pressed finger.
        let mut axis = |prop, to| {
            if hold {
                if let Some(ch) = self.channels.get_mut(&(key, prop)) {
                    ch.seen = true;
                    ch.value.jump(ch.value.value(self.at));
                    return ch.value.target();
                }
            }
            self.smooth(key, prop, to)
        };
        (axis(Prop::X, x), axis(Prop::Y, y))
    }

    pub fn feedback(&mut self, key: Key, hot: bool, down: bool, on: bool, focus: bool) -> Feedback {
        let mut animate = |p, active, ms| {
            self.value(key, p, if active { 1. } else { 0. }, 0., ms)
                .clamp(0., 1.)
        };
        let hot = animate(Prop::Hot, hot, 125.);
        let down = animate(Prop::Down, down, if down { 80. } else { 140. });
        let focus = animate(Prop::Focus, focus, 115.).max(if focus { 0.45 } else { 0. });
        let value = if on { 1. } else { 0. };
        let on = self.value(key, Prop::On, value, value, STYLE_MS).clamp(0., 1.);
        let appear = if matches!(key.0, Role::Tile | Role::Item | Role::Button | Role::Toggle) {
            self.value(key, Prop::Reveal, 1., 0.25, STYLE_MS).clamp(0., 1.)
        } else {
            1.
        };
        Feedback {
            hot,
            down,
            on,
            focus,
            appear,
        }
    }

    pub fn record(&mut self, key: Key, rect: Rect, radius: f32) {
        if self.enabled && matches!(key.0, Role::Tile | Role::Item | Role::Toggle) {
            self.cards.insert(
                key,
                Card {
                    rect,
                    radius,
                    seen: true,
                },
            );
        }
    }

    pub fn finish(&mut self, ui: &mut Ui, theme: Palette) {
        self.channels
            .retain(|_, channel| std::mem::take(&mut channel.seen));
        let at = self.at;
        self.cards.retain(|_, card| {
            if std::mem::take(&mut card.seen) {
                return true;
            }
            if self.removals.len() < 12 {
                let mut progress = Spring::new(1.);
                progress.retarget(0., 135., false, at);
                self.removals.push(Leaving {
                    rect: card.rect,
                    radius: card.radius,
                    progress,
                });
            }
            false
        });
        self.removals.retain(|row| row.progress.running(at));
        for row in &self.removals {
            if let Some(end) = row.progress.end() {
                self.deadline = Some(self.deadline.map_or(end, |last| last.min(end)));
            }
            let (x, y, w, h) = row.rect;
            let p = row.progress.value(at);
            if ui.intersects_y(y, h) {
                let inset = (1. - p) * 3.;
                // Only a neutral outline survives removal. It creates no input or accessibility node.
                ui.outline(
                    x + inset,
                    y + inset,
                    w - 2. * inset,
                    h - 2. * inset,
                    row.radius,
                    0.8,
                    theme.shade((22. * p) as u8),
                );
            }
        }
        self.running |= !self.removals.is_empty();
    }
}
