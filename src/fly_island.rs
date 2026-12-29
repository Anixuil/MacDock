//! 灵动岛的即时模式视图。一个控件只分配一个操作语义，键盘、鼠标与拖放共用同一份目标表。
use crate::flyout::{Cmd, Content, Spot, Ui, MARGIN};
use crate::i18n::t;
use crate::island::accessibility::{self, Element};
use crate::island::api::{Action, Page, Row, TrackCard};
use crate::island::settings;
use crate::island::state::{Opening, Target, View};
use crate::island::theme::{Palette, Rgba};
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

const INSET: f32 = 16.;
const PAD_Y: f32 = 12.;
const TOOL_PANEL_WIDTH: f32 = 336.;
const TOOL_TEXT_SIZE: f32 = 12.5;
// 只包含页名和工具栏。动态提示、表单以及权限相关内容从该区域下方开始绘制。
pub(crate) const PUBLIC_HEADER_HEIGHT: f32 = 35.;
// Grow only while a transition actually needs a layer. A 200% detached panel and its
// nested controls fit without reallocating, even while the reveal edge moves.
const PAGE_BUFFER_LIMIT: usize = 16 * 1024 * 1024;
const ROW_BUFFER_LIMIT: usize = 2 * 1024 * 1024;
mod animation;
mod battery;
mod controls;
mod handoff;
mod identity;
mod weather;
#[cfg(test)]
mod motion_tests;
#[cfg(test)]
mod raster_tests;
#[cfg(test)]
mod route_tests;
mod wrap;

use crate::island::shared::{Hero, Mask};
use crate::island::theme::{Material, PanelStyle};
use animation::{blend, fade, mix, Motion, Prop};
use controls::Inputs;
use handoff::{Anchor, Navigation, PlayerHandoff, TrackPlacement};
use identity::{token, Identity, Key, Role};

pub(crate) struct IslandPanel {
    pub view: Rc<RefCell<View>>,
    targets: Vec<Target>,
    theme: Palette,
    ranges: Vec<(f32, f32)>,
    labels: Vec<(String, Option<bool>)>,
    descriptions: Vec<(f32, f32, String)>,
    first_content: usize,
    tool_columns: usize,
    reordering: bool,
    navigation: Navigation,
    player: PlayerHandoff,
    motion: Motion,
    inputs: Inputs,
    wrapping: wrap::WrapCache,
    weather_art: weather::WeatherArt,
    page_buffer: Vec<u8>,
    row_buffer: Vec<u8>,
    liquid: bool,
    focus: Option<usize>,
    pressed: Option<(u32, POINT, Target)>,
    version: u64,
    presented: u64,
    dragging: bool,
    scrub: Option<(u32, f32)>,
}

impl IslandPanel {
    /// Exercise the same grid activation as a pointer click, without querying the real cursor.
    /// Call after a Home frame and populate the destination rows before the next frame.
    #[cfg(test)]
    pub(crate) fn preview_open_tool(&mut self, page: Page, scroll: f32) -> bool {
        if self.view.borrow().page != Page::Home || self.view.borrow().intent.is_some() {
            return false;
        }
        let Some(index) = self
            .targets
            .iter()
            .enumerate()
            .skip(self.first_content)
            .find_map(|(index, item)| matches!(item,Target::Open(tool) if *tool==page).then_some(index))
        else {
            return false;
        };
        self.dispatch_at(index, Target::Open(page));
        let mut view = self.view.borrow_mut();
        if !matches!(view.intent.take(),Some(Target::Open(tool)) if tool==page) {
            return false;
        }
        view.navigate(page, scroll);
        true
    }

    pub fn new(view: Rc<RefCell<View>>) -> Self {
        let theme = Palette::from_options(&view.borrow().options);
        Self {
            view,
            theme,
            targets: Vec::new(),
            ranges: Vec::new(),
            labels: Vec::new(),
            descriptions: Vec::new(),
            first_content: 0,
            tool_columns: 1,
            reordering: false,
            navigation: Navigation::default(),
            player: PlayerHandoff::default(),
            motion: Motion::new(theme),
            inputs: Inputs::default(),
            wrapping: wrap::WrapCache::default(),
            weather_art: weather::WeatherArt::default(),
            page_buffer: Vec::new(),
            row_buffer: Vec::new(),
            liquid: false,
            focus: None,
            pressed: None,
            version: 0,
            presented: 0,
            dragging: false,
            scrub: None,
        }
    }

    fn target(&mut self, target: Target) -> u32 {
        let name = match target {
            Target::Open(Page::Home) => t("Open tools"),
            Target::Open(page) => page.label(),
            Target::Close => t("Close"),
            Target::Back => t("Back"),
            Target::Detach => t("Open in a separate window"),
            Target::PinWindow => t("Always on top"),
            Target::ResizeWindow => t("Change window width"),
            Target::Reorder(..) => t("Tool order"),
            Target::Invoke(_) => "",
        };
        self.labels.push((name.to_string(), None));
        self.ranges.push((0., 34.));
        self.targets.push(target);
        self.targets.len() as u32
    }

    fn set_label(&mut self, id: u32, name: &str, checked: Option<bool>) {
        self.labels[id as usize - 1] = (limited(name, 260), checked);
    }

    fn icon(&mut self, ui: &mut Ui, cx: f32, cy: f32, glyph: char, target: Target, selected: bool) {
        let key = identity::header_key(&target);
        let id = self.bind(target, key, key.1);
        let rect = (cx - 15., cy - 15., 30., 30.);
        let state = self.control(ui, id, rect, selected, 14.);
        let color = blend(
            self.theme.shade((18. + state.hot * 22. + state.down * 19.) as u8),
            self.theme.accent,
            state.on,
        );
        ui.circle(cx, cy, 14. - 1.2 * state.down, color);
        self.glow(ui, rect, 14., state);
        let fg = blend(self.theme.secondary, self.theme.foreground, state.hot);
        ui.glyph(
            cx,
            cy,
            glyph,
            14. - state.down * 1.6,
            blend(fg, self.theme.on_accent, state.on),
        );
        self.mark_control(ui, rect, 14., state);
    }

    /// 工具层不重复顶栏名称。原有标题行用来搜索，设置和关闭仍在右侧。
    fn tool_bar(&mut self, ui: &mut Ui) {
        let cy = 17.;
        let w = ui.w;
        let width = w - 70.;
        let target = Target::Open(Page::Search);
        let key = identity::header_key(&target);
        let id = self.bind(target, key, key.1);
        let rect = (0., 2., width, 30.);
        let reveal = self.navigation.reveal(&self.motion);
        // 返回时工具名称要经过搜索行。文字交接完成再显示搜索框并开放命中。
        self.inputs.hidden_body = reveal < 0.4;
        let mut state = self.control(ui, id, rect, false, 13.);
        state.appear *= reveal;
        self.surface(ui, rect, 13., 15, state);
        let ink = fade(
            blend(self.theme.secondary, self.theme.foreground, state.hot),
            reveal,
        );
        ui.glyph(16., cy, Page::Search.glyph(), 13., ink);
        ui.text_mid(31., cy, Page::Search.label(), 12., 400, ink, width - 39.);
        self.mark_control(ui, rect, 13., state);
        self.inputs.hidden_body = false;
        self.icon(
            ui,
            w - 50.,
            cy,
            Page::Settings.glyph(),
            Target::Open(Page::Settings),
            false,
        );
        self.icon(ui, w - 15., cy, '\u{E711}', Target::Close, false);
    }

