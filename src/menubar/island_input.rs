//! 顶栏绘制、指针和 UI Automation 共享同一帧的控件区域，窗口过程只负责投递事件。
use super::MenuBar;
use crate::{
    i18n::t,
    island::{
        self, accessibility,
        banner::Hit,
        strip::{Part, Summary},
        Event,
    },
};
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::ClientToScreen,
    UI::{
        Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled, SetFocus},
        WindowsAndMessaging::{
            GetForegroundWindow, IsIconic, IsWindowVisible, KillTimer, SetForegroundWindow,
            SetTimer,
        },
    },
};

pub(super) const PREVIEW_TIMER: usize = 7;
const HOVER_DELAY: Duration = Duration::from_millis(150);

/// 只在鼠标确实停留后显示摘要，避免指针经过菜单栏时泄露消息内容。
#[derive(Clone, Copy)]
pub(super) struct PreviewHover {
    key: island::banner::Key,
    x: i32,
    due: Option<Instant>,
}

/// 只有用户主动聚焦顶栏后才跟踪返回窗口。窗口句柄复用时要核对进程身份。
#[derive(Default)]
pub(super) struct Keyboard {
    origin: Option<(HWND, u32)>,
    resume: Option<Part>,
}

fn element_id(part: Part) -> u32 {
    match part {
        Part::Body => 1,
        Part::Tools => 2,
        Part::Playback => 3,
        Part::Dismiss => 4,
    }
}

impl MenuBar {
    pub(crate) fn island_action(&self, part: Part) -> Option<Hit> {
        if self.hidden || !self.island.has_part(part) {
            return None;
        }
        if part == Part::Body && !self.island.source_visible() {
            return Some(Hit::Clock);
        }
        Hit::of(self.island.summary()?, part)
    }

    pub(super) fn island_hit(&self, x: i32) -> Option<Hit> {
        self.island_action(self.island.part(x)?)
    }

    /// 同一应用连续到达两条同名消息时，旧 UIA 节点也不能操作新消息。
    pub(super) fn invalidate_island_target(&mut self, next: Option<&Summary>) {
        let body = |data: &Summary| Hit::of(data, Part::Body);
        if self.island.summary().and_then(body) == next.and_then(body) {
            return;
        }
        self.cancel_preview_hover();
        self.island.focused = self.island.focused.and_then(|_| next.map(|_| Part::Body));
        self.island.pressed = false;
        accessibility::remove(self.hwnd);
    }

    pub(super) fn cancel_preview_hover(&mut self) {
        if self
            .preview_hover
            .take()
            .is_some_and(|hover| hover.due.is_some())
        {
            self.stop_preview_timer();
        }
    }

