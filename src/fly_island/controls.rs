//! Semantic control state is local to each window. Host hit slots remain compact and transient.
//! Accessibility IDs survive a move but never silently change to a different operation.
use super::{
    animation::{blend, fade, mix, Feedback, Rect},
    identity::{self, Binding, Key, Role},
    IslandPanel, Target, Ui,
};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Inputs {
    pub bindings: Vec<Binding>,
    old: HashMap<Key, Binding>,
    focus: Option<Binding>,
    pressed: Option<(u32, Binding)>,
    next_access: u32,
    pub invalid: bool,
    pub hidden_body: bool,
    pub suppressed: Option<u32>,
    pub dx: f32,
    pub anchors: Vec<(u64, f32, f32)>,
}

impl Inputs {
    pub fn begin(&mut self, focus: Option<usize>, down: Option<u32>, reset: bool) {
        self.focus = focus
            .and_then(|i| self.bindings.get(i))
            .copied()
            .filter(|_| !reset);
        self.pressed = down.and_then(|id| self.bindings.get(id.checked_sub(1)? as usize).map(|v| (id, *v)));
        self.invalid = reset || self.pressed.is_none() && down.is_some();
        self.dx = 0.;
        self.hidden_body = false;
        self.anchors.clear();
        self.old.clear();
        if reset {
            self.bindings.clear()
        } else {
            self.old
                .extend(self.bindings.drain(..).map(|item| (item.key, item)));
        }
    }

    pub fn add(&mut self, key: Key, proof: u64) -> bool {
        let comparable = |old: Binding| old.key == key && (old.proof == proof || key.0 == Role::Toggle);
        let access = self.old.remove(&key).filter(|old| comparable(*old)).map_or_else(
            || {
                self.next_access = self.next_access.wrapping_add(1).max(1);
                self.next_access
            },
            |old| old.access,
        );
        let id = self.bindings.len() as u32 + 1;
        if let Some((_, old)) = self.pressed.filter(|(pressed, _)| *pressed == id) {
            self.invalid |= old.key != key || old.proof != proof;
        }
        self.bindings.push(Binding { key, proof, access });
        self.focus.is_some_and(|old| {
            comparable(old) || old.key == key && matches!(key.0, Role::Button | Role::Track)
        })
    }

    pub fn still_live(&self) -> bool {
        !self.invalid
            && self
                .pressed
                .is_none_or(|(id, _)| id as usize <= self.bindings.len())
    }
    pub fn anchor(&self, scroll: f32) -> Option<(u64, f32)> {
        self.anchors
            .iter()
            .filter(|(_, y, h)| y + h > scroll)
            .min_by(|(_, a, _), (_, b, _)| a.total_cmp(b))
            .map(|(key, y, _)| (*key, *y))
    }
}

impl IslandPanel {
    pub(super) fn bind(&mut self, target: Target, key: Key, proof: u64) -> u32 {
        let restore = matches!(&target, Target::Open(page) if self.navigation.restore == Some(*page));
        let spot = self.target(target);
        if self.inputs.add(key, proof) || restore {
            self.focus = Some(spot as usize - 1);
        }
        spot
    }

    pub(super) fn control(
        &mut self,
        ui: &mut Ui,
        id: u32,
        rect: Rect,
        selected: bool,
        radius: f32,
    ) -> Feedback {
        let (x, y, w, h) = rect;
        let hit_x = x + self.inputs.dx;
        let hot = !self.inputs.hidden_body && ui.hit(id, hit_x, y, w, h);
        let key = self.inputs.bindings[id as usize - 1].key;
        if ui.pressed.is_none() {
            self.inputs.suppressed = None;
        }
        let down = ui.pressed == Some(id) && self.inputs.suppressed != Some(id) && !self.inputs.invalid;
        let state = self
            .motion
            .feedback(key, hot, down, selected, self.focus == Some(id as usize - 1));
        if matches!(key.0, Role::Item | Role::Toggle | Role::Tile) {
            self.inputs.anchors.push((identity::token(key), y, h));
        }
        self.motion.record(key, rect, radius);
        self.ranges[id as usize - 1] = (y, h);
        state
    }