    fn page_header(&mut self, ui: &mut Ui, v: &View) {
        let w = ui.w;
        let cy = 17.;
        let mut x = 3.;
        if !v.stack.is_empty() && v.page != Page::Wizard {
            self.icon(ui, 15., cy, '\u{E72B}', Target::Back, false);
            x = 39.;
        }
        let mut right = w - 15.;
        self.icon(ui, right, cy, '\u{E711}', Target::Close, false);
        right -= 35.;
        if v.detached {
            self.icon(
                ui,
                right,
                cy,
                '\u{E718}',
                Target::PinWindow,
                settings::flag(&v.options, "popout_top"),
            );
            right -= 35.;
            self.icon(ui, right, cy, '\u{E9A6}', Target::ResizeWindow, false);
            right -= 35.;
        }
        if v.page != Page::Wizard && !v.detached {
            if v.page == Page::Settings {
                self.icon(
                    ui,
                    right,
                    cy,
                    Page::Search.glyph(),
                    Target::Open(Page::Search),
                    false,
                );
                right -= 35.;
            }
            if v.page != Page::Settings {
                self.icon(
                    ui,
                    right,
                    cy,
                    Page::Settings.glyph(),
                    Target::Open(Page::Settings),
                    v.page.is_setting(),
                );
                right -= 35.;
            }
            if v.page.is_detachable() {
                self.icon(ui, right, cy, '\u{E8A7}', Target::Detach, false);
                right -= 35.;
            }
            if settings::flag(&v.options, "enabled") {
                self.icon(ui, right, cy, '\u{E712}', Target::Open(Page::Home), false);
                right -= 35.;
            }
        }
        if v.page == Page::Wizard {
            let progress = format!("{} / 3", v.step + 1);
            ui.text_mid(right - 23., cy, &progress, 12., 500, self.theme.secondary, 40.);
            right -= 40.;
        }
        let anchor = Anchor {
            icon: (x + 10., cy),
            title: (x + 28., cy),
            width: (right - x - 24.).max(60.),
            pane: w,
        };
        if !self.navigation.header(v.page, anchor) {
            let reveal = self.motion.opacity() * self.navigation.reveal(&self.motion);
            ui.glyph(
                x + 10.,
                cy,
                v.page.glyph(),
                18.,
                fade(self.theme.icon(v.page), reveal),
            );
            ui.text_mid(
                x + 28.,
                cy,
                v.page.label(),
                16.,
                600,
                fade(self.theme.foreground, reveal),
                anchor.width,
            );
        }
    }

    fn header(&mut self, ui: &mut Ui, v: &View) -> f32 {
        if v.page == Page::Home {
            self.tool_bar(ui);
        } else {
            self.page_header(ui, v);
        }
        let w = ui.w;
        let mut y = PUBLIC_HEADER_HEIGHT + 7.;
        if let Some(note) = &v.banner {
            let key = Key::new(Role::Banner, note);
            let p =
                self.motion.value(key, Prop::Reveal, 1., 0.4, 155.) * self.navigation.reveal(&self.motion);
            let top = y - 3. * (1. - p);
            ui.fill(
                0.,
                top,
                w,
                32.,
                10.,
                if self.theme.contrast {
                    self.theme.background
                } else {
                    fade((58, 116, 182, 65), p)
                },
            );
            ui.smooth_label_mid(
                11.,
                top + 16.,
                &limited(note, 164),
                12.5,
                fade(self.theme.foreground, p),
                Some(w - 22.),
            );
            self.descriptions.push((top, 32., limited(note, 260)));
            y += 38.;
        }
        y
    }

    /// 使用当前字体和缩放下最长的工具名决定列数，避免长译名被挤成相同的省略号。
    fn home(&mut self, ui: &mut Ui, v: &View, y: f32) -> f32 {
        const GAP: f32 = 3.;
        const HEIGHT: f32 = 34.;
        let hold = self.pressed.is_some() || self.dragging;
        let labels: Vec<_> = v
            .tools
            .iter()
            .map(|&page| {
                let name = handoff::name(page);
                (page, name, ui.text_w(name, TOOL_TEXT_SIZE, 500))
            })
            .collect();
        let widest = labels.iter().map(|(_, _, width)| *width).fold(0., f32::max);
        let columns = ((ui.w + GAP) / (widest + 8. + GAP)).floor().clamp(1., 4.) as usize;
        self.tool_columns = columns;
        let stride = (ui.w + GAP) / columns as f32;
        let width = stride - GAP;
        for (i, (page, name, text_width)) in labels.into_iter().enumerate() {
            let key = Key::new(Role::Tile, page);
            let (left, top) = self.motion.offset(
                key,
                (i % columns) as f32 * stride,
                y + (i / columns) as f32 * (HEIGHT + GAP),
                hold,
            );
            let top = top.max(y);
            let id = self.bind(Target::Open(page), key, key.1);
            let rect = (left, top, width, HEIGHT);
            let state = self.control(ui, id, rect, false, 9.);
            if !ui.intersects_y(top, HEIGHT) && !self.navigation.active() {
                continue;
            }
            // 静止时只绘制名称，悬停、按下和键盘焦点才出现底色。
            let tone = state.hot * 22. + state.down * 22. + state.focus * 9.;
            let inset = state.down * 1.25;
            ui.fill(
                left + inset,
                top + inset,
                width - 2. * inset,
                HEIGHT - 2. * inset,
                9.,
                fade(self.theme.shade(tone as u8), state.appear),
            );
            self.glow(ui, rect, 9., state);
            let tx = left + (width - text_width.min(width - 8.)) * 0.5;
            let cy = top + HEIGHT * 0.5 + state.down * 0.7;
            let anchor = Anchor {
                icon: (tx - 18., cy),
                title: (tx, cy),
                width: width - 8.,
                pane: ui.w,
            };
            if !self.navigation.tile(page, anchor) {
                ui.text_mid(
                    tx,
                    cy,
                    name,
                    TOOL_TEXT_SIZE,
                    500,
                    fade(self.theme.foreground, state.appear),
                    anchor.width,
                );
            }
            self.mark_control(ui, rect, 9., state);
        }
        self.navigation.finish_menu(&v.tools);
        y + (v.tools.len().div_ceil(columns) as f32 * (HEIGHT + GAP) - GAP).max(0.)
    }

    fn preview(&mut self, ui: &mut Ui, v: &View, mut y: f32) -> f32 {
        let w = ui.w;
        let [r, g, b] = settings::tint(&v.options);
        let key = Key(Role::Preview, 0);
        let (r, g, b) = (
            self.motion.smooth(key, Prop::Value, r as f32).round() as u8,
            self.motion.smooth(key, Prop::On, g as f32).round() as u8,
            self.motion.smooth(key, Prop::Change, b as f32).round() as u8,
        );
        ui.fill(0., y, w, 66., 14., (22, 46, 76, 255));
        ui.fill(0., y, w, 32., 12., (52, 81, 119, 255));
        ui.text_mid(12., y + 16., "WinDock", 12., 600, (255, 255, 255, 255), 88.);
        ui.glyph(w - 26., y + 16., '\u{E701}', 15., (255, 255, 255, 255));
        let light = self.theme.light;
        let ink = if light {
            (20, 38, 63, 255)
        } else {
            (244, 246, 251, 255)
        };
        let fill = if light {
            (245, 249, 255, 255)
        } else {
            (8, 10, 14, 255)
        };
        let preview = match v.options["idle"].as_u64() {
            Some(1) => 86.,
            Some(2) => 0.,
            _ => 46.,
        };
        let h = self.motion.smooth(
            key,
            Prop::Height,
            if preview > 80. {
                24.
            } else if preview > 0. {
                4.
            } else {
                0.
            },
        );
        let preview = self.motion.smooth(key, Prop::Width, preview);
        if preview > 1. && h > 0.5 {
            let p = ((h - 4.) / 20.).clamp(0., 1.);
            ui.fill(
                (w - preview) * 0.5,
                y + 16. - h * 0.5,
                preview,
                h,
                h * 0.5,
                blend((221, 235, 255, 225), fill, p),
            );
            if h > 8. {
                center_text(ui, w * 0.5, y + 16., "•••", 13., 500, fade(ink, p), 40.);
            }
        }
        let sample = t("Now playing");
        let width = (ui.text_w(sample, 12., 500) + 52.).min(w - 20.);
        ui.fill((w - width) / 2., y + 37., width, 24., 12., fill);
        ui.circle((w - width) / 2. + 15., y + 49., 4., (r, g, b, 255));
        center_text(ui, w * 0.5 + 5., y + 49., sample, 12., 500, ink, width - 35.);
        y += 73.;
        y
    }

