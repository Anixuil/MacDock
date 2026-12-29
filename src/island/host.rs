//! 这里的方法只在 App 主循环内执行。窗口过程和工作线程都不能直接持有 App。
use super::{
    api::{Action, BannerAction, Effect, Page},
    banner::{Hit, Key},
    strip::Part,
    backup,
    editor::Editor,
    send,
    settings::{self, HOTKEYS},
    shortcuts,
    state::{Opening, Target, View},
    system, tools, Event,
};
use crate::{
    fly_island::IslandPanel,
    flyout::{Cmd, FlyEv, Flyout},
    i18n::t,
    menubar::Extra,
    shell, App,
};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::HWND,
        UI::{Input::KeyboardAndMouse::ReleaseCapture, WindowsAndMessaging::*},
    },
};

const SERVICE_TIMER: usize = 0x5541;
const DRAG_TIMER: usize = 0x5542;

unsafe extern "system" fn timer(hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    if id == DRAG_TIMER {
        let _ = KillTimer(hwnd, DRAG_TIMER);
    }
    send(if id == SERVICE_TIMER { Event::ServiceTick } else { Event::Wake });
}

fn confirm(parent: isize, text: &str) -> bool {
    let title = shell::wide(Page::Home.label());
    let label = shell::wide(text);
    unsafe {
        MessageBoxW(
            HWND(parent as _),
            PCWSTR(label.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION | MB_TOPMOST,
        ) == IDYES
    }
}

fn caption(hwnd: HWND, page: Page) {
    let text = shell::wide(&format!("{} · WinDock", page.label()));
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(text.as_ptr()));
    }
}

impl App {
    pub(crate) fn start_island(&mut self) {
        super::theme::refresh();
        let host = self.bar.as_ref().map_or(self.dock.hwnd, |b| b.hwnd);
        self.island.hwnd = host.0 as isize;
        self.island.live = self.bar.is_some();
        self.island.settings = settings::Settings::load();
        self.update_fullscreen();
        self.island.settings.values["ai_usage"] = (!self.island_only() && self.dock.cfg.ai_usage).into();
        self.island.presentation.sources_revoked(&self.island.settings.values);
        self.island.guide_pending = self.island.live
            && (self.island.settings.first_run() || (self.island_only() && !self.island.settings.enabled()))
            && !std::env::args_os().any(|v| v == "--quick-editor" || v == "--settings" || v == "--restore");
        self.schedule_island_work();
        let enabled = self.island.enabled();
        if !self.island.shortcuts.apply(&self.island.settings.values, enabled) {
            self.island.report(t("Shortcut already in use").into());
        }
        if enabled {
            send(Event::Wake);
        }
    }

    fn schedule_island_work(&mut self) {
        let hwnd = HWND(self.island.hwnd as _);
        if hwnd.is_invalid() {
            return;
        }
        let needed = self.island.enabled()
            || self.island.guide_pending
            || self.island.view.is_some()
            || self.island.extra.is_some();
        if needed && self.island.timer == 0 {
            self.island.timer = unsafe { SetTimer(hwnd, SERVICE_TIMER, 1000, Some(timer)) };
        } else if !needed && self.island.timer != 0 {
            unsafe {
                let _ = KillTimer(hwnd, SERVICE_TIMER);
            }
            self.island.timer = 0;
        }
    }