    pub(super) fn surface(&self, ui: &mut Ui, rect: Rect, radius: f32, tone: u8, state: Feedback) {
        let (x, y, w, h) = rect;
        let theme = self.theme;
        let inset = state.down * 1.25;
        let inner = (x + inset, y + inset, w - 2. * inset, h - 2. * inset);
        let intensity = (tone as f32 + 17. * state.hot + 15. * state.down + 4. * state.focus).round() as u8;
        let mut fill = theme.shade(intensity);
        if h > 38. && state.on > 0. {
            fill = blend(fill, fade(theme.highlight, 0.19), state.on);
        }
        if self.liquid && !theme.contrast {
            let edge = if theme.light {
                (255, 255, 255, 64)
            } else {
                (212, 230, 255, 24)
            };
            fill = blend(fill, edge, 0.15 + 0.09 * state.hot);
            ui.outline(
                inner.0 + 0.4,
                inner.1 + 0.4,
                inner.2 - 0.8,
                inner.3 - 0.8,
                radius,
                0.8,
                fade(edge, state.appear),
            );
        }
        ui.fill(
            inner.0,
            inner.1,
            inner.2,
            inner.3,
            radius,
            fade(fill, state.appear),
        );
        self.glow(ui, inner, radius, state);
        if h > 38. && state.on > 0. {
            ui.fill(
                x + 4.,
                y + 11.,
                2.5,
                h - 22.,
                1.25,
                fade(theme.highlight, state.on),
            );
        }
    }

    pub(super) fn glow(&self, ui: &mut Ui, rect: Rect, radius: f32, state: Feedback) {
        if !self.liquid || self.theme.contrast || state.hot < 0.01 {
            return;
        }
        if let Some((x, y)) = ui.pointer() {
            ui.light(
                rect,
                radius,
                (x - self.inputs.dx, y),
                78.,
                (226, 244, 255, (state.hot * (21. + 21. * state.down)) as u8),
                (state.hot * 106.) as u8,
            );
        }
    }

    pub(super) fn mark_control(&self, ui: &mut Ui, rect: Rect, radius: f32, state: Feedback) {
        let (x, y, w, h) = rect;
        let theme = self.theme;
        if state.focus > 0.001 {
            ui.outline(
                x + 1.,
                y + 1.,
                w - 2.,
                h - 2.,
                radius,
                1.6,
                fade(theme.highlight, 0.48 + state.focus * 0.52),
            );
        } else if theme.contrast {
            ui.outline(x + 1., y + 1., w - 2., h - 2., radius, 0.85, theme.foreground);
        }
    }

    pub(super) fn switch(&self, ui: &mut Ui, x: f32, y: f32, state: Feedback) {
        let theme = self.theme;
        let p = state.on;
        let track = blend(theme.shade(if theme.light { 78 } else { 64 }), theme.accent, p);
        let thumb = blend(
            if theme.light || theme.contrast {
                theme.background
            } else {
                (255, 255, 255, 255)
            },
            theme.on_accent,
            p,
        );
        let cx = x + mix(10., 26., p);
        ui.fill(x, y, 36., 20., 10., track);
        if theme.contrast {
            ui.outline(x, y, 36., 20., 10., 1., theme.foreground);
        } else {
            ui.circle(cx, y + 11.2, 8., (0, 0, 0, 48));
        }
        let stretch = p * (1. - p) * 8. + state.down;
        ui.fill(cx - 8. - stretch * 0.5, y + 2., 16. + stretch, 16., 8., thumb);
    }

    pub(super) fn cancel_gesture(&mut self) {
        if let Some((id, _, _)) = &self.pressed {
            self.inputs.suppressed = Some(*id);
        }
        self.pressed = None;
        self.scrub = None;
        self.dragging = false;
        self.inputs.invalid = true;
    }

    pub(super) fn dispatch_at(&mut self, index: usize, action: Target) {
        if self.inputs.hidden_body && index >= self.first_content {
            return;
        }
        self.dispatch(action);
    }
}