    fn track_card(&mut self, ui: &mut Ui, card: &TrackCard, y: f32) -> f32 {
        let theme = self.theme;
        let (w, h) = (ui.w, 130.);
        let (x, top, side) = (12., y + 12., TrackPlacement::SIDE);
        let left = TrackPlacement::LEFT;
        let text_width = w - left - 12.;
        let mask = self.player.mask(TrackPlacement {
            key: card.key,
            y,
            width: text_width,
        });
        let key = Key(Role::Track, card.key);
        let reveal = self.motion.value(key, Prop::Reveal, 1., 0.35, 155.);
        if ui.intersects_y(y, h) {
            ui.fill(0., y, w, h, 14., theme.shade(15));
            if !mask.cover {
                if let Some(image) = &card.art {
                    let scale = side / image.width().min(image.height()) as f32;
                    let (iw, ih) = (image.width() as f32 * scale, image.height() as f32 * scale);
                    ui.island_image_rounded(
                        image,
                        (x + (side - iw) * 0.5, top + (side - ih) * 0.5, iw, ih),
                        (x, top, side, side),
                        11.,
                        reveal,
                    );
                } else {
                    let tint = theme.icon(Page::Music);
                    ui.fill(x, top, side, side, 11., (tint.0, tint.1, tint.2, 28));
                    ui.glyph(x + side * 0.5, top + side * 0.5, Page::Music.glyph(), 35., tint);
                }
                ui.outline(x, top, side, side, 11., 0.8, theme.shade(34));
            }
            if !mask.title {
                ui.text_mid(
                    left,
                    y + 29.,
                    &limited(&card.title, 160),
                    17.,
                    650,
                    fade(theme.foreground, reveal),
                    text_width,
                );
            }
            ui.smooth_label_mid(
                left,
                y + 54.,
                &limited(&card.subtitle, 173),
                13.,
                fade(theme.secondary, reveal),
                Some(text_width),
            );
        }
        self.descriptions.push((
            y,
            68.,
            format!("{}  {}", limited(&card.title, 160), limited(&card.subtitle, 173)),
        ));
        let titles = [
            t("Previous"),
            t(if card.playing { "Pause" } else { "Play" }),
            t("Next"),
        ];
        let cy = y + 95.;
        for (i, action) in card.buttons.iter().enumerate() {
            let Some(action) = *action else { continue };
            let key = Key::new(Role::Track, (card.key, i, action));
            let id = self.bind(
                Target::Invoke(Action::Click(action)),
                key,
                token((card.key, i, action, i == 1 && card.playing)),
            );
            self.set_label(id, titles[i], None);
            let cx = left + 20. + i as f32 * 54.;
            let rect = (cx - 21., cy - 21., 42., 42.);
            let primary = i == 1;
            let state = self.control(ui, id, rect, primary && card.playing, 21.);
            if ui.intersects_y(cy - 22., 44.) {
                let bg = if primary {
                    blend(theme.accent, theme.highlight, state.hot * 0.16)
                } else {
                    theme.shade((20. + 28. * state.hot) as u8)
                };
                ui.circle(cx, cy, 19. + state.hot - 2. * state.down, bg);
                self.glow(ui, rect, 21., state);
                if primary {
                    if state.on < 1. {
                        ui.media_symbol(cx, cy, i, false, fade(theme.on_accent, 1. - state.on));
                    }
                    if state.on > 0. {
                        ui.media_symbol(cx, cy, i, true, fade(theme.on_accent, state.on));
                    }
                } else {
                    ui.media_symbol(cx, cy, i, card.playing, theme.foreground);
                }
                self.mark_control(ui, rect, 21., state);
            }
        }
        y + h + 9.
    }