    fn stop_preview_timer(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(self.hwnd, PREVIEW_TIMER);
            }
        }
    }

    pub(super) fn update_preview_hover(&mut self, x: Option<i32>) {
        let current = self.preview_hover;
        let next = x.and_then(|x| {
            let Hit::Message(key, _) = self.island_hit(x)? else {
                return None;
            };
            // 经过关闭键不展开。已展开时在摘要与关闭键之间移动不会收起。
            let pinned = current.is_some_and(|old| old.key == key && old.due.is_none());
            (pinned || self.island.part(x) == Some(Part::Body)).then_some((key, x))
        });
        if let (Some(old), Some((key, x))) = (current, next) {
            if old.key == key {
                self.preview_hover = Some(PreviewHover { x, ..old });
                return;
            }
        }
        self.cancel_preview_hover();
        if let Some(old) = current.filter(|old| old.due.is_none()) {
            island::send(Event::StripHover(old.key, false));
        }
        let Some((key, x)) = next else { return };
        if !self.hwnd.is_invalid()
            && unsafe {
                SetTimer(
                    self.hwnd,
                    PREVIEW_TIMER,
                    HOVER_DELAY.as_millis() as u32,
                    None,
                )
            } == 0
        {
            return;
        }
        self.preview_hover = Some(PreviewHover {
            key,
            x,
            due: Some(Instant::now() + HOVER_DELAY),
        });
    }

    /// 旧 WM_TIMER 可能晚于下一次移入，须同时校验截止时间与当前可见控件。
    pub(super) fn reveal_hovered_preview(&mut self, now: Instant) {
        let Some(hover) = self
            .preview_hover
            .filter(|h| h.due.is_some_and(|due| now >= due))
        else {
            return;
        };
        self.stop_preview_timer();
        self.preview_hover = None;
        if self.island.hovered
            && self.island.part(hover.x) == Some(Part::Body)
            && matches!(self.island_hit(hover.x), Some(Hit::Message(key, _)) if key == hover.key)
        {
            self.preview_hover = Some(PreviewHover { due: None, ..hover });
            island::send(Event::StripHover(hover.key, true));
        }
    }

    pub(crate) fn accessible_island_action(&self, id: u32) -> Option<Hit> {
        let (part, _) = self
            .island
            .parts()
            .into_iter()
            .find(|(part, _)| element_id(*part) == id)?;
        self.island_action(part)
    }

    fn owns_keyboard(&self) -> bool {
        !self.hwnd.is_invalid()
            && unsafe { GetForegroundWindow() == self.hwnd && GetFocus() == self.hwnd }
    }

    /// 工具页将焦点还给顶栏时，恢复原按钮而不是重新打开工具页。
    pub(super) fn resume_island_focus(&mut self) {
        if self.owns_keyboard() && self.island.focused.is_none() {
            if let Some(part) = self.island_keyboard.resume.take() {
                let part = if self.island.has_part(part) {
                    part
                } else {
                    Part::Body
                };
                island::send(Event::StripFocus(Some(part)));
            }
        }
    }

    /// 仅在辅助技术明确请求焦点时激活顶栏，普通通知、鼠标悬停不打断用户输入。
    pub(crate) fn focus_island(&mut self, part: Option<Part>) -> Option<Part> {
        let mut part = part.filter(|&part| self.island_action(part).is_some());
        if part.is_some() && !self.owns_keyboard() && !self.hwnd.is_invalid() {
            let previous = unsafe { GetForegroundWindow() };
            unsafe {
                let _ = SetForegroundWindow(self.hwnd);
                if GetForegroundWindow() == self.hwnd {
                    let _ = SetFocus(self.hwnd);
                }
            }
            if self.owns_keyboard() && !previous.is_invalid() && previous != self.hwnd {
                self.island_keyboard.origin = Some((previous, crate::shell::window_pid(previous)));
            }
        }
        // Windows 可以拒绝前台激活。不能把失败的焦点请求当作查看正文的操作。
        if !self.owns_keyboard() {
            part = None;
        }
        if self.island.focused != part {
            self.island.focused = part;
            self.redraw();
        }
        part
    }

    pub(super) fn island_key(&mut self, key: u32, reverse: bool) {
        if !self.owns_keyboard() {
            return;
        }
        let Some(focused) = self.island.focused else {
            return;
        };
        match key {
            9 | 37 | 39 => {
                let parts = self.island.parts();
                let Some(i) = parts.iter().position(|(part, _)| *part == focused) else {
                    return;
                };
                let step = if key == 37 || key == 9 && reverse {
                    parts.len() - 1
                } else {
                    1
                };
                island::send(Event::StripFocus(Some(parts[(i + step) % parts.len()].0)));
            }
            13 | 32 => {
                if let Some(hit) = self.island_action(focused) {
                    if matches!(hit, Hit::Tools | Hit::Activity(_)) {
                        self.island_keyboard.resume = Some(focused);
                    }
                    island::send(Event::Activate(hit));
                }
            }
            27 => {
                if let Some(dismiss) = self.island_action(Part::Dismiss) {
                    island::send(Event::Activate(dismiss));
                }
                island::send(Event::StripFocus(None));
                self.island_keyboard.resume = None;
                if let Some((window, pid)) = self.island_keyboard.origin.take() {
                    unsafe {
                        if pid != 0
                            && crate::shell::window_pid(window) == pid
                            && IsWindowVisible(window).as_bool()
                            && IsWindowEnabled(window).as_bool()
                            && !IsIconic(window).as_bool()
                        {
                            let _ = SetForegroundWindow(window);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn publish_island_bounds(&mut self) {
        // 文字收短或左右菜单换位时，指针不动也可能已离开胶囊。
        if let Some(PreviewHover { x, .. }) = self.preview_hover {
            if !self.island.hit(x) || !self.island.source_visible() {
                self.island.hovered = false;
                self.update_preview_hover(None);
            }
        }
        if self.island.focused.is_some_and(|part| {
            !self.island.has_part(part)
                || self.island.summary().is_some_and(|model| {
                    model.compact.preview.is_some() && !self.island.source_visible()
                })
        }) {
            self.island.focused = None;
            island::send(Event::StripFocus(None));
        }
        let zone = self.island.zone();
        island::tools::drop_zone(self.hwnd, zone.filter(|_| self.island_drop));
        let Some(model) = self.island.summary().filter(|_| zone.is_some()) else {
            accessibility::remove(self.hwnd);
            return;
        };
        let mut origin = POINT::default();
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut origin);
        }
        let items = self
            .island
            .parts()
            .into_iter()
            .map(|(part, mut bounds)| {
                bounds.left += origin.x;
                bounds.right += origin.x;
                bounds.top += origin.y;
                bounds.bottom += origin.y;
                let name = match part {
                    Part::Tools => t("Open tools").into(),
                    Part::Dismiss => t("Dismiss notification").into(),
                    Part::Playback => t("Play or pause").into(),
                    Part::Body if model.primary.is_some() && !self.island.source_visible() => {
                        if model.compact.clock.is_empty() {
                            t("Show clock").into()
                        } else {
                            model.compact.clock.clone()
                        }
                    }
                    Part::Body => body_label(model, self.island.label()),
                };
                accessibility::Element {
                    id: element_id(part),
                    name,
                    bounds,
                    checked: None,
                    focused: self.island.focused == Some(part),
                }
            })
            .collect();
        accessibility::update(self.hwnd, t("Dynamic Island"), items);
    }
}

/// 读屏只使用已按预览权限过滤的快照，不从通知历史重新取值。
fn body_label(data: &Summary, visible_title: Option<&str>) -> String {
    let mut fields = Vec::new();
    if let Some(item) = &data.primary {
        fields.push(visible_title.unwrap_or(&item.title).to_owned());
    }
    if let Some(preview) = &data.compact.preview {
        if preview.count > 0 {
            fields.push(preview.count.to_string());
        }
    } else if data.unread > 0 || data.attention {
        fields.push(t("Unread messages").into());
    }
    if data.primary.is_none() {
        if data.compact.offline {
            fields.push(t("Network disconnected").into());
        }
        if data.compact.low_battery {
            fields.push(t("Low battery").into());
        }
    }
    if !data.compact.clock.is_empty() {
        fields.push(data.compact.clock.clone());
    }
    if fields.is_empty() {
        t("Show clock").into()
    } else {
        fields.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        island::{
            api::{Activity, BannerAction, Page},
            settings::Settings,
            state,
            strip::Preview,
        },
        menubar::{BarEv, Net},
        Ev, EVENTS,
    };

    // 不创建可见窗口，也不启动订阅。按真实布局位置投递按下、移动、抬起事件。
    fn bar() -> MenuBar {
        let mut bar = MenuBar::with_status(
            HWND::default(),
            false,
            false,
            false,
            (960., 640., 1.5),
            None,
            Net::Off,
        );
        bar.standalone = true;
        bar.reduce_motion = true;
        bar.layout();
        bar
    }

    fn idle() -> Summary {
        let mut model = state::summarize(&Settings::default(), &[], false);
        model.compact.clock = "23:40".into();
        model.compact.expanded = true;
        model
    }

    fn message(id: u64, title: &str) -> Summary {
        let mut model = idle();
        model.primary = Some(Activity::new(Page::Notifications, 60, title, 2));
        model.compact.preview = Some(Preview {
            id,
            count: 2,
            icon: None,
            icon_only: false,
        });
        model
    }

    fn show(bar: &mut MenuBar, model: Summary) {
        bar.invalidate_island_target(Some(&model));
        bar.island.update(Some(model));
        bar.render_pixels(bar.px(bar.screen_w) as u32, bar.px(30.) as u32);
    }

    fn center(bar: &MenuBar, part: Part) -> i32 {
        let (_, r) = bar
            .island
            .parts()
            .into_iter()
            .find(|(p, _)| *p == part)
            .unwrap();
        (r.left + r.right) / 2
    }

    fn pending() -> Vec<Ev> {
        EVENTS.with(|queue| std::mem::take(&mut *queue.borrow_mut()))
    }

    fn click(bar: &mut MenuBar, part: Part, expected: Hit) {
        let x = center(bar, part);
        assert_eq!(
            bar.accessible_island_action(element_id(part)),
            Some(expected)
        );
        bar.handle(BarEv::Down(x, 0));
        assert!(pending().is_empty());
        bar.handle(BarEv::Up(x, 0));
        assert!(
            matches!(pending().as_slice(), [Ev::Island(Event::Activate(hit))] if *hit == expected)
        );
    }

    #[test]
    fn clock_tools_playback_and_message_buttons_route_separately() {
        let mut bar = bar();
        show(&mut bar, idle());
        click(&mut bar, Part::Body, Hit::Clock);
        click(&mut bar, Part::Tools, Hit::Tools);
        let mut music = idle();
        music.primary = Some(Activity::new(Page::Music, 20, "Test song", 1));
        music.playing = true;
        music.track_key = 101;
        show(&mut bar, music);
        click(&mut bar, Part::Body, Hit::Activity(Page::Music));
        click(&mut bar, Part::Playback, Hit::Playback(101));
        click(&mut bar, Part::Tools, Hit::Tools);
        show(&mut bar, message(7, "App"));
        let key = (Page::Notifications, 7);
        click(&mut bar, Part::Body, Hit::Message(key, BannerAction::Open));
        click(
            &mut bar,
            Part::Dismiss,
            Hit::Message(key, BannerAction::Dismiss),
        );
        assert!(bar
            .accessible_island_action(element_id(Part::Tools))
            .is_none());
    }

    #[test]
    fn a_changed_target_or_release_over_a_neighbor_cancels_the_press() {
        let mut bar = bar();
        show(&mut bar, message(17, "Sample"));
        let body = center(&bar, Part::Body);
        let dismiss = center(&bar, Part::Dismiss);
        bar.handle(BarEv::Down(body, 0));
        bar.handle(BarEv::Up(dismiss, 0));
        assert!(pending().is_empty());
        bar.handle(BarEv::Down(dismiss, 0));
        show(&mut bar, message(18, "Sample"));
        bar.handle(BarEv::Up(dismiss, 0));
        assert!(pending().is_empty());
    }

    #[test]
    fn stationary_pointer_releases_an_expired_hit_region_without_revealing_the_next_preview() {
        let mut bar = bar();
        show(
            &mut bar,
            message(
                5,
                "An unusually long but entirely synthetic application name",
            ),
        );
        let x = bar.island.zone().unwrap().left + 10;
        let close = center(&bar, Part::Dismiss);
        bar.handle(BarEv::Move(close, 15));
        assert!(pending().is_empty());
        bar.handle(BarEv::Move(x, 15));
        assert!(pending().is_empty());
        bar.reveal_hovered_preview(Instant::now() + HOVER_DELAY);
        assert!(matches!(
            pending().as_slice(),
            [Ev::Island(Event::StripHover(
                (Page::Notifications, 5),
                true
            ))]
        ));
        bar.handle(BarEv::Move(x + 1, 15));
        assert!(pending().is_empty());
        show(&mut bar, message(5, "Short"));
        assert!(matches!(
            pending().as_slice(),
            [Ev::Island(Event::StripHover(
                (Page::Notifications, 5),
                false
            ))]
        ));
        show(&mut bar, message(6, "New"));
        assert!(pending().is_empty());
        assert_eq!(bar.focus_island(Some(Part::Body)), None);
    }

    #[test]
    fn crossing_the_capsule_cannot_reveal_text_or_forward_a_stale_timer() {
        let mut bar = bar();
        show(&mut bar, message(8, "First"));
        let x = center(&bar, Part::Body);
        let old = Instant::now();
        bar.handle(BarEv::Move(x, 15));
        bar.reveal_hovered_preview(old);
        bar.handle(BarEv::Leave);
        bar.reveal_hovered_preview(old + HOVER_DELAY + HOVER_DELAY);
        assert!(pending().is_empty());
        bar.handle(BarEv::Move(x, 15));
        show(&mut bar, message(9, "Second"));
        bar.reveal_hovered_preview(Instant::now() + HOVER_DELAY);
        assert!(pending().is_empty());
    }

    #[test]
    fn clock_only_fallback_cannot_open_an_invisible_message() {
        let mut bar = bar();
        bar.screen_w = 88.;
        show(&mut bar, message(5, "Private"));
        assert!(!bar.island.source_visible());
        assert!(!bar.island.has_part(Part::Dismiss));
        click(&mut bar, Part::Body, Hit::Clock);
    }
}