    pub(crate) fn stop_island(&mut self) {
        self.release_message();
        self.cancel_island_transitions();
        self.island.discard_guide();
        let hwnd = HWND(self.island.hwnd as _);
        if !hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(hwnd, SERVICE_TIMER);
                let _ = KillTimer(hwnd, DRAG_TIMER);
            }
            tools::drop_zone(hwnd, None);
        }
        if self.island.view.is_some() {
            self.close_flyout();
        }
        self.island.shutdown();
    }

    /// 退出菜单栏面板时还原热键、拖放与对应模块的请求代次。独立窗口保留自己的状态。
    pub(crate) fn island_closed(&mut self) {
        if self.island.main_window == 0 {
            return;
        }
        tools::drop_zone(HWND(self.island.main_window as _), None);
        if let Some(page) = self.island.page(false) {
            if page == Page::Wizard && self.island.settings.guide_active() {
                let scroll = self.fly.as_ref().map_or(0., Flyout::island_scroll);
                if !self.island.suspend_guide(self.bar_away, scroll) {
                    if self.island.settings.first_run() {
                        self.island.settings.finish(false);
                    } else {
                        self.island.discard_guide();
                    }
                }
            }
            self.island.leaving(page);
        }
        if self
            .island
            .editing
            .as_ref()
            .is_some_and(|e| e.owner == self.island.main_window)
        {
            self.island.editing = None;
        }
        self.island.main_window = 0;
        self.island.view = None;
        if let Some((old, _)) = self.island.before_drag.take() {
            self.island.leaving(old.page);
        }
        self.island.drag_deadline = None;
        send(Event::Wake);
    }

    fn close_island_window(&mut self, extra: bool, restore: bool) {
        if extra {
            if self
                .island
                .editing
                .as_ref()
                .is_some_and(|e| e.owner == self.island.window(true))
            {
                self.island.editing = None;
            }
            if let Some(page) = self.island.page(true) {
                self.island.leaving(page);
            }
            if let Some(w) = self.island.extra.take() {
                if restore {
                    w.restore_focus();
                }
                tools::drop_zone(w.hwnd, None);
                self.retire_panel(w,true);
            }
            self.island.extra_view = None;
        } else if self.island.view.is_some() {
            if restore {
                if let Some(w) = &self.fly {
                    w.restore_focus();
                }
            }
            if let Some(window)=self.fly.take(){
                self.retire_panel(window,false);
            }
            self.island_closed();
            if let Some(bar)=self.bar.as_mut(){bar.set_open_extra(None);}
        }
    }

    /// 菜单栏空白处和程序坞不会激活窗口，点击它们时没有 WM_ACTIVATE 失焦通知。
    /// 在主循环补上手动面板的收起，原点击仍交给对应控件处理。
    pub(crate) fn collapse_island_on_outside_press(&mut self) {
        if self.island.busy || self.island.editing.is_some()
            || !self.island.view.as_ref().is_some_and(|view| {
                let view = view.borrow();
                view.opening == Opening::Manual && view.page != Page::Wizard
            })
        {
            return;
        }
        if let Some(bar) = self.bar.as_mut() {
            bar.island.reset_pointer();
        }
        self.close_island_window(false, false);
        self.sync_island();
    }

    fn island_anchor(&self) -> (i32, i32, f64) {
        self.bar.as_ref().map_or_else(
            || (unsafe { GetSystemMetrics(SM_CXSCREEN) } / 2, 12, self.dock.dpi),
            |bar| (bar.island_center(), bar.bottom_px(), bar.dpi()),
        )
    }

    fn island_window_mut(&mut self, extra: bool) -> Option<&mut Flyout> {
        if extra {
            self.island.extra.as_mut()
        } else {
            self.fly.as_mut().filter(|f| f.kind == Extra::Island)
        }
    }

    fn update_island_panel(&mut self, extra: bool, scroll: Option<f32>) {
        let Some(view) = self.island.view_for(extra) else {
            return;
        };
        let revision = view.borrow().revision;
        let redraw = self.island.fill(&view, extra, scroll.is_some());
        let scroll = if view.borrow().revision != revision {
            Some(0.)
        } else {
            scroll
        };
        let (center, top, dpi) = self.island_anchor();
        let page = view.borrow().page;
        let shelf = self.island.enabled()
            && page == Page::Shelf
            && !settings::flag(&self.island.settings.values, "tools_shelf_off");
        if let Some(window) = self.island_window_mut(extra) {
            if redraw {
                caption(window.hwnd, page);
            }
            window.refresh_island(center, top, dpi, scroll, redraw);
            tools::drop_zone(window.hwnd, window.island_zone().filter(|_| shelf));
        }
    }

    fn sync_island(&mut self) {
        let mut summary = self.island.summary();
        let blocked = self.bar_away || self.fly.is_some() || self.island.quiet()
            || self.island.editing.is_some() || !self.island.enabled() || self.island.extra.is_some();
        // 面板打开、正文到期或正在输入时仍保留未读标识，敏感内容只取本帧获准的短时预览。
        let unread = if summary.is_some() && !self.island.quiet() {
            self.island.unread_summary()
        } else {
            None
        };
        let preview = if blocked { None } else { self.island.message_preview() };
        let mode = settings::preview_mode(&self.island.settings.values);
        if let (Some(model), Some(notice)) = (&mut summary, unread.as_ref()) {
            let transient = preview.as_ref()
                .filter(|b| b.page == Page::Notifications && b.id == notice.id);
            if self.island.preview.pinned().is_some_and(|key| Some(key) != transient.map(|b| (b.page, b.id))) {
                self.release_message();
            }
            self.island.preview.present_unread(model, notice, transient, mode, || {
                self.dock.notice_icon(notice.window, &notice.app_id)
            });
        } else if let (Some(model), Some(notice)) = (&mut summary, preview.as_ref().filter(|b| b.page == Page::Mail)) {
            if self.island.preview.pinned().is_some_and(|key| key != (notice.page, notice.id)) {
                self.release_message();
            }
            self.island.preview.present(model, notice, mode, || {
                self.dock.notice_icon(notice.window, &notice.app_id)
            });
        } else {
            self.release_message();
        }
        if let Some(model) = &mut summary {
            model.compact.offline = crate::menubar::island_offline(self.island_only());
        }

        self.check_island_transition(summary.as_ref());
        let drop_allowed =
            self.island.enabled() && !settings::flag(&self.island.settings.values, "tools_shelf_off");
        if let Some(bar) = self.bar.as_mut() {
            bar.set_island(summary, drop_allowed);
        }
        self.update_island_panel(false, None);
        self.update_island_panel(true, None);
        self.sync_approval_visibility();
        self.schedule_island_work();
    }

    /// 解除对当前消息的暂停，不能让已经关闭的预览阻塞后续消息。
    fn release_message(&mut self) {
        if let Some((page, id)) = self.island.preview.clear() {
            self.island.message_action(page, id, BannerAction::Hover(false));
        }
    }

    fn message_input(&mut self, (page, id): Key, action: BannerAction) {
        if action != BannerAction::Hover(false)
            && (self.fly.is_some() || self.bar_away
                || self.island.message_preview().is_none_or(|b| (b.page, b.id) != (page, id)))
        {
            return;
        }
        let effects = self.island.message_action(page, id, action);
        if matches!(action, BannerAction::Dismiss | BannerAction::Open) {
            self.release_message();
        }
        self.apply_island_effects(page, false, effects);
    }

    fn hold_message(&mut self, key: Key, focus: bool, active: bool) {
        if let Some(action) = self.island.preview.hold(key, focus, active) {
            self.message_input(key, action);
        }
    }

    /// 主体单击进入未读列表或当前天气，不触发某条通知的“打开应用”操作。
    /// 工具、播放和邮件控件仍按各自的按下目标处理。
    fn activate_strip(&mut self, hit: Hit) {
        if !self.island.enabled() || self.bar_away
            || self.bar.as_ref().and_then(|bar| bar.island_action(hit.part())) != Some(hit)
        {
            return;
        }
        match hit {
            Hit::Message(key, action) => self.message_input(key, action),
            Hit::Playback(_) => {
                if let Some(action) = self.island.playback_shortcut("key_play") {
                    self.dispatch_island_action(Page::Music, action, false);
                }
            }
            Hit::Tools => self.toggle_island_page(Page::Home),
            Hit::Status(page) => self.toggle_island_page(page),
            Hit::Overview | Hit::Unread(_) => {
                if let Some(target) = self.island.overview_target() {
                    self.open_island(target, Opening::Manual, false);
                } else {
                    self.close_island_window(false, true);
                }
            }
            _ if self.island.view.is_some() => self.close_island_window(false, true),
            Hit::Activity(page) => {
                let target = if page == Page::Home { Page::Home } else { self.reopen_target() };
                self.open_island(target, Opening::Manual, false);
            }
        }
    }

    fn toggle_island_page(&mut self, page: Page) {
        if self.island.page(false) == Some(page) {
            self.close_island_window(false, true);
        } else {
            self.open_island(page, Opening::Manual, false);
        }
    }

    fn focus_strip(&mut self, part: Option<Part>) {
        let Some(bar) = self.bar.as_mut() else { return };
        let focus = bar.focus_island(part);
        match bar.island_action(Part::Body).and_then(Hit::preview_key) {
            Some(key) if focus.is_some() => self.hold_message(key, true, true),
            _ => {
                // 胶囊收窄或焦点离开后，仍须按原身份恢复预览倒计时。
                if let Some(key) = self.island.preview.pinned() {
                    self.hold_message(key, true, false);
                }
            }
        }
    }

    pub(crate) fn sync_approval_visibility(&mut self){
        if self.island.page(false)==Some(Page::Approvals){
            let visible=!self.bar_away&&self.fly.as_ref().is_some_and(Flyout::island_interactive);
            self.island.agents.approval_frame(visible);
        }
    }

    fn open_island(&mut self, page: Page, opening: Opening, extra: bool) {
        if self.island.editing.as_ref().is_some_and(|e| !e.alive()) {
            self.island.editing = None;
        }
        if let Some(edit) = &self.island.editing {
            if opening == Opening::Manual {
                unsafe {
                    let _ = SetForegroundWindow(edit.hwnd);
                }
            }
            return;
        }
        if !page.is_setting() && !self.island.enabled() {
            return;
        }
        if !extra && opening != Opening::Drag {
            self.island.end_shelf_preview(false);
        }
        if !extra && opening == Opening::Manual && page.is_detachable() {
            let key = if page == Page::Translate {
                "translate_detached"
            } else {
                "tools_clip_detached"
            };
            if self.island.page(true) == Some(page) || settings::flag(&self.island.settings.values, key) {
                self.close_island_window(false, false);
                self.open_island(page, opening, true);
                return;
            }
        }
        if page == Page::Wizard {
            self.island.begin_guide();
        }
        if let Some(view) = self.island.view_for(extra) {
            let old = view.borrow().page;
            let scroll = self.island_window_mut(extra).map_or(0., |f| f.island_scroll());
            if old != page {
                self.island.leaving(old);
                view.borrow_mut().navigate(page, scroll);
            }
            view.borrow_mut().opening = opening;
            if opening == Opening::Manual {
                view.borrow_mut().manual();
            }
            self.update_island_panel(extra, Some(0.));
            if page == Page::Wizard {
                let _ = self.island.guide_shown(false);
            }
            self.sync_approval_visibility();
            if opening == Opening::Manual {
                if let Some(f) = self.island_window_mut(extra) {
                    f.raise();
                }
                if page == Page::Search {
                    self.dispatch_island_action(page, Action::Click(settings::SEARCH), extra);
                }
            }
            return;
        }
        if !extra {
            if self.fly.is_some() && opening != Opening::Manual && opening != Opening::Request {
                return;
            }
            if self.fly.is_some(){self.close_flyout();}
        }
        let content = Rc::new(RefCell::new(View::new(page, opening, extra)));
        self.island.fill(&content, extra, true);
        let (center, top, dpi) = self.island_anchor();
        let kind = if extra { Extra::IslandWindow } else { Extra::Island };
        let panel = Box::new(IslandPanel::new(content.clone()));
        let Some(window)=self.present_island(kind,panel,page,center,top,dpi)else{
            self.island.report(t("Could not open the island panel.").into());
            return
        };
        caption(window.hwnd, page);
        if extra {
            self.island.extra_view = Some(content);
            self.island.extra = Some(window);
            self.update_detached_position();
        } else {
            self.island.main_window = window.hwnd.0 as isize;
            self.fly = Some(window);
            self.island.view = Some(content);
            if page == Page::Wizard {
                if let Some(scroll) = self.island.guide_shown(true) {
                    self.update_island_panel(false, Some(scroll));
                }
            }
        }
        self.schedule_island_work();
        if page == Page::Search && opening == Opening::Manual {
            self.dispatch_island_action(page, Action::Click(settings::SEARCH), extra);
        }
    }

    fn island_back(&mut self, extra: bool) {
        let Some(view) = self.island.view_for(extra) else {
            return;
        };
        let page = view.borrow().page;
        if let Some(effects) = self.island.back(page, extra) {
            self.apply_island_effects(page, extra, effects);
            return;
        }
        if page == Page::Wizard {
            if self.island.settings.step > 0 {
                self.island.settings.step -= 1;
                self.update_island_panel(extra, Some(0.));
                return;
            }
            if !self.island.settings.finish(false) {
                self.update_island_panel(extra, Some(0.));
                return;
            }
        }
        let prior = view.borrow_mut().back();
        if let Some(scroll) = prior {
            self.island.leaving(page);
            self.update_island_panel(extra, Some(scroll));
        } else {
            self.close_island_window(extra, true)
        }
    }

    fn update_detached_position(&self) {
        if let Some(w) = &self.island.extra {
            let pin = settings::flag(&self.island.settings.values, "popout_top");
            let order = if pin { HWND_TOPMOST } else { HWND_NOTOPMOST };
            unsafe {
                let _ = SetWindowPos(
                    w.hwnd,
                    order,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }

    fn island_scope(&mut self) {
        let front = unsafe { GetForegroundWindow() };
        if !front.is_invalid() && shell::window_pid(front) != std::process::id() {
            self.island.last_app = front.0 as isize;
        }
        self.island.visible = self.bar.is_some() && !self.bar_away;
        self.island.can_reopen = self.bar.as_ref().is_some_and(|b| b.island.target().is_some());
        self.island.can_show_notice = self.bar.as_ref().is_some_and(|b| b.island.can_show_notice());
        if self.island.editing.as_ref().is_some_and(|e| !e.alive()) {
            self.island.editing = None;
        }
        self.island.settings.values["ai_usage"] = (!self.island_only() && self.dock.cfg.ai_usage).into();
    }

    fn dispatch_island_action(&mut self, page: Page, action: Action, extra: bool) {
        if let Action::Drag(_) = action {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        let old_step = self.island.settings.step;
        let effects = self.island.act(page, action, extra);
        self.apply_island_effects(page, extra, effects);
        if old_step != self.island.settings.step {
            self.update_island_panel(extra, Some(0.));
        }
    }

    fn setup_island_complete(&mut self, accepted: bool, extra: bool) {
        if !self.island.settings.finish(accepted) {
            self.update_island_panel(extra, Some(0.));
            return;
        }
        self.island.guide_pending = false;
        self.close_island_window(extra, true);
        self.island_preferences_changed();
        if accepted {
            if self.island.live {
                self.island.report(t("Dynamic Island is ready").into());
            } else {
                self.island
                    .report(t("Turn on Dynamic Island only or the menu bar, then restart WinDock.").into());
            }
        }
    }

    fn island_preferences_changed(&mut self) {
        let enabled = self.island.enabled();
        let revoked = self.island.presentation.sources_revoked(&self.island.settings.values);
        if revoked {
            self.release_message();
            if let Some(bar) = self.bar.as_mut() {
                bar.island.clear_history();
            }
        }
        if revoked || !enabled || settings::flag(&self.island.settings.values,"motion_off"){
            self.cancel_island_transitions();
        }
        if !self.island.shortcuts.apply(&self.island.settings.values, enabled) {
            self.island.report(t("Shortcut already in use").into());
        }
        if !enabled {
            self.close_island_window(true, false);
            if self.island.page(false).is_some_and(|page| !page.is_setting()) {
                self.close_island_window(false, false);
            }
        }
        self.schedule_island_work();
        send(Event::Wake);
    }

    /// 试注册成功后才写入配置。如保存失败，应恢复仍有效的旧快捷键。
    fn island_setting(&mut self, page: Page, key: &str, value: serde_json::Value) {
        if HOTKEYS.iter().any(|&(k, _)| key == k) {
            let enabled = self.island.enabled();
            let mut candidate = self.island.settings.values.clone();
            candidate[key] = value.clone();
            if !value.as_str().is_some_and(shortcuts::valid)
                || !self.island.shortcuts.apply(&candidate, enabled)
            {
                self.island
                    .report(t("Shortcut unavailable. Choose another combination.").into());
                return;
            }
        }
        if !self.island.settings.change(page, key, value) {
            self.island
                .report(t("Could not save settings. Check write access and try again.").into());
        }
        if page != Page::Wizard {
            self.island_preferences_changed();
        }
    }

    fn apply_island_effects(&mut self, page: Page, extra: bool, effects: Vec<Effect>) {
        for effect in effects {
            let owner = self.island.window(extra);
            match effect {
                Effect::RecallWeChat(session) => {
                    self.act(crate::dock::Act::RecallWeChat(session), self.dock.hwnd);
                }
                Effect::Refresh => {}
                Effect::Open(next) => self.open_island(next, Opening::Manual, extra),
                Effect::OpenTasksOn(day) => {
                    self.dispatch_island_action(Page::Tasks, Action::SelectDay(day), extra);
                    self.open_island(Page::Tasks, Opening::Manual, extra);
                }
                Effect::Close => self.close_island_window(extra, true),
                Effect::PushScroll | Effect::PopScroll => {
                    if let Some(view) = self.island.view_for(extra) {
                        let value = if matches!(effect, Effect::PushScroll) {
                            let scroll = self.island_window_mut(extra).map_or(0., |f| f.island_scroll());
                            let mut v = view.borrow_mut();
                            if v.page_scroll.len() > 32 {
                                v.page_scroll.remove(0);
                            }
                            v.page_scroll.push((page, scroll));
                            0.
                        } else {
                            let mut v = view.borrow_mut();
                            v.page_scroll
                                .iter()
                                .rposition(|(p, _)| *p == page)
                                .map(|i| v.page_scroll.remove(i).1)
                                .unwrap_or(0.)
                        };
                        self.update_island_panel(extra, Some(value));
                    }
                }
                Effect::Toast(text) => self.island.report(text),
                Effect::Set(key, value) => self.island_setting(page, &key, value),
                Effect::Edit(id, title, initial, kind) => {
                    if self.island.editing.is_none() && owner != 0 {
                        self.island.editing = Editor::open(owner, page, id, &title, &initial, kind);
                        if self.island.editing.is_none() {
                            self.island.report(t("Could not open the editor.").into());
                        }
                    }
                }
                Effect::Confirm(id, text) => {
                    self.island.busy = true;
                    let yes = confirm(owner, &text);
                    self.island.busy = false;
                    if yes {
                        self.dispatch_island_action(page, Action::Confirmed(id), extra);
                    }
                }
                Effect::Alert(target, seconds) => {
                    if self.island.can_interrupt(seconds) {
                        let manual = self.island.page(false).is_some_and(|old| old == target)
                            && self
                                .island
                                .view
                                .as_ref()
                                .is_some_and(|v| v.borrow().opening == Opening::Manual);
                        if !manual {
                            let reason = if seconds.is_some() {
                                Opening::Alert
                            } else {
                                Opening::Request
                            };
                            self.open_island(target, reason, false);
                            if let Some(view) = &self.island.view {
                                if view.borrow().page == target {
                                    view.borrow_mut().show_alert(target, seconds, Instant::now());
                                }
                            }
                        }
                    }
                }
                Effect::Dismiss(target) => {
                    let owns = self.island.view.as_ref().is_some_and(|view| {
                        let view = view.borrow();
                        view.page == target && matches!(view.opening, Opening::Request | Opening::Alert)
                    });
                    if owns {
                        self.island_back(false);
                    }
                }
                Effect::Shelf(paths) => {
                    if settings::flag(&self.island.settings.values, "tools_shelf_off") {
                        self.island.report(t("The file shelf is off.").into());
                    } else {
                        self.dispatch_island_action(Page::Shelf, Action::Drop(paths), false);
                    }
                }
                Effect::Translate(text) => {
                    self.open_island(Page::Translate, Opening::Manual, false);
                    if !settings::flag(&self.island.settings.values, "translate") {
                        self.island
                            .report(t("Enable translation, then select the text again.").into());
                        continue;
                    }
                    let request = if page == Page::Capture {
                        Action::ImportCapture(text)
                    } else {
                        Action::ImportText(text)
                    };
                    self.dispatch_island_action(
                        Page::Translate,
                        request,
                        self.island.page(true) == Some(Page::Translate),
                    );
                }
                Effect::AnnotateTranslation { source, text } => {
                    if self.island.enabled()
                        && settings::flag(&self.island.settings.values, "translate")
                        && self.island.system.annotate_translation(&source, text)
                    {
                        self.close_island_window(extra, false);
                    } else {
                        self.island
                            .report(t("The screenshot or its source text has changed.").into());
                    }
                }
                Effect::Detach(target) => {
                    if target.is_detachable() {
                        if !extra {
                            self.island.detaching = true;
                            self.close_island_window(false, false);
                            self.island.detaching = false;
                        }
                        self.open_island(target, Opening::Manual, true);
                    }
                }
                Effect::AfterClose(id) => {
                    self.close_island_window(extra, true);
                    self.cancel_island_transitions();
                    crate::flyout::finish_exit(None);
                    send(Event::Resume(page, id));
                }
                Effect::FinishWizard(done) => self.setup_island_complete(done, extra),
                Effect::Reset => self.reset_island(),
                Effect::Export => {
                    if let Some(ok) = backup::export(owner, &self.island.settings.values) {
                        self.island.report(
                            t(if ok {
                                "Preferences exported"
                            } else {
                                "Export failed"
                            })
                            .into(),
                        );
                    }
                }
                Effect::Import | Effect::Recover => {
                    self.import_island_settings(owner, matches!(effect, Effect::Recover))
                }
            }
        }
    }

    /// 先预览并试注册热键，只有可恢复且偏好提交成功时才处理勾选的工具数据。
    fn import_island_settings(&mut self, owner: isize, recover: bool) {
        let before = &self.island.settings.values;
        let result = if recover {
            backup::recovery(before)
        } else {
            backup::import(owner, before)
        };
        let data = backup::take_transfer();
        let (next, preview) = match result {
            Ok(Some(result)) => result,
            Ok(None) => return,
            Err(()) => {
                self.island.report(
                    t(if recover {
                        "No usable recovery point."
                    } else {
                        "This backup is invalid or unsupported."
                    })
                    .into(),
                );
                return;
            }
        };
        if !confirm(owner, &preview) {
            return;
        }
        let enabled = self.island.enabled();
        if !self.island.shortcuts.apply(&next, enabled) {
            self.island.report(t("Shortcut already in use").into());
            return;
        }
        if !backup::prepare_recovery(before) {
            self.island.shortcuts.apply(before, enabled);
            self.island
                .report(t("Could not create a recovery point. Nothing changed.").into());
            return;
        }
        let pin_changed = settings::flag(before, "popout_top") != settings::flag(&next, "popout_top");
        if self.island.settings.commit(next) {
            if pin_changed {
                self.update_detached_position();
            }
            let message = if let Some(data) = data {
                match self.island.tools.import(&data) {
                    Ok(n) => format!(
                        "{} · {}",
                        t("Preferences imported"),
                        crate::i18n::fill("{} items added", &n.to_string())
                    ),
                    Err(why) => format!("{} · {}", t("Preferences imported"), t(why)),
                }
            } else if recover {
                t("Preferences restored").into()
            } else {
                t("Preferences imported").into()
            };
            self.island.report(message);
        }
        self.island_preferences_changed();
    }

    pub(crate) fn reset_island(&mut self) {
        if self.island.settings.reset() {
            self.island.discard_guide();
            self.island_preferences_changed();
        }
    }

    pub(crate) fn island_input(&mut self, hwnd: isize, ev: FlyEv) {
        let extra = self.island.window(true) == hwnd;
        let Some(view) = self.island.view_for(extra) else {
            return;
        };
        let page = view.borrow().page;
        if self
            .island
            .editing
            .as_ref()
            .is_some_and(|e| e.owner == hwnd && e.alive())
            && matches!(
                ev,
                FlyEv::Down(..) | FlyEv::Up(..) | FlyEv::Key(_) | FlyEv::RightUp(..)
            )
        {
            if let Some(editor) = &self.island.editing {
                unsafe {
                    let _ = SetForegroundWindow(editor.hwnd);
                }
            }
            return;
        }
        if matches!(ev, FlyEv::Deactivated) {
            if self.island.editing.as_ref().is_some_and(|e| e.owner == hwnd)
                || self.island.busy
                || unsafe { GetForegroundWindow() }.0 as isize == hwnd
            {
                return;
            }
            if page == Page::Wizard {
                return;
            }
        }
        if matches!(ev, FlyEv::Down(..) | FlyEv::Key(_) | FlyEv::Wheel(_))
            && view.borrow().opening != Opening::Request
        {
            view.borrow_mut().manual();
        }
        if matches!(ev, FlyEv::Leave | FlyEv::Move(..) | FlyEv::Up(..)) {
            let away = matches!(ev, FlyEv::Leave) && self.island.editing.is_none() && !self.island.busy;
            view.borrow_mut().pointer_left(away, Instant::now());
        }
        let before = self.island.extra.as_ref().and_then(Flyout::island_position);
        let cmd = self.island_window_mut(extra).and_then(|w| w.handle(ev));
        if extra {
            let now = self.island.extra.as_ref().and_then(Flyout::island_position);
            if let Some((x, y)) = now.filter(|_| now != before) {
                self.island_setting(page, "popout_position", serde_json::json!([x, y]));
                self.update_island_panel(true, None);
            }
        }
        if matches!(cmd, Some(Cmd::Close)) {
            self.close_island_window(extra, false);
            self.sync_island();
            return;
        }
        let action = view.borrow_mut().intent.take();
        let Some(action) = action else { return };
        self.island_scope();
        match action {
            Target::Open(next) => self.open_island(next, Opening::Manual, extra),
            Target::Invoke(action) => self.dispatch_island_action(page, action, extra),
            Target::Back => self.island_back(extra),
            Target::Close if page == Page::Wizard => self.setup_island_complete(false, extra),
            Target::Close => self.close_island_window(extra, true),
            Target::Detach => self.apply_island_effects(page, extra, vec![Effect::Detach(page)]),
            Target::Reorder(tool, to) => {
                if let Some(order) = super::state::rearrange(&self.island.settings.values, tool, to) {
                    self.island_setting(page, "custom_order", order);
                }
            }
            Target::PinWindow => {
                let pin = !settings::flag(&self.island.settings.values, "popout_top");
                self.island_setting(page, "popout_top", pin.into());
                self.update_detached_position();
            }
            Target::ResizeWindow => {
                let old = self.island.settings.values["popout_width"]
                    .as_u64()
                    .unwrap_or(544);
                let next = match old {
                    0..=499 => 544,
                    500..=599 => 680,
                    _ => 440,
                };
                self.island_setting(page, "popout_width", next.into());
            }
        }
        self.sync_island();
    }

    fn island_hotkey(&mut self, id: i32, packed: u32) {
        let Some((key, page)) = self.island.shortcuts.trigger(id, packed) else {
            return;
        };
        if self.island.quiet() || self.island.editing.is_some() {
            return;
        }
        match page {
            Page::Translate => {
                if settings::flag(&self.island.settings.values, "translate") {
                    self.dispatch_island_action(page, Action::Click(super::translate::READ_SELECTION), false);
                }
                self.open_island(page, Opening::Manual, false);
            }
            Page::Music if key != "key_music" => {
                if let Some(action) = self.island.playback_shortcut(key) {
                    self.dispatch_island_action(page, action, false);
                }
            }
            Page::Capture if key == "key_record" => {
                self.dispatch_island_action(page, Action::Click(system::RECORD), false)
            }
            Page::Capture => self.dispatch_island_action(page, Action::Click(system::SCREENSHOT), false),
            Page::Topmost => self.dispatch_island_action(page, Action::Click(system::TOGGLE_TOPMOST), false),
            _ if self.island.page(false) == Some(page) => self.close_island_window(false, true),
            _ => self.open_island(page, Opening::Manual, false),
        }
    }

    fn handle_island_drop(&mut self) {
        while let Some(event) = tools::take_drop() {
            if !self.island.enabled() || !self.island.visible || self.island.editing.is_some() {
                continue;
            }
            match event {
                tools::DropEvent::Hover(true) => {
                    self.island.drag_deadline = None;
                    if self.island.page(false) != Some(Page::Shelf) {
                        if let Some(old) = self.island.page(false) {
                            if matches!(old, Page::Approvals | Page::Wizard) {
                                continue;
                            }
                            self.island
                                .preview_shelf(self.fly.as_ref().map_or(0., |f| f.island_scroll()));
                            self.update_island_panel(false, Some(0.));
                        } else {
                            self.open_island(Page::Shelf, Opening::Drag, false);
                        }
                    }
                }
                tools::DropEvent::Hover(false) => {
                    self.island.drag_deadline = Some(Instant::now() + Duration::from_millis(270));
                    unsafe {
                        SetTimer(HWND(self.island.hwnd as _), DRAG_TIMER, 280, Some(timer));
                    }
                }
                tools::DropEvent::Files(paths) => {
                    self.island.drag_deadline = None;
                    self.island.end_shelf_preview(true);
                    if let Some(view) = &self.island.view {
                        view.borrow_mut().manual();
                    }
                    self.dispatch_island_action(Page::Shelf, Action::Drop(paths), false);
                }
            }
        }
        if self.island.drag_deadline.is_some_and(|t| Instant::now() >= t) {
            self.island.drag_deadline = None;
            if self
                .island
                .view
                .as_ref()
                .is_some_and(|v| v.borrow().opening == Opening::Drag)
            {
                if let Some(scroll) = self.island.end_shelf_preview(false) {
                    self.update_island_panel(false, Some(scroll));
                } else {
                    self.close_island_window(false, false);
                }
            }
        }
    }

    fn poll_island(&mut self) {
        if self.island.guide_ready(self.fly.is_some(), self.win.is_some()) {
            self.open_island(Page::Wizard, Opening::Alert, false);
        }
        if self.island.editing.is_none()
            && !self.island.busy
            && self
                .island
                .view
                .as_ref()
                .is_some_and(|v| v.borrow().expiry.is_some_and(|end| end <= Instant::now()))
        {
            self.close_island_window(false, false);
        }
        self.island.expire_banner();
        self.handle_island_drop();
        let events = self.island.poll();
        for (page, batch) in events {
            let extra = self.island.page(true) == Some(page) && self.island.page(false) != Some(page);
            self.apply_island_effects(page, extra, batch);
        }
    }

    pub(crate) fn handle_island(&mut self, event: Event) {
        // F11 can change screen coverage without changing the foreground HWND.
        // Standalone mode has neither Dock refreshes nor AppBar notifications.
        if self.island_only() && matches!(event, Event::ServiceTick) {
            self.update_fullscreen();
        }
        self.island_scope();
        match event {
            Event::StripHover(key, active) => self.hold_message(key, false, active),
            Event::StripFocus(part) => self.focus_strip(part),

            // 退出等待循环独占此事件。旧窗口关闭后的延迟消息不能影响新的会话。
            Event::StayOpen(_) => return,
            Event::Accessible(handle, id, focus) => {
                let hwnd = HWND(handle as _);
                let valid = if focus {
                    super::accessibility::take_focus(hwnd, id)
                } else {
                    super::accessibility::take_invoke(hwnd, id)
                };
                if !valid {
                    return;
                }
                if let Some(bar) = self.bar.as_ref().filter(|bar| bar.hwnd == hwnd) {
                    let Some(hit) = bar.accessible_island_action(id) else { return };
                    if focus {
                        self.focus_strip(Some(hit.part()));
                    } else {
                        self.activate_strip(hit);
                    }

                } else if self.island.owns(handle) {
                    let extra = self.island.window(true) == handle;
                    if let Some(w) = self.island_window_mut(extra) {
                        w.island_accessible_action(id, focus);
                    }
                    self.island_input(handle, FlyEv::Data);
                }
            }
            Event::Wake | Event::ServiceTick => self.poll_island(),
            Event::Activate(hit) => self.activate_strip(hit),

            Event::Settings => self.open_island(Page::Settings, Opening::Manual, false),
            Event::Devices => {
                system::device_change();
                self.poll_island();
            }
            Event::Theme => {
                super::theme::refresh();
                self.cancel_island_transitions();
                for extra in [false, true] {
                    if let Some(window) = self.island_window_mut(extra) {
                        window.render();
                    }
                }
                if let Some(bar) = self.bar.as_mut() {
                    bar.redraw();
                }
            }
            Event::Shell(code, window) => self.island.shell_event(code, window),
            Event::Hotkey(id, packed) => self.island_hotkey(id, packed),
            Event::ApprovalKey(hwnd, vk) => {
                if self.island.main_window == hwnd && self.island.approval_visible() {
                    if let Some(action) = self.island.agents.shortcut(vk) {
                        self.dispatch_island_action(Page::Approvals, action, false);
                    }
                }
            }
            Event::Resume(page, id) => self.dispatch_island_action(page, Action::Click(id), false),
            Event::Cycle(delta) => {
                if !self.island.enabled()
                    || delta == 0
                    || !settings::flag(&self.island.settings.values, "wheel_tools")
                {
                    return;
                }
                let items = super::state::tool_order(&self.island.settings.values);
                let active = self.island.page(false);
                let last = items.iter().position(|p| Some(*p) == active);
                let next = match (last, delta > 0) {
                    (Some(i), true) => (i + items.len() - 1) % items.len(),
                    (Some(i), false) => (i + 1) % items.len(),
                    (None, true) => items.len() - 1,
                    _ => 0,
                };
                self.open_island(items[next], Opening::Manual, false);
            }
            Event::Edited(w, ok) => {
                let Some(editor) = self.island.editing.as_ref().filter(|e| e.hwnd.0 as isize == w) else {
                    return;
                };
                let (owner, page, id) = (editor.owner, editor.page, editor.action);
                let value = if ok {
                    let Some(text) = editor.value() else { return };
                    Some(text)
                } else {
                    None
                };
                self.island.editing = None;
                let extra = owner == self.island.window(true);
                if self.island.owns(owner) && self.island.page(extra) == Some(page) {
                    if let Some(window) = self.island_window_mut(extra) {
                        window.raise();
                    }
                    if let Some(text) = value {
                        self.dispatch_island_action(page, Action::Edited(id, text), extra);
                    }
                }
                self.poll_island();
            }
        }
        self.sync_island();
    }
}