    fn row(&mut self, ui: &mut Ui, row: &Row, mut y: f32, section: Page, identity: Identity) -> f32 {
        let w = ui.w;
        let theme = self.theme;
        match row {
            Row::NowPlaying(card) => return self.track_card(ui, card, y),
            Row::Weather(card) => return self.weather_card(ui, card, y, identity.key),
            Row::BatteryHistory(points) => return self.battery_history(ui, points, y),
            Row::Quotas(values) => {
                let columns = values.len().clamp(1, 4);
                let width = w / columns as f32;
                for (i, item) in values.iter().enumerate() {
                    let x = (i % columns) as f32 * width;
                    let top = y + (i / columns) as f32 * 101.;
                    let key = Key::new(Role::Quota, (item.id, &item.source, &item.period));
                    let id = self.bind(Target::Invoke(Action::Click(item.id)), key, key.1);
                    let amount = format!("{:.0}%", 100. * item.remaining);
                    self.set_label(
                        id,
                        &format!(
                            "{}  {}  {}",
                            item.source,
                            item.period,
                            crate::i18n::fill("{} left", &amount)
                        ),
                        None,
                    );
                    let rect = (x, top, width, 98.);
                    let state = self.control(ui, id, rect, false, 11.);
                    let value = self
                        .motion
                        .progress(key, item.remaining, 150. * ui.island_scale(), 180.);
                    ui.fill(
                        x + 2.,
                        top,
                        width - 4.,
                        98.,
                        12.,
                        theme.shade((18. * state.hot + 12. * state.down) as u8),
                    );
                    let cx = x + width / 2.;
                    if ui.intersects_y(top, 98.) {
                        quota_ring(ui, cx, top + 30., value, theme);
                        center_text(ui, cx, top + 30., &amount, 12., 650, theme.foreground, 46.);
                        center_text(
                            ui,
                            cx,
                            top + 69.,
                            &item.source,
                            12.6,
                            600,
                            theme.foreground,
                            width - 10.,
                        );
                        center_text(
                            ui,
                            cx,
                            top + 86.,
                            &item.period,
                            11.5,
                            400,
                            theme.secondary,
                            width - 10.,
                        );
                    }
                    self.mark_control(ui, rect, 11., state);
                }
                y += values.len().div_ceil(columns) as f32 * 101.;
            }
            Row::Heading(text) => {
                self.descriptions.push((y, 32., limited(text, 240)));
                if ui.intersects_y(y, 32.) {
                    ui.text_mid(
                        3.,
                        y + 16.,
                        &limited(text, 164),
                        13.,
                        600,
                        theme.foreground,
                        w - 6.,
                    );
                }
                y += 32.;
            }
            Row::Text(text) if text == t("Mon      Tue      Wed      Thu      Fri      Sat      Sun") => {
                let cell = (w - 30.) / 7.;
                for (column, day) in text.split_whitespace().take(7).enumerate() {
                    center_text(
                        ui,
                        (cell + 5.) * column as f32 + cell / 2.,
                        y + 12.,
                        day,
                        12.,
                        500,
                        theme.secondary,
                        cell,
                    );
                }
                self.descriptions.push((y, 26., text.clone()));
                y += 26.;
            }
            Row::Verbatim { caption, text } => {
                let layout = self.wrapping.layout(ui, text, w - 28., true);
                let height = 37. + layout.height;
                if ui.intersects_y(y, height) {
                    ui.fill(0., y, w, height, 11., theme.shade(19));
                    ui.smooth_label_mid(13., y + 15., caption, 11.8, theme.secondary, Some(w - 26.));
                    self.descriptions.push((y, 25., caption.clone()));
                    for (top, line) in layout.visible(ui, y + 27., text) {
                        ui.code_line(13., top, line, theme.foreground);
                        self.descriptions.push((top, 19., line.to_owned()));
                    }
                }
                y += height + 10.;
            }
            Row::Text(text) => {
                let layout = self.wrapping.layout(ui, text, w - 8., false);
                if ui.intersects_y(y, layout.height) {
                    for (top, line) in layout.visible(ui, y, text) {
                        if line.chars().any(char::is_control) {
                            ui.text(4., top, &limited(line, 8192), 12.7, 400, theme.secondary, 0.);
                        } else {
                            ui.text(4., top, line, 12.7, 400, theme.secondary, 0.);
                        }
                    }
                    self.descriptions.push((y, layout.height, limited(text, 512)));
                }
                y += layout.height;
            }
            Row::Item { id, title, detail } => {
                let spot = self.bind(Target::Invoke(Action::Click(*id)), identity.key, identity.proof);
                self.set_label(spot, &format!("{title}  {detail}"), None);
                let height = if detail.is_empty() { 37. } else { 52. };
                let rect = (0., y, w, height);
                let selected = matches!(
                    section,
                    Page::Clipboard | Page::Shelf | Page::Tasks | Page::Approvals
                ) && (title.starts_with("✓ ") || title.starts_with("●  "));
                let state = self.control(ui, spot, rect, selected, 10.);
                if ui.intersects_y(y, height) {
                    self.surface(ui, rect, 10., 13, state);
                    let left = 12. + state.down * 1.2;
                    ui.smooth_label_mid(
                        left,
                        y + if detail.is_empty() { height * 0.5 } else { 16. },
                        &limited(title, 160),
                        13.5,
                        fade(theme.foreground, state.appear),
                        Some(w - 43.),
                    );
                    if !detail.is_empty() {
                        ui.smooth_label_mid(
                            left,
                            y + 36.,
                            &limited(detail, 170),
                            12.,
                            fade(theme.secondary, state.appear),
                            Some(w - 43.),
                        );
                    }
                    ui.glyph(
                        w - 17. + 1.6 * state.hot,
                        y + height * 0.5,
                        '\u{E76C}',
                        11.,
                        fade(blend(theme.secondary, theme.foreground, state.hot), state.appear),
                    );
                    self.mark_control(ui, rect, 10., state);
                }
                y += height + 4.;
            }
            Row::Toggle { id, title, on } => {
                let spot = self.bind(Target::Invoke(Action::Click(*id)), identity.key, identity.proof);
                self.set_label(spot, title, Some(*on));
                let rect = (0., y, w, 38.);
                let state = self.control(ui, spot, rect, *on, 9.);
                if ui.intersects_y(y, 38.) {
                    self.surface(ui, rect, 9., 13, state);
                    ui.smooth_label_mid(
                        12.,
                        y + 19.,
                        &limited(title, 140),
                        13.3,
                        fade(theme.foreground, state.appear),
                        Some(w - 74.),
                    );
                    self.switch(ui, w - 49., y + 9., state);
                    self.mark_control(ui, rect, 9., state);
                }
                y += 41.;
            }
            Row::Buttons(items) => {
                let cols = if items.len() == 7 {
                    7
                } else {
                    items.len().clamp(1, 5)
                };
                let gap = 5.;
                let width = (w - gap * (cols - 1) as f32) / cols as f32;
                for (n, (id, text)) in items.iter().enumerate() {
                    if text.is_empty() {
                        continue;
                    }
                    let name = text.strip_prefix("✓ ").unwrap_or(text).trim_start_matches('•');
                    let key = Key::new(Role::Button, (identity.key, id, name));
                    let spot = self.bind(
                        Target::Invoke(Action::Click(*id)),
                        key,
                        token((identity.proof, id, text)),
                    );
                    self.set_label(spot, text, None);
                    let x = (width + gap) * (n % cols) as f32;
                    let top = y + (n / cols) as f32 * 39.;
                    let selected = text.strip_prefix("✓ ");
                    let primary = selected.is_some()
                        || (section == Page::Wizard && n + 1 == items.len() && *id >= 100 && *id <= 103)
                        || (section == Page::Approvals && text == t("Allow once"));
                    let rect = (x, top, width, 34.);
                    let state = self.control(ui, spot, rect, primary, 10.);
                    if ui.intersects_y(top, 34.) {
                        let fill = blend(
                            theme.shade((25. + 22. * state.hot + 12. * state.down) as u8),
                            theme.accent,
                            state.on,
                        );
                        let inset = state.down * 1.2;
                        ui.fill(
                            x + inset,
                            top + inset,
                            width - 2. * inset,
                            34. - 2. * inset,
                            10.,
                            fade(fill, state.appear),
                        );
                        self.glow(ui, rect, 10., state);
                        let label = if theme.contrast {
                            text
                        } else {
                            selected.unwrap_or(text)
                        };
                        let normal = if section == Page::Approvals && text == t("Deny") && !theme.contrast {
                            if theme.light {
                                (163, 32, 38, 255)
                            } else {
                                (255, 160, 160, 255)
                            }
                        } else {
                            theme.foreground
                        };
                        let ink = fade(blend(normal, theme.on_accent, state.on), state.appear);
                        center_text(
                            ui,
                            x + width / 2.,
                            top + 17. + state.down * 0.6,
                            label,
                            12.6,
                            500,
                            ink,
                            width - 8.,
                        );
                        self.mark_control(ui, rect, 10., state);
                    }
                }
                y += items.len().div_ceil(cols) as f32 * 39.;
            }
            Row::Progress { title, fraction } => {
                let actual = if fraction.is_finite() {
                    fraction.clamp(0., 1.)
                } else {
                    0.
                };
                let amount = self
                    .motion
                    .progress(identity.key, actual, (w - 8.) * ui.island_scale(), 180.);
                if !title.is_empty() {
                    if ui.intersects_y(y, 24.) {
                        ui.smooth_label_mid(4., y + 11., title, 12., theme.secondary, Some(w - 8.));
                    }
                    self.descriptions.push((y, 24., limited(title, 256)));
                    y += 24.;
                }
                let fw = w - 8.;
                ui.fill(4., y + 4., fw, 4., 2., theme.shade(37));
                ui.fill(4., y + 4., fw * amount, 4., 2., theme.icon(section));
                y += 18.;
            }
            Row::Timeline {
                track,
                position_ms,
                duration_ms,
                seek,
            } => {
                let fw = w - 16.;
                let duration = (*duration_ms).max(1);
                let marker = self.scrub.filter(|(key, _)| *key == *track);
                let fraction = marker
                    .map_or(*position_ms as f32 / duration as f32, |(_, v)| v)
                    .clamp(0., 1.);
                let amount = self.motion.progress(
                    identity.key,
                    fraction,
                    fw * ui.island_scale(),
                    if marker.is_some() { 0. } else { 155. },
                );
                let elapsed = crate::island::media::clock(marker.map_or(*position_ms, |_| {
                    (duration as f64 * fraction as f64).round() as u64
                }));
                let total = crate::island::media::clock(duration);
                let state = t(if *seek { "Seek" } else { "Read only" });
                let label = format!("{}   /   {}     ·     {}", elapsed, total, state);
                ui.smooth_label_mid(8., y + 10., &label, 12., theme.secondary, Some(fw));
                let mut hot = 0f32;
                if *seek {
                    let id = self.bind(
                        Target::Invoke(Action::Seek(*track, fraction)),
                        identity.key,
                        identity.proof,
                    );
                    self.set_label(id, &label, None);
                    let rect = (8., y + 19., fw, 22.);
                    let state = self.control(ui, id, rect, false, 8.);
                    hot = state.hot.max(state.down);
                    self.mark_control(ui, (1., y + 18., w - 2., 24.), 8., state);
                } else {
                    self.descriptions.push((y, 36., label));
                }
                let h = 4. + 2. * hot;
                let ink = theme.icon(Page::Music);
                ui.fill(8., y + 30. - h / 2., fw, h, h / 2., theme.shade(50));
                ui.fill(8., y + 30. - h / 2., fw * amount, h, h / 2., ink);
                if *seek {
                    ui.circle(8. + fw * amount, y + 30., 4. + hot * 2., ink);
                }
                y += 45.;
            }
            Row::Image { id, image, height } => {
                let scale = (height.clamp(20., 320.) / image.height() as f32).min(w / image.width() as f32);
                let (iw, ih) = (image.width() as f32 * scale, image.height() as f32 * scale);
                let x = (w - iw) / 2.;
                let rect = (x, y, iw, ih);
                let reveal = self.motion.value(identity.key, Prop::Reveal, 1., 0.48, 145.);
                ui.island_image_rounded(image, rect, rect, 10., reveal);
                if *id != 0 {
                    let spot = self.bind(Target::Invoke(Action::Click(*id)), identity.key, identity.proof);
                    self.set_label(spot, t("Preview"), None);
                    let state = self.control(ui, spot, rect, false, 10.);
                    ui.outline(x, y, iw, ih, 10., 1., fade(theme.highlight, state.hot * 0.8));
                    self.mark_control(ui, rect, 10., state);
                }
                y += ih + 8.;
            }
        }
        y
    }

    /// Keep the measured target height independent of the occupied height. A batch of new
    /// rows opens one continuous gap. Later controls can never run through a wrapped paragraph.
    fn slot_position(&mut self, key: Key, target: f32, occupied: f32, hold: bool) -> (f32, f32) {
        let p = self
            .motion
            .value(key, Prop::Space, 1., 0., crate::island::motion::LAYOUT_MS)
            .clamp(0., 1.);
        let top = self.motion.offset(key, 0., target, hold).1;
        (if p < 0.999 { occupied } else { top.max(occupied) }, p)
    }

    fn enter_slot(&mut self, ui: &mut Ui, p: f32, y: f32, h: f32, paint: impl FnOnce(&mut Self, &mut Ui)) {
        if p < 0.999 && ui.intersects_y(y, h) {
            // The incoming row can only occupy the gap already vacated by its neighbours.
            // Clip hits as well as pixels, including the zero-height first frame.
            let mut blank = std::mem::take(&mut self.row_buffer);
            ui.island_layer(
                &mut blank,
                ROW_BUFFER_LIMIT,
                (-2., y, ui.w + 4., h * p),
                1.,
                |ui| {
                    paint(self, ui);
                    None
                },
            );
            self.row_buffer = blank;
        } else {
            paint(self, ui);
        }
    }

    fn body(&mut self, ui: &mut Ui, view: &View, mut y: f32) -> (f32, f32) {
        self.inputs.dx = if self.navigation.active() {
            0.
        } else {
            self.motion.shift()
        };
        ui.flow_offset(self.inputs.dx);
        let (identities, signature) = identity::identities(view);
        self.presented = signature;
        let mut upper_end = self.navigation.clearance(y);
        if view.page == Page::Home {
            y = self.home(ui, view, y);
            // Returning to a scrolled/reordered grid updates its actual target in home().
            upper_end = self.navigation.clearance(0.);
        } else {
            if view.page == Page::Appearance || view.page == Page::Wizard && view.step == 0 {
                y = self.preview(ui, view, y);
            }
            let hold = self.pressed.is_some() || self.dragging;
            let mut occupied = y;
            let required = upper_end;
            for (row, identity) in view.rows.iter().zip(identities) {
                let start = occupied;
                let slot = match row {
                    Row::Item { detail, .. } => {
                        if detail.is_empty() {
                            37.
                        } else {
                            52.
                        }
                    }
                    Row::Toggle { .. } => 38.,
                    Row::Buttons(items) => {
                        if items.len() == 7 {
                            39.
                        } else {
                            items.len().div_ceil(5) as f32 * 39.
                        }
                    }
                    _ => 0.,
                };
                if slot > 0. && identity.movable {
                    let (top, amount) = self.slot_position(identity.key, y, occupied, hold);
                    let mut height = 0.;
                    self.enter_slot(ui, amount, top, slot, |this, ui| {
                        height = this.row(ui, row, top, view.page, identity) - top;
                    });
                    occupied = top + height * amount;
                    y += height;
                } else {
                    let end = self.row(ui, row, occupied, view.page, identity);
                    y += end - occupied;
                    occupied = end;
                }
                if start < required && occupied > required {
                    upper_end = occupied;
                }
            }
        }
        ui.flow_offset(-self.inputs.dx);
        self.inputs.dx = 0.;
        (y, upper_end)
    }

    /// 工具上下键沿同一列移动，末行缺格时停在原位。横向浏览和 Tab 仍沿原顺序循环。
    fn tool_arrow(&mut self, key: u32, shift: bool) -> bool {
        let Some(index) = self.focus.filter(|&i| i >= self.first_content) else {
            return false;
        };
        let Some(Target::Open(page)) = self.targets.get(index).cloned() else {
            return false;
        };
        if self.view.borrow().page != Page::Home {
            return false;
        }
        let next = match key {
            0x26 => index.checked_sub(self.tool_columns),
            0x28 => Some(index + self.tool_columns),
            0x25 if shift => index.checked_sub(1),
            0x27 if shift => Some(index + 1),
            _ => return false,
        };
        if let Some(to) = next.filter(|i| (self.first_content..self.targets.len()).contains(i)) {
            if shift {
                if !self.inputs.hidden_body {
                    self.reordering = true;
                    self.dispatch(Target::Reorder(page, to - self.first_content));
                }
            } else {
                self.focus = Some(to);
            }
        }
        true
    }

    fn dispatch(&mut self, item: Target) {
        let mut v = self.view.borrow_mut();
        let needs_object = matches!(
            item,
            Target::Invoke(Action::Click(_) | Action::Seek(..) | Action::Drag(_))
                | Target::Open(_)
                | Target::Reorder(..)
        );
        if v.revision == self.version
            && v.intent.is_none()
            && (!needs_object || self.presented == identity::current(&v))
        {
            // 菜单控件在页面往返后重新编号，按源页面恢复按钮或工具上的焦点。
            if v.page == Page::Home {
                self.navigation.pending = match &item {
                    Target::Open(page) => Some(*page),
                    _ => None,
                };
            }
            v.intent = Some(item);
        }
    }
}

fn limited(value: &str, n: usize) -> String {
    value
        .chars()
        .take(n)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn quota_ring(ui: &mut Ui, x: f32, y: f32, remaining: f32, theme: Palette) {
    for (value, ink) in [
        (1., theme.shade(41)),
        (
            remaining,
            theme.icon(if remaining <= 0.1 {
                Page::Music
            } else if remaining <= 0.25 {
                Page::Approvals
            } else {
                Page::Agents
            }),
        ),
    ] {
        if value <= 0. || !value.is_finite() {
            continue;
        }
        let mut arc = tiny_skia::PathBuilder::new();
        arc.move_to(x, y - 24.);
        let segments = (value * 64.).ceil() as u32;
        for n in 1..=segments {
            let angle = std::f32::consts::TAU * value * n as f32 / segments as f32;
            arc.line_to(x + angle.sin() * 24., y - angle.cos() * 24.);
        }
        ui.mark(arc, ink, 4.);
    }
}

fn center_text(ui: &mut Ui, cx: f32, cy: f32, label: &str, size: f32, weight: i32, color: Rgba, limit: f32) {
    let label = limited(label, 120);
    let width = ui.text_w(&label, size, weight).min(limit);
    ui.text_mid(cx - width / 2., cy, &label, size, weight, color, limit);
}

impl Content for IslandPanel {
    fn accessibility(&self, hwnd: HWND, spots: &[Spot], origin: (i32, i32), scale: f32, clip: RECT) {
        let view = self.view.borrow();
        let mut elements = Vec::with_capacity(self.targets.len() + self.descriptions.len());
        let protect = view.page == Page::Approvals;
        let bounds = |x: f32, y: f32, w: f32, h: f32| {
            let x0 = origin.0 + (x * scale).floor() as i32;
            let y0 = origin.1 + (y * scale).floor() as i32;
            let rect = RECT {
                left: x0.max(clip.left),
                top: y0.max(clip.top),
                right: (x0 + (w * scale).ceil() as i32).min(clip.right),
                bottom: (y0 + (h * scale).ceil() as i32).min(clip.bottom),
            };
            (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
        };
        let mut last = 0;
        for item in spots {
            if item.id == 0 || item.id == last {
                continue;
            }
            last = item.id;
            let n = item.id as usize - 1;
            let Some((name, checked)) = self.labels.get(n) else {
                continue;
            };
            let Some(rect) = bounds(item.x, item.y, item.w, item.h) else {
                continue;
            };
            let read_only = protect && matches!(self.targets[n], Target::Invoke(_))
                || matches!(self.targets[n], Target::Invoke(Action::Seek(..)));
            elements.push(Element {
                id: if read_only {
                    0
                } else {
                    self.inputs.bindings[n].access
                },
                name: name.clone(),
                bounds: rect,
                checked: *checked,
                focused: self.focus == Some(n),
            });
        }
        for (y, h, text) in self.descriptions.iter().filter(|_| !self.inputs.hidden_body) {
            if let Some(rect) = bounds(0., *y, self.width() - 2. * (MARGIN + INSET), *h) {
                elements.push(Element {
                    id: 0,
                    name: text.clone(),
                    bounds: rect,
                    checked: None,
                    focused: false,
                });
            }
        }
        elements.sort_by_key(|item| (item.bounds.top, item.bounds.left));
        let name = if view.page == Page::Home {
            t("All tools")
        } else {
            view.page.label()
        };
        accessibility::update(hwnd, name, elements);
    }
    fn accessible_action(&mut self, id: u32, focus: bool) {
        let Some(n) = self.inputs.bindings.iter().position(|item| item.access == id) else {
            return;
        };
        let Some(target) = self.targets.get(n).cloned() else {
            return;
        };
        if self.view.borrow().page == Page::Approvals && matches!(target, Target::Invoke(_)) {
            return;
        }
        if focus {
            self.focus = Some(n);
        } else if !matches!(target, Target::Invoke(Action::Seek(..))) {
            self.dispatch_at(n, target);
        }
    }
    fn no_activate(&self) -> bool {
        self.view.borrow().opening != Opening::Manual
    }
    fn island_style(&self) -> Option<crate::island::theme::PanelStyle> {
        let view = self.view.borrow();
        Some(PanelStyle::read(&view.options))
    }
    fn focus_spot(&self) -> Option<u32> {
        self.focus.map(|i| i as u32 + 1)
    }
    fn focus_span(&self) -> Option<(f32, f32)> {
        self.ranges.get(self.focus?).copied()
    }
    fn window_origin(&self) -> Option<(i32, i32)> {
        let v = self.view.borrow();
        if !v.detached {
            return None;
        }
        let point = &v.options["popout_position"];
        let x = i32::try_from(point[0].as_i64()?).ok()?;
        let y = i32::try_from(point[1].as_i64()?).ok()?;
        (x.unsigned_abs() <= 131072 && y.unsigned_abs() <= 131072).then_some((x, y))
    }
    fn width(&self) -> f32 {
        let view = self.view.borrow();
        let width = if view.detached {
            view.options["popout_width"]
                .as_u64()
                .unwrap_or(544)
                .clamp(420, 760) as f32
        } else if view.page == Page::Home {
            TOOL_PANEL_WIDTH
        } else {
            496.
        };
        width + MARGIN * 2.
    }
    fn padding(&self) -> (f32, f32) {
        (INSET, PAD_Y)
    }
    fn panel_fill(&self) -> Rgba {
        self.theme.background
    }
    fn redraw_on_move(&self) -> bool {
        false
    }
    fn motion(&self) -> bool {
        let view = self.view.borrow();
        animation::sense(&view, Palette::from_options(&view.options))
    }
    fn drag_area(&self, _: f32, y: f32) -> bool {
        self.view.borrow().detached && y < 34.
    }
    fn animating(&self) -> bool {
        self.motion.enabled && (self.motion.running || self.navigation.active())
    }

    fn animation_deadline(&self) -> Option<std::time::Instant> {
        if !self.motion.enabled {
            return None;
        }
        [self.motion.deadline, self.navigation.deadline()]
            .into_iter()
            .flatten()
            .filter(|&at| at > self.motion.at)
            .min()
    }

    fn island_version(&self) -> u64 {
        self.view.borrow().revision
    }

    fn island_reflow(&self) -> bool {
        self.motion.moving
    }

    fn island_body_opacity(&self) -> f32 {
        self.motion.opacity() * self.navigation.reveal(&self.motion)
    }

    fn island_anchor(&self, scroll: f32) -> Option<(u64, f32)> {
        if self.pressed.is_some()
            || self.dragging
            || self.reordering
            || self.version != self.view.borrow().revision
        {
            return None;
        }
        self.inputs.anchor(scroll)
    }

    fn island_y(&self, key: u64) -> Option<f32> {
        self.inputs
            .anchors
            .iter()
            .find(|item| item.0 == key)
            .map(|item| item.1)
    }

    fn island_cancel_input(&mut self) {
        self.reordering = false;
        self.cancel_gesture();
    }

    fn island_reorder_focus(&mut self) -> Option<(f32, f32)> {
        if !self.reordering || self.view.borrow().page != Page::Home {
            return None;
        }
        // 命令可能尚未被主循环取走，不能在旧布局的重绘阶段提前结束跟随。
        if !self.motion.moving && self.view.borrow().intent.is_none() {
            self.reordering = false;
        }
        self.focus_span()
    }

    fn island_hero(&self) -> Option<Hero> {
        let view = self.view.borrow();
        if view.page != Page::Music
            || self.version != view.revision
            || self.motion.transitioning()
            || self.navigation.active()
            || !self.motion()
        {
            return None;
        }
        let point = self.player.placement?;
        view.rows.iter().find_map(|row| match row {
            Row::NowPlaying(card) => point.endpoint(card, self.theme),
            _ => None,
        })
    }

    fn island_handoff(&mut self, mask: Mask) {
        // A host can arm the first flight before a layout pass. Bind its mask to the live
        // track rather than an old rectangle. Re-measurement must not unmask the same track.
        let v = self.view.borrow();
        let key = v.rows.iter().find_map(|row| match row {
            Row::NowPlaying(card) if v.page == Page::Music => Some(card.key),
            _ => None,
        });
        self.player.apply(key, mask);
    }

    #[cfg(test)]
    fn preview_island_tool(&mut self, page: Page, scroll: f32) -> bool {
        self.preview_open_tool(page, scroll)
    }

    fn draw(&mut self, ui: &mut Ui) -> f32 {
        let state = self.view.clone();
        let view = state.borrow();
        self.theme = self.motion.begin(&view, ui);
        self.liquid = PanelStyle::read(&view.options).material == Material::Liquid;
        self.navigation.begin(&self.motion, view.page, ui);
        let reset = self.version != view.revision || self.motion.fresh;
        if reset {
            self.version = view.revision;
            self.cancel_gesture();
            self.wrapping.clear();
        }
        if view.page != Page::Music || !self.motion.enabled {
            self.player.apply(None, Mask::default());
        }
        self.inputs
            .begin(self.focus, self.pressed.as_ref().map(|p| p.0), reset);
        self.focus = None;
        self.player.placement = None;
        self.targets.clear();
        self.ranges.clear();
        self.labels.clear();
        self.descriptions.clear();
        let y = self.header(ui, &view);
        self.first_content = self.targets.len();
        let mut height = y;
        let (min, max) = ui.island_viewport();
        let top = (y - 4.).max(min);
        let reveal = self.navigation.reveal(&self.motion);
        self.inputs.hidden_body = reveal < 0.4;
        let opacity = self.motion.opacity() * mix(0.66, 1., reveal);
        if opacity < 0.999 && max > top + 1. {
            // Only blank storage is reused. The body is cleared immediately after composition.
            let mut blank = std::mem::take(&mut self.page_buffer);
            ui.island_layer(
                &mut blank,
                PAGE_BUFFER_LIMIT,
                (-5., top, ui.w + 10., max - top),
                opacity,
                |ui| {
                    let (end, upper_end) = self.body(ui, &view, y);
                    height = end;
                    (reveal < 1.).then_some((upper_end, reveal))
                },
            );
            self.page_buffer = blank;
        } else {
            height = self.body(ui, &view, y).0;
        }
        self.motion.finish(ui, self.theme);
        self.wrapping.finish();
        self.navigation.paint(ui, &self.motion, self.theme);
        if !self.inputs.still_live() {
            self.cancel_gesture();
        }
        if self.player.placement.is_none() {
            self.player.apply(None, Mask::default());
        }
        height.max(52.)
    }

    fn click(&mut self, id: u32, fx: f32) -> Cmd {
        if self.dragging {
            self.dragging = false;
            return Cmd::None;
        }
        if let Some(mut target) = self.targets.get(id.saturating_sub(1) as usize).cloned() {
            // 胶囊内容可能在按下与松开之间更新，不能把按钮动作转给新的对象。
            let Some((down, _, held)) = self.pressed.take() else {
                return Cmd::None;
            };
            if down != id || !identity::compatible(&held, &target) {
                return Cmd::None;
            }
            if let Target::Invoke(Action::Seek(_, pos)) = &mut target {
                *pos = fx.clamp(0., 1.);
            }
            self.dispatch_at(id as usize - 1, target);
        }
        Cmd::None
    }
    fn press(&mut self, id: u32, fx: f32) {
        self.inputs.suppressed = None;
        self.focus = None;
        self.dragging = false;
        if let Some(target) = self.targets.get(id.saturating_sub(1) as usize) {
            if let Target::Invoke(Action::Seek(track, _)) = target {
                self.scrub = Some((*track, fx));
            }
            let mut pt = POINT::default();
            if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                self.pressed = Some((id, pt, target.clone()));
            }
        }
    }
    fn release(&mut self, id: u32, fx: f32) {
        let Some((track, _)) = self.scrub.take() else {
            return;
        };
        let held = self.pressed.take();
        // 进度条使用鼠标捕获。越过条的边缘松开依然提交到端点，但不能提交给中途换入的曲目。
        if matches!(held,Some((down,_,Target::Invoke(Action::Seek(token,_)))) if down==id && token==track)
            && matches!(self.targets.get(id.saturating_sub(1) as usize),Some(Target::Invoke(Action::Seek(token,_))) if *token==track)
        {
            self.dispatch(Target::Invoke(Action::Seek(track, fx.clamp(0., 1.))));
        }
    }
    fn drag(&mut self, _id: u32, fx: f32) {
        if let Some((_, pos)) = &mut self.scrub {
            *pos = fx.clamp(0., 1.);
            return;
        }
        if self.dragging
            || !matches!(
                self.view.borrow().page,
                Page::Shelf | Page::Clipboard | Page::Storage | Page::Capture
            )
        {
            return;
        }
        if let Some((_, old, Target::Invoke(Action::Click(action)))) = self.pressed.as_ref() {
            let mut pt = POINT::default();
            if unsafe { GetCursorPos(&mut pt) }.is_ok()
                && (pt.x.abs_diff(old.x) > 5 || pt.y.abs_diff(old.y) > 5)
            {
                self.dragging = true;
                self.dispatch(Target::Invoke(Action::Drag(*action)));
            }
        }
    }
    fn hover(&mut self, id: Option<u32>) {
        if self.view.borrow().page != Page::Clipboard || self.dragging {
            return;
        }
        let row = id
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| self.targets.get(n as usize));
        let action = match row {
            Some(Target::Invoke(Action::Click(value))) => Some(*value),
            _ => None,
        };
        self.dispatch(Target::Invoke(Action::Hover(action)));
    }
    fn drop_on(&mut self, from: u32, to: u32) {
        if self.view.borrow().page != Page::Home
            || from as usize <= self.first_content
            || to as usize <= self.first_content
        {
            return;
        }
        let Some(Target::Open(source)) = self.targets.get(from.saturating_sub(1) as usize) else {
            return;
        };
        let Some(Target::Open(dest)) = self.targets.get(to.saturating_sub(1) as usize) else {
            return;
        };
        if !matches!(self.pressed.take(),Some((id,_,Target::Open(held))) if id==from&&held==*source) {
            return;
        }
        let index = self.view.borrow().tools.iter().position(|p| p == dest);
        if let Some(index) = index {
            self.dispatch(Target::Reorder(*source, index));
        }
    }
    fn right_click(&mut self, id: u32) -> Cmd {
        if self.view.borrow().page == Page::Home && id as usize > self.first_content {
            if let Some(Target::Open(source)) = self.targets.get(id.saturating_sub(1) as usize) {
                self.dispatch(Target::Reorder(*source, 0));
            }
        }
        Cmd::None
    }
    fn key(&mut self, key: u32) -> Cmd {
        self.reordering = false;
        let len = self.targets.len();
        if len == 0 {
            return Cmd::None;
        }
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        if matches!(key, 0x25 | 0x27) {
            if let Some(Target::Invoke(Action::Seek(track, fraction))) =
                self.focus.and_then(|i| self.targets.get(i)).cloned()
            {
                let step = if key == 0x25 { -0.05 } else { 0.05 };
                self.dispatch(Target::Invoke(Action::Seek(
                    track,
                    (fraction + step).clamp(0., 1.),
                )));
                return Cmd::None;
            }
        }
        match key {
            0x46 if !self.view.borrow().detached
                && self.view.borrow().page != Page::Wizard
                && unsafe {
                    GetKeyState(windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL.0 as i32)
                } < 0 =>
            {
                self.dispatch(Target::Open(Page::Search));
            }
            0x09 | 0x25..=0x28 => {
                if self.tool_arrow(key, shift) {
                    return Cmd::None;
                }
                let previous = matches!(key, 0x25 | 0x26) || key == 0x09 && shift;
                self.focus = Some(match self.focus {
                    Some(i) if previous => (i + len - 1) % len,
                    Some(i) => (i + 1) % len,
                    None if previous => len - 1,
                    None => self.first_content.min(len - 1),
                });
            }
            0x0D | 0x20 => {
                if let Some(item) = self.focus.and_then(|i| self.targets.get(i)).cloned() {
                    if !matches!(item, Target::Invoke(Action::Seek(..))) {
                        self.dispatch_at(self.focus.unwrap(), item);
                    }
                }
            }
            _ => {}
        }
        Cmd::None
    }
    fn escape(&mut self) -> Cmd {
        self.dispatch(Target::Back);
        Cmd::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::state::tool_order;

    fn tools() -> IslandPanel {
        let mut v = View::new(Page::Home, Opening::Manual, false);
        v.tools = tool_order(&serde_json::json!({}));
        IslandPanel::new(Rc::new(RefCell::new(v)))
    }

    #[test]
    fn home_can_be_navigated_and_renders_at_mixed_scales() {
        let mut panel = tools();
        let order = panel.view.borrow().tools.clone();
        for scale in [0.8, 1., 1.25, 1.5, 2.] {
            let (image, spots) = crate::flyout::control_preview(&mut panel, scale);
            assert!(image.height() as f32 / scale < 500.);
            assert!(image.width() as f32 / scale < 400.);
            let first = panel.first_content;
            assert!(matches!(
                panel.targets[..first],
                [
                    Target::Open(Page::Search),
                    Target::Open(Page::Settings),
                    Target::Close
                ]
            ));
            assert_eq!(spots.len(), first + order.len());
            let w = panel.width() - 2. * (MARGIN + INSET);
            for (i, spot) in spots.iter().enumerate() {
                assert!(spot.x >= -0.1 && spot.x + spot.w <= w + 0.1);
                assert!(spot.y >= 0. && spot.y + spot.h <= image.height() as f32 / scale);
                assert!(spots[..i].iter().all(|p| {
                    p.x + p.w <= spot.x
                        || spot.x + spot.w <= p.x
                        || p.y + p.h <= spot.y
                        || spot.y + spot.h <= p.y
                }));
            }
            for (index, &page) in order.iter().enumerate() {
                assert!(matches!(panel.targets[first + index], Target::Open(p) if p == page));
                assert_eq!(panel.labels[first + index].0, page.label());
            }
        }
        // Tab 首次落在首项，末项同样无需二次展开即可打开。
        for (i, &page) in order.iter().enumerate() {
            panel.key(9);
            let index = panel.first_content + i;
            assert_eq!(panel.focus, Some(index));
            assert_eq!(panel.focus_span(), Some(panel.ranges[index]));
            panel.key(13);
            assert!(matches!(panel.view.borrow_mut().intent.take(), Some(Target::Open(p)) if p==page));
        }
    }

    #[test]
    fn menu_arrows_use_rendered_columns_and_stop_at_missing_neighbors() {
        let mut panel = tools();
        let (_, spots) = crate::flyout::control_preview(&mut panel, 1.);
        let first = panel.first_content;
        let columns = spots[first..]
            .iter()
            .take_while(|s| s.y == spots[first].y)
            .count();
        assert_eq!(panel.tool_columns, columns);
        panel.focus = Some(first);
        assert!(panel.tool_arrow(0x26, false));
        assert_eq!(panel.focus, Some(first));
        assert!(panel.tool_arrow(0x28, false));
        assert_eq!(panel.focus, Some(first + columns));
        assert!(panel.tool_arrow(0x26, false));
        assert_eq!(panel.focus, Some(first));
        assert!(panel.tool_arrow(0x27, true));
        assert!(matches!(
            panel.view.borrow_mut().intent.take(),
            Some(Target::Reorder(Page::Agents, 1))
        ));
        let last_column_without_next = panel.targets.len() - columns;
        panel.focus = Some(last_column_without_next);
        assert!(panel.tool_arrow(0x28, false));
        assert!(panel.tool_arrow(0x28, true));
        assert_eq!(panel.focus, Some(last_column_without_next));
        assert!(panel.view.borrow().intent.is_none());
    }

    #[test]
    fn moving_a_tool_keeps_keyboard_focus_and_never_reorders_the_toolbar() {
        let mut panel = tools();
        let _ = flyout_preview(&mut panel);
        let first = panel.first_content;
        panel.pressed = Some((1, POINT::default(), panel.targets[0].clone()));
        panel.drop_on(1, first as u32 + 1);
        panel.right_click(1);
        assert!(panel.view.borrow().intent.is_none());
        panel.pressed = Some((
            first as u32 + 2,
            POINT::default(),
            panel.targets[first + 1].clone(),
        ));
        panel.drop_on(first as u32 + 2, first as u32 + 1);
        assert!(matches!(
            panel.view.borrow_mut().intent.take(),
            Some(Target::Reorder(Page::Music, 0))
        ));
        panel.focus = Some(first + 1);
        panel.view.borrow_mut().tools.swap(0, 1);
        let _ = flyout_preview(&mut panel);
        assert_eq!(panel.focus, Some(first));
        panel.key(13);
        assert!(matches!(
            panel.view.borrow_mut().intent.take(),
            Some(Target::Open(Page::Music))
        ));
        panel.right_click(panel.targets.len() as u32);
        assert!(matches!(
            panel.view.borrow_mut().intent.take(),
            Some(Target::Reorder(Page::Storage, 0))
        ));
    }

    #[test]
    fn seek_submits_once_to_a_live_track_and_preserves_read_only_timelines() {
        let mut v = View::new(Page::Music, Opening::Manual, false);
        let timeline = |track, seek| Row::Timeline {
            track,
            position_ms: 1500,
            duration_ms: 3000,
            seek,
        };
        v.rows = vec![timeline(10, false)];
        let view = Rc::new(RefCell::new(v));
        let mut panel = IslandPanel::new(view.clone());
        let _ = flyout_preview(&mut panel);
        assert!(!panel
            .targets
            .iter()
            .any(|t| matches!(t, Target::Invoke(Action::Seek(..)))));
        view.borrow_mut().rows = vec![timeline(10, true)];
        let _ = flyout_preview(&mut panel);
        let i = panel
            .targets
            .iter()
            .position(|t| matches!(t, Target::Invoke(Action::Seek(..))))
            .unwrap();
        let id = i as u32 + 1;
        let arm = |p: &mut IslandPanel| {
            p.pressed = Some((id, POINT::default(), p.targets[i].clone()));
            p.scrub = Some((10, 0.5));
        };
        arm(&mut panel);
        panel.drag(id, 1.2);
        panel.release(id, 1.2);
        assert!(matches!(
            view.borrow_mut().intent.take(),
            Some(Target::Invoke(Action::Seek(10, 1.0)))
        ));
        panel.click(id, 1.);
        assert!(view.borrow().intent.is_none());
        arm(&mut panel);
        view.borrow_mut().rows = vec![timeline(11, true)];
        let _ = flyout_preview(&mut panel);
        panel.release(id, 0.2);
        panel.click(id, 0.2);
        assert!(view.borrow().intent.is_none());
    }

    #[test]
    fn replacing_a_request_cannot_transfer_an_armed_button_or_focus() {
        let mut v = View::new(Page::Approvals, Opening::Request, false);
        v.rows = vec![Row::buttons([(1001, "Allow once"), (1002, "Deny")])];
        let view = Rc::new(RefCell::new(v));
        let mut panel = IslandPanel::new(view.clone());
        let _ = flyout_preview(&mut panel);
        panel.key(9);
        let i = panel.focus.unwrap();
        panel.pressed = Some((i as u32 + 1, POINT::default(), panel.targets[i].clone()));
        view.borrow_mut().rows = vec![Row::buttons([(2001, "Allow once"), (2002, "Deny")])];
        let _ = flyout_preview(&mut panel);
        assert!(panel.focus.is_none());
        panel.click(i as u32 + 1, 0.5);
        panel.key(13);
        panel.accessible_action(i as u32 + 1, false);
        assert!(view.borrow().intent.is_none());
    }

    fn flyout_preview(panel: &mut IslandPanel) -> usize {
        crate::flyout::control_preview(panel, 1.).1.len()
    }
}
