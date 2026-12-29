use super::super::api::{Action, Context, Effect, InputKind, Page, Row};
use super::super::settings::{preview_mode, PreviewMode, PREVIEW_MODE_KEY};
use super::inbox::{clean, App, Client, Notice};
use super::{telegram, Access, Filter, Notifications, Screen};
use crate::i18n::{fill, t};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const SETTINGS: u32 = 1;
const LIST: u32 = 2;
const ALL: u32 = 3;
const UNREAD: u32 = 4;
const MUTED: u32 = 5;
const MARK: u32 = 6;
const SEARCH: u32 = 7;
const RESET_SEARCH: u32 = 8;
const REQUEST: u32 = 9;
const OS_SETTINGS: u32 = 10;
const DISCONNECT: u32 = 11;
const ACCESS: u32 = 12;
const SOURCES: u32 = 13;
const CLEAR: u32 = 14;
const SOUND: u32 = 15;
const OTHER: u32 = 16;
const QQ: u32 = 17;
const TELEGRAM: u32 = 18;
const DURATION: u32 = 19;
const RETRY_HISTORY: u32 = 20;
const REFRESH: u32 = 21;
const APP_SEARCH: u32 = 22;
const RESET_APP_SEARCH: u32 = 23;
const GROUP_BACK: u32 = 24;
const CLEAR_MUTED: u32 = 25;
// 直接选择目标模式，切到「仅图标和数量」时无需经过会展示正文的模式。
const PREVIEW_CHOICES: [(u32, PreviewMode, &str); 3] = [
    (26, PreviewMode::Hover, "On hover"),
    (27, PreviewMode::Direct, "Immediately"),
    (28, PreviewMode::Icon, "Icon and count"),
];
const MASK: u32 = 0x00ff_ffff;
const READ: u32 = 0x0100_0000;
const GROUP: u32 = 0x0200_0000;
const DELETE: u32 = 0x0300_0000;
const OPEN: u32 = 0x0400_0000;
const APP: u32 = 0x0500_0000;
const RECEIVE: u32 = 0x0600_0000;
const APP_SOUND: u32 = 0x0700_0000;
const INCLUDE: u32 = 0x0800_0000;
const EXCLUDE: u32 = 0x0900_0000;
const SAVE: u32 = 0x0a00_0000;
const DEFAULT: u32 = 0x0b00_0000;
// 0x0c and 0x0d belong to Telegram. Bind the bulk action to the newest
// displayed result so later arrivals cannot enter an already queued click.
const DISMISS_ALL: u32 = 0x0e00_0000;

fn elapsed(at: i64) -> String {
    let seconds = crate::ai_usage::now().saturating_sub(at);
    if seconds < 5 {
        t("Now").to_owned()
    } else {
        fill("{} ago", &crate::ai_usage::span(seconds))
    }
}

fn text(rows: &mut Vec<Row>, message: &str) {
    let mut line = String::new();
    let mut width = 0;
    for c in message.chars() {
        let n = if c.is_ascii() { 1 } else { 2 };
        if width + n > 52 {
            rows.push(Row::text(std::mem::take(&mut line)));
            width = 0;
        }
        line.push(c);
        width += n;
    }
    if !line.is_empty() {
        rows.push(Row::text(line));
    }
}

fn change(key: &str, value: Value) -> Vec<Effect> {
    vec![Effect::Set(key.to_string(), value), Effect::Refresh]
}

fn title(app: &App, unread: bool) -> String {
    if unread {
        format!("• {}", app.name)
    } else {
        app.name.clone()
    }
}

fn summary_status(access: Access) -> &'static str {
    t(match access {
        Access::Idle => "Connect Windows to receive new notifications here.",
        Access::Asking => "Waiting for Windows permission…",
        Access::Starting => "Connecting to Windows notifications…",
        Access::Allowed => "Connected. Only new notifications are shown.",
        Access::Denied => "Windows has not granted access. Review notification access in Windows Settings.",
        Access::Unsupported => "Notification access needs a supported Windows installation and app identity.",
        Access::Temporary => "Windows notifications are temporarily unavailable. Try again.",
    })
}

impl Notifications {
    /// Use the same route as the visible Back/Cancel buttons. A rule draft
    /// can be opened from the inbox reader as well as from the app list.
    pub(super) fn back_inside(&mut self, ctx: &Context<'_>) -> Option<Vec<Effect>> {
        if !ctx.enabled {
            return None;
        }
        let id = match self.screen {
            Screen::App(_) => SOURCES,
            Screen::Sources if !self.app_search.is_empty() => RESET_APP_SEARCH,
            Screen::Sources => SETTINGS,
            Screen::Reader(_) | Screen::Settings => LIST,
            Screen::List if self.group.is_some() => GROUP_BACK,
            Screen::List if !self.search.is_empty() => RESET_SEARCH,
            Screen::List if self.filter != Filter::All => ALL,
            Screen::List => return None,
        };
        self.opening = None;
        Some(self.handle(ctx, Action::Click(id)))
    }

    fn connection(&self, ctx: &Context<'_>, rows: &mut Vec<Row>) {
        if !ctx.on("notifications") {
            rows.push(Row::text(t(
                "Choose Windows notification access or app activity alerts in Features and access.",
            )));
            rows.push(Row::buttons([(ACCESS, t("Features and access"))]));
            return;
        }
        rows.push(Row::text(summary_status(self.access)));
        match self.access {
            Access::Asking | Access::Starting => {}
            Access::Allowed => rows.push(Row::buttons([
                (REFRESH, t("Refresh")),
                (DISCONNECT, t("Disconnect")),
                (OS_SETTINGS, t("Windows Settings")),
            ])),
            Access::Temporary if self.feed.is_some() => rows.push(Row::buttons([
                (REFRESH, t("Retry")),
                (DISCONNECT, t("Disconnect")),
            ])),
            _ => rows.push(Row::buttons([
                (REQUEST, t("Request access")),
                (OS_SETTINGS, t("Windows Settings")),
            ])),
        }
    }

    pub(super) fn display(&self, ctx: &Context<'_>, item: &Notice) -> bool {
        if item.dismissed {
            return false;
        }
        if item.stamp.is_some() {
            ctx.on("notice_connected") && ctx.on("notifications") && self.policy.accepts(&item.app)
        } else {
            item.app.client.enabled(ctx)
        }
    }

    fn filtered<'a>(&'a self, ctx: &Context<'_>) -> Vec<&'a Notice> {
        let search = self.search.to_lowercase();
        self.inbox
            .items
            .iter()
            .filter(|entry| {
                if !self.display(ctx, entry) {
                    return false;
                }
                if self
                    .group
                    .as_ref()
                    .is_some_and(|group| group != entry.app.group())
                {
                    return false;
                }
                let selected = match self.filter {
                    Filter::All => !entry.filtered,
                    Filter::Unread => !entry.filtered && entry.unread,
                    Filter::Muted => entry.filtered,
                };
                selected
                    && (search.is_empty()
                        || entry.app.name.to_lowercase().contains(&search)
                        || (ctx.on("messages")
                            && (entry.title.to_lowercase().contains(&search)
                                || entry.body.to_lowercase().contains(&search))))
            })
            .collect()
    }

    fn list(&self, ctx: &Context<'_>) -> Vec<Row> {
        let mut entries = self.filtered(ctx);
        let mut actions = vec![(SEARCH, t("Search")), (SETTINGS, t("Settings"))];
        if let Some(first) = entries.first() {
            actions.push((MARK, t("Mark seen")));
            actions.push((DISMISS_ALL | first.id, t("Dismiss all")));
        }
        let mut rows = vec![Row::buttons(actions)];
        if ctx.on("notifications") && self.access != Access::Allowed {
            self.connection(ctx, &mut rows);
        }
        if let Some(group) = &self.group {
            let name = self
                .inbox
                .items
                .iter()
                .find(|e| e.app.group() == group)
                .map(|n| n.app.name.as_str())
                .unwrap_or_else(|| t("Notifications"));
            rows.push(Row::item(GROUP_BACK, name, t("Back to all applications")));
        } else {
            let selected = |filter, label: &str| {
                if self.filter == filter {
                    format!("✓ {}", t(label))
                } else {
                    t(label).to_owned()
                }
            };
            rows.push(Row::buttons([
                (ALL, selected(Filter::All, "All")),
                (UNREAD, selected(Filter::Unread, "Unread")),
                (MUTED, selected(Filter::Muted, "Filtered")),
            ]));
        }
        if !self.search.is_empty() {
            rows.push(Row::item(RESET_SEARCH, &self.search, t("Clear search")));
        }
        if entries.is_empty() {
            if !ctx.on("notifications") && !Client::IM.into_iter().any(|app| app.enabled(ctx)) {
                self.connection(ctx, &mut rows);
            } else {
                rows.push(Row::text(t(if self.search.is_empty() {
                    "No notifications here yet"
                } else {
                    "No matching notifications"
                })));
            }
            return rows;
        }
        // 列表与常驻图标按事件时间选最新来源。批量忽略仍以接收顺序截断，避免误删迟到项。
        entries.sort_by_key(|item| std::cmp::Reverse(item.created));
        let mut groups = BTreeSet::new();
        for entry in &entries {
            let group = entry.app.group();
            if self.group.is_none() && !groups.insert(group) {
                continue;
            }
            let body = entry.description(self.permitted(ctx) && self.policy.messages, 88);
            let detail = format!("{} · {body}", elapsed(entry.at()));
            if self.group.is_none() {
                let group_count = entries.iter().filter(|e| e.app.group() == group).count();
                if group_count > 1 {
                    let count = entries
                        .iter()
                        .filter(|e| e.app.group() == group && e.unread)
                        .count();
                    let heading = format!(
                        "{}  ·  {}",
                        title(&entry.app, count > 0),
                        fill("{} notifications", &group_count.to_string())
                    );
                    rows.push(Row::item(GROUP | entry.id, heading, detail));
                    continue;
                }
            }
            rows.push(Row::item(
                READ | entry.id,
                title(&entry.app, entry.unread),
                detail,
            ));
        }
        if self.filter == Filter::Muted {
            rows.push(Row::buttons([(CLEAR_MUTED, t("Clear filtered notifications"))]));
        }
        rows
    }

    fn reader(&self, ctx: &Context<'_>, id: u32) -> Vec<Row> {
        let mut rows = vec![Row::buttons([(LIST, t("Back to notifications"))])];
        let Some(item) = self.inbox.by_id(id).filter(|n| self.display(ctx, n)) else {
            rows.push(Row::text(t("Notification no longer available")));
            return rows;
        };
        rows.push(Row::heading(format!("{} · {}", item.app.name, elapsed(item.at()))));
        if self.permitted(ctx) && self.policy.messages && (!item.title.is_empty() || !item.body.is_empty()) {
            text(&mut rows, &item.title);
            text(&mut rows, &item.body);
        } else if item.stamp.is_none() {
            rows.push(Row::text(t(
                "This app requested attention. Open it to read the message.",
            )));
        } else {
            rows.push(Row::text(t(
                "Message content is unavailable. Only new notifications can include text.",
            )));
        }
        if self.opening == Some(id) || self.chat_pending(id) {
            rows.push(Row::text(t("Opening the original app…")));
        } else {
            if item.app.client == Client::Telegram {
                if self.chat_target(ctx, id).is_some() {
                    rows.push(Row::buttons([(telegram::OPEN | id, t("Open public chat"))]));
                } else {
                    rows.push(Row::text(t(
                        "No complete public username is available. Open Telegram to find this conversation.",
                    )));
                }
            }
            rows.push(Row::buttons([
                (OPEN | id, t("Open app")),
                (DELETE | id, t("Remove from island")),
            ]));
        }
        if let Some((key, _)) = self
            .inbox
            .catalog
            .get(&item.app.id)
            .filter(|_| item.stamp.is_some())
        {
            rows.push(Row::buttons([(APP | *key, t("Rules for this app"))]));
        }
        rows
    }

    fn settings(&self, ctx: &Context<'_>) -> Vec<Row> {
        let mut rows = vec![Row::buttons([
            (LIST, t("Back to notifications")),
            (ACCESS, t("Features and access")),
        ])];
        let selected = preview_mode(ctx.settings);
        rows.push(Row::heading(t("Capsule preview")));
        rows.push(Row::buttons(PREVIEW_CHOICES.map(|(id, mode, label)| {
            let mark = if mode == selected { "✓ " } else { "" };
            (id, format!("{mark}{}", t(label)))
        })));
        rows.push(Row::text(t("Notifications and mail share this setting. Existing permissions still apply.")));
        rows.push(Row::item(
            DURATION,
            t("Preview duration"),
            fill("{} seconds", &self.policy.seconds.to_string()),
        ));
        rows.push(Row::heading(t("Windows notifications")));
        self.connection(ctx, &mut rows);
        if ctx.on("notifications") {
            rows.push(Row::toggle(QQ, "QQ", self.policy.qq));
            rows.push(Row::toggle(TELEGRAM, "Telegram", self.policy.telegram));
            rows.push(Row::toggle(OTHER, t("Other applications"), self.policy.other));
            rows.push(Row::item(
                SOURCES,
                t("App rules"),
                t("Choose apps, keywords and alert sounds"),
            ));
            rows.push(Row::text(t(if self.policy.messages {
                "Message previews are allowed for selected apps."
            } else {
                "Previews are hidden. Keyword filters need message access."
            })));
        }
        rows.push(Row::heading(t("Activity alerts")));
        let apps = Client::IM
            .into_iter()
            .filter(|c| c.enabled(ctx))
            .map(Client::label)
            .collect::<Vec<_>>()
            .join(" · ");
        rows.push(Row::item(
            ACCESS,
            if apps.is_empty() {
                t("Choose messaging apps").to_owned()
            } else {
                apps
            },
            t("Taskbar flashes show the app name only."),
        ));
        rows.push(Row::toggle(SOUND, t("Notification sound"), self.policy.sound));

        rows.push(Row::heading(t("Local notification history")));
        rows.push(Row::text(t(if self.policy.history {
            "Up to 200 Windows notifications are encrypted on this computer. Chat alerts stay in memory."
        } else {
            "History is paused. You can clear previously saved notifications below."
        })));
        if self.history_error {
            rows.push(Row::text(t(
                "Could not access saved notifications. Existing history was kept.",
            )));
            rows.push(Row::buttons([(RETRY_HISTORY, t("Retry"))]));
        }
        if self.clearing {
            rows.push(Row::text(t("Clearing history…")));
        } else {
            rows.push(Row::buttons([(CLEAR, t("Clear local notifications"))]));
        }
        rows
    }

    fn rules(&self) -> Vec<Row> {
        let mut rows = vec![Row::buttons([
            (SETTINGS, t("Back")),
            (APP_SEARCH, t("Find an app")),
        ])];
        if !self.app_search.is_empty() {
            rows.push(Row::item(RESET_APP_SEARCH, &self.app_search, t("Clear search")));
        }
        let q = self.app_search.to_lowercase();
        let mut apps: Vec<_> = self
            .inbox
            .catalog
            .values()
            .filter(|(_, app)| {
                !app.id.starts_with("shell.")
                    && (q.is_empty()
                        || app.name.to_lowercase().contains(&q)
                        || app.id.to_lowercase().contains(&q))
            })
            .collect();
        apps.sort_by_cached_key(|(_, app)| app.name.to_lowercase());
        if apps.is_empty() {
            rows.push(Row::text(t(
                "Apps appear here after they send a Windows notification.",
            )));
        }
        for (key, app) in apps {
            let label = if self.policy.accepts(app) {
                t("Receiving")
            } else {
                t("Not receiving")
            };
            rows.push(Row::item(APP | *key, &app.name, format!("{label} · {}", app.id)));
        }
        rows
    }

    fn rule(&self, ctx: &Context<'_>, key: u32) -> Vec<Row> {
        let Some((app, rule)) = &self.draft else {
            return self.rules();
        };
        let mut rows = vec![
            Row::heading(&app.name),
            Row::text(&app.id),
            Row::toggle(
                RECEIVE | key,
                t("Receive notifications"),
                rule.receive.unwrap_or_else(|| self.policy.accepts(app)),
            ),
            Row::toggle(
                APP_SOUND | key,
                t("Notification sound"),
                rule.sound.unwrap_or(self.policy.sound),
            ),
        ];
        if !self.policy.messages || !ctx.on("messages") {
            rows.push(Row::item(
                ACCESS,
                t("Message access"),
                t("Enable message previews to use keyword filters."),
            ));
        } else {
            let terms = |words: &[String]| {
                if words.is_empty() {
                    t("No keywords").to_owned()
                } else {
                    words.join(" · ")
                }
            };
            rows.push(Row::item(
                INCLUDE | key,
                t("Only show matches"),
                terms(&rule.include),
            ));
            rows.push(Row::item(EXCLUDE | key, t("Mute matches"), terms(&rule.mute)));
            rows.push(Row::text(t(
                "Enter one keyword per line. Muted matches take precedence.",
            )));
        }
        rows.push(Row::buttons([
            (SOURCES, t("Cancel")),
            (DEFAULT | key, t("Reset rule")),
            (SAVE | key, t("Save")),
        ]));
        rows
    }

    pub(super) fn render(&self, ctx: &Context<'_>) -> Vec<Row> {
        match self.screen {
            Screen::List => self.list(ctx),
            Screen::Settings => self.settings(ctx),
            Screen::Reader(id) => self.reader(ctx, id),
            Screen::Sources => self.rules(),
            Screen::App(key) => self.rule(ctx, key),
        }
    }

    fn edit_rule(&mut self, ctx: &Context<'_>, id: u32, action: Action) -> Vec<Effect> {
        let key = id & MASK;
        if self.screen != Screen::App(key) || !self.permitted(ctx) {
            return Vec::new();
        }
        let Some((app, rule)) = &mut self.draft else {
            return Vec::new();
        };
        let verb = id & !MASK;
        match (verb, action) {
            (RECEIVE, Action::Click(_)) => {
                rule.receive = Some(!rule.receive.unwrap_or_else(|| self.policy.accepts(app)))
            }
            (APP_SOUND, Action::Click(_)) => rule.sound = Some(!rule.sound.unwrap_or(self.policy.sound)),
            (INCLUDE | EXCLUDE, Action::Click(_)) if self.policy.messages => {
                let (label, keywords) = if verb == INCLUDE {
                    ("Only show matches", &rule.include)
                } else {
                    ("Mute matches", &rule.mute)
                };
                return vec![Effect::Edit(
                    id,
                    t(label).to_owned(),
                    keywords.join("\n"),
                    InputKind::Multiline,
                )];
            }
            (INCLUDE | EXCLUDE, Action::Edited(_, text)) if self.policy.messages => {
                rule.edit(verb == INCLUDE, &text)
            }
            (DEFAULT, Action::Click(_)) => *rule = Default::default(),
            (SAVE, Action::Click(_)) => {
                let updated = self.policy.save_rule(app, rule.clone());
                self.screen = self.previous.take().unwrap_or(Screen::Sources);
                self.draft = None;
                return vec![
                    Effect::Set("notice_rules".into(), updated),
                    Effect::PopScroll,
                    Effect::Refresh,
                ];
            }
            _ => return Vec::new(),
        }
        vec![Effect::Refresh]
    }

    fn open_app(&mut self, ctx: &Context<'_>, id: u32) -> Vec<Effect> {
        if self.opening.is_some() || self.chat_pending(id) {
            return Vec::new();
        }
        let Some(item) = self.inbox.by_id(id).filter(|n| self.display(ctx, n)).cloned() else {
            return Vec::new();
        };
        if self.client(ctx).is_some_and(|client| client.open(&item)) {
            self.focus.begin(&item, std::time::Instant::now());
            self.opening = Some(id);
            vec![Effect::Refresh]
        } else {
            vec![Effect::Toast(t("The source window is no longer available").into())]
        }
    }

    pub(super) fn dismiss_banner(&mut self, id: u32) {
        if self.inbox.preview().is_some_and(|n| n.id == id) {
            if self.opening == Some(id) {
                self.opening = None;
            }
            self.inbox.dismiss(id);
        }
    }

    fn dismiss_results(&mut self, ctx: &Context<'_>, first: u32) -> Vec<Effect> {
        if self.screen != Screen::List || ctx.page != Some(Page::Notifications) {
            return Vec::new();
        }
        let ids: BTreeSet<_> = self.filtered(ctx).into_iter()
            .skip_while(|item| item.id != first)
            .map(|item| item.id)
            .collect();
        if ids.is_empty() {
            return Vec::new();
        }
        if self.opening.is_some_and(|id| ids.contains(&id)) {
            self.opening = None;
        }
        self.inbox.dismiss_matching(|id| ids.contains(&id));
        vec![Effect::Refresh]
    }

    pub(super) fn handle(&mut self, ctx: &Context<'_>, action: Action) -> Vec<Effect> {
        if !ctx.enabled {
            self.telegram = None;
            return Vec::new();
        }
        let id = match &action {
            Action::Click(id) | Action::Confirmed(id) | Action::Edited(id, _) => *id,
            _ => return Vec::new(),
        };
        if matches!(action, Action::Confirmed(_)) && id & !MASK == telegram::CONFIRM {
            return self.confirm_chat(ctx, id);
        }
        if matches!(action, Action::Click(_)) && id & !MASK == telegram::OPEN {
            return self.ask_chat(ctx, id & MASK);
        }
        self.leave_chat();
        if matches!(action, Action::Click(_)) && id & !MASK == DISMISS_ALL {
            return self.dismiss_results(ctx, id & MASK);
        }
        if id >= RECEIVE {
            return self.edit_rule(ctx, id, action);
        }
        if self.screen == Screen::Settings && matches!(action, Action::Click(_)) {
            if let Some((_, mode, _)) = PREVIEW_CHOICES.iter().find(|(key, _, _)| *key == id) {
                return change(PREVIEW_MODE_KEY, json!(mode));
            }
        }
        let value = id & MASK;
        let before = self.screen;
        let old_group = self.group.is_some();
        match action {
            Action::Click(ACCESS) => return vec![Effect::Open(Page::Permissions)],
            Action::Click(REQUEST) => return self.grant(ctx),
            Action::Click(OS_SETTINGS) => {
                if self.client(ctx).is_some_and(|c| c.settings()) { return vec![Effect::Close]; }
            }
            Action::Click(DISCONNECT) => return self.disconnect(ctx),
            Action::Click(REFRESH) => {
                if let Some(feed) = &self.feed { feed.refresh(); }
                self.expiry = None;
            }
            Action::Click(SETTINGS) => self.screen = Screen::Settings,
            Action::Click(LIST) => self.screen = Screen::List,
            Action::Click(GROUP_BACK) => self.group = None,
            Action::Click(ALL) => self.filter = Filter::All,
            Action::Click(UNREAD) => self.filter = Filter::Unread,
            Action::Click(MUTED) => self.filter = Filter::Muted,
            Action::Click(SEARCH) => return vec![Effect::Edit(id, t("Search notifications").to_owned(), self.search.clone(), InputKind::Line)],
            Action::Click(APP_SEARCH) => return vec![Effect::Edit(id, t("Find an app").to_owned(), self.app_search.clone(), InputKind::Line)],
            Action::Edited(SEARCH, query) => self.search = clean(&query, 120),
            Action::Edited(APP_SEARCH, query) => self.app_search = clean(&query, 120),
            Action::Click(RESET_SEARCH) => self.search.clear(),
            Action::Click(RESET_APP_SEARCH) => self.app_search.clear(),
            Action::Click(MARK) => {
                let visible: Vec<_> = self.filtered(ctx).iter().map(|n| n.id).collect();
                for id in visible { self.inbox.mark(id); }
            }
            Action::Click(CLEAR) => return vec![Effect::Confirm(CLEAR, t("Clear local notifications and saved history? Windows and the original apps are unchanged.").into())],
            Action::Confirmed(CLEAR) => return self.clear_history(ctx),
            Action::Click(CLEAR_MUTED) => return vec![Effect::Confirm(CLEAR_MUTED, t("Remove all filtered notifications from WinDock?").into())],
            Action::Confirmed(CLEAR_MUTED) => self.inbox.clear_filtered(),
            Action::Click(RETRY_HISTORY) => {
                self.history_error = false;
                if self.history_loaded { self.inbox.changed = true; }
            }
            Action::Click(SOURCES) => {
                self.screen = self.previous.take().unwrap_or(Screen::Sources);
                self.draft = None;
            }
            Action::Click(SOUND) => return change("notice_sound", json!(!self.policy.sound)),
            Action::Click(OTHER) => return change("notice_other", json!(!self.policy.other)),
            Action::Click(QQ) => return change("notice_qq", json!(!self.policy.qq)),
            Action::Click(TELEGRAM) => return change("notice_telegram", json!(!self.policy.telegram)),
            Action::Click(DURATION) => {
                let next = [3, 5, 8, 12, 20, 30].into_iter().find(|n| *n > self.policy.seconds).unwrap_or(3);
                return change("notice_seconds", json!(next));
            }
            Action::Click(_) if id & !MASK == APP && self.permitted(ctx) => {
                if let Some(app) = self.inbox.app(value) {
                    self.draft = Some((app.clone(), self.policy.rules.get(&app.id).cloned().unwrap_or_default()));
                    self.previous = Some(self.screen);
                    self.screen = Screen::App(value);
                }
            }
            Action::Click(_) if id & !MASK == GROUP => {
                if let Some(item) = self.inbox.by_id(value) { self.group = Some(item.app.group().to_owned()); }
            }
            Action::Click(_) if id & !MASK == READ => {
                if self.inbox.by_id(value).is_some_and(|n| self.display(ctx, n)) {
                    self.screen = Screen::Reader(value);
                    // 点开详情即视作本地已读。跳转 Telegram 公开会话仍须另行确认。
                    self.inbox.mark(value);
                }
            }
            Action::Click(_) if id & !MASK == DELETE && self.screen == Screen::Reader(value) => {
                self.inbox.delete(value);
                self.screen = Screen::List;
            }
            Action::Click(_) if id & !MASK == OPEN && self.screen == Screen::Reader(value) => {
                return self.open_app(ctx, value);
            }
            _ => return Vec::new(),
        }
        if before != self.screen || old_group != self.group.is_some() {
            let back = match (before, self.screen) {
                (Screen::App(_), _)
                | (Screen::Reader(_), Screen::List)
                | (Screen::Sources, Screen::Settings)
                | (Screen::Settings, Screen::List) => true,
                _ => old_group && self.group.is_none(),
            };
            return vec![
                if back {
                    Effect::PopScroll
                } else {
                    Effect::PushScroll
                },
                Effect::Refresh,
            ];
        }
        vec![Effect::Refresh]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::inbox::{Policy, Stamp};
    use std::time::Instant;

    fn context(settings: &Value) -> Context<'_> {
        Context {
            host: 0,
            window: 0,
            page: Some(Page::Notifications),
            settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        }
    }

    fn add(notices: &mut Notifications, app: &str, title: &str, id: u32) -> u32 {
        let item = Notice::from_toast(
            App::from_id(app, app).unwrap(),
            Stamp { id, created: 133_000_000_000_000_000 + i64::from(id) },
            &[title.to_owned()],
        );
        let token = item.id;
        notices.inbox.push(item, &notices.policy, Instant::now(), false);
        token
    }

    fn dismiss_button(notices: &Notifications, ctx: &Context<'_>) -> Option<Action> {
        notices.list(ctx).into_iter().find_map(|row| {
            let Row::Buttons(actions) = row else { return None };
            actions.into_iter()
                .find(|(id, _)| id & !MASK == DISMISS_ALL)
                .map(|(id, _)| Action::Click(id))
        })
    }

    #[test]
    fn opening_an_unread_group_keeps_its_messages_until_an_individual_row_is_read() {
        let settings = json!({
            "notifications":true, "notice_connected":true, "messages":true, "notice_qq":true, "wechat":true
        });
        let ctx = context(&settings);
        let mut notices = Notifications::unread_fixture(&settings);
        notices.open_unread();
        let rows = notices.list(&ctx);
        let ids = rows.iter().filter_map(|row| match row {
            Row::Item { id, .. } => Some(*id),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0] & !MASK, READ);
        assert_eq!(ids[1] & !MASK, GROUP);
        notices.handle(&ctx, Action::Click(ids[1]));
        let grouped = notices.unread_summary(&ctx).unwrap();
        assert_eq!((grouped.count, grouped.unknown), (2, true));
        let id = notices.filtered(&ctx)[0].id;
        notices.handle(&ctx, Action::Click(READ | id));
        assert_eq!(notices.screen, Screen::Reader(id));
        assert!(!notices.inbox.by_id(id).unwrap().unread);
        let remaining = notices.unread_summary(&ctx).unwrap();
        assert_eq!((remaining.count, remaining.unknown), (1, true));
        assert!(notices.clients.is_none());
    }

    #[test]
    fn unread_list_shows_the_latest_created_message_before_late_deliveries() {
        let settings = json!({"notifications":true,"notice_connected":true,"messages":true});
        let ctx = context(&settings);
        let mut notices = Notifications::default();
        notices.access = Access::Allowed;
        notices.policy = Policy::read(&ctx);
        let newest = add(&mut notices, "first.app", "Newer", 4);
        let delayed = add(&mut notices, "second.app", "Older", 2);
        notices.open_unread();
        let ids = notices.list(&ctx).into_iter().filter_map(|row| match row {
            Row::Item { id, .. } => Some(id),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(ids, vec![READ | newest, READ | delayed]);
        assert_eq!(notices.unread_summary(&ctx).unwrap().id, u64::from(newest));
    }

    #[test]
    fn capsule_preview_buttons_choose_one_mode_without_changing_access() {
        let mut settings = json!({"messages": false, "mail_preview": false});
        let mut notices = Notifications::default();
        notices.handle(&context(&settings), Action::Click(SETTINGS));
        for (id, mode, _) in PREVIEW_CHOICES {
            let effects = notices.handle(&context(&settings), Action::Click(id));
            let [Effect::Set(key, value), Effect::Refresh] = effects.as_slice() else {
                panic!("expected one preference update");
            };
            assert_eq!(key, PREVIEW_MODE_KEY);
            settings[key.as_str()] = value.clone();
            assert_eq!(preview_mode(&settings), mode);
            let rows = notices.render(&context(&settings));
            let choices = rows.iter().find_map(|row| match row {
                Row::Buttons(items) if items.iter().any(|(key, _)| *key == id) => Some(items),
                _ => None,
            }).unwrap();
            assert_eq!(choices.len(), PREVIEW_CHOICES.len());
            for (key, label) in choices {
                assert_eq!(label.starts_with("✓ "), *key == id);
            }
        }
        notices.handle(&context(&settings), Action::Click(LIST));
        assert!(notices.handle(&context(&settings), Action::Click(PREVIEW_CHOICES[1].0)).is_empty());
    }

    #[test]
    fn dismiss_all_only_affects_the_selected_group_and_search_at_click_time() {
        let settings = json!({"notifications":true,"notice_connected":true,"messages":true,"history":true});
        let ctx = context(&settings);
        let mut notices = Notifications::default();
        notices.access = Access::Allowed;
        notices.policy = Policy::read(&ctx);
        let first = add(&mut notices, "one.app", "Matching", 1);
        let other = add(&mut notices, "two.app", "Matching", 2);
        let miss = add(&mut notices, "one.app", "Different", 3);
        let unread = add(&mut notices, "one.app", "Matching", 4);
        notices.group = Some("one.app".into());
        notices.search = "match".into();
        let action = dismiss_button(&notices, &ctx).unwrap();
        let later = add(&mut notices, "one.app", "Matching", 5);
        notices.inbox.changed = false;
        notices.opening = Some(unread);
        let effects = notices.handle(&ctx, action.clone());
        assert!(matches!(effects.as_slice(), [Effect::Refresh]));
        assert!(notices.opening.is_none());
        for id in [first, unread] {
            assert!(notices.inbox.by_id(id).is_none());
        }
        for id in [other, miss, later] {
            assert!(notices.inbox.by_id(id).unwrap().unread);
        }
        assert!(notices.handle(&ctx, action).is_empty());
        assert_eq!(notices.filtered(&ctx)[0].id, later);
        assert_eq!(notices.inbox.snapshot().len(), 5);
        assert!(!notices.inbox.changed);
    }

    #[test]
    fn dismiss_all_includes_collapsed_entries_and_preserves_excluded_items() {
        let settings = json!({"notifications":true,"notice_connected":true,"messages":true,
            "notice_rules":{"two.app":{"mute":"quiet"}}});
        let ctx = context(&settings);
        let mut notices = Notifications::default();
        notices.access = Access::Allowed;
        notices.policy = Policy::read(&ctx);
        for n in 1..=30 {
            add(&mut notices, "one.app", "Meeting", n);
        }
        let excluded = add(&mut notices, "two.app", "Quiet", 31);
        let seen = add(&mut notices, "two.app", "Meeting", 32);
        notices.inbox.mark(seen);
        notices.filter = Filter::Unread;
        let action = dismiss_button(&notices, &ctx).unwrap();
        notices.handle(&ctx, action);
        assert!(dismiss_button(&notices, &ctx).is_none());
        assert_eq!(notices.inbox.unread(), 0);
        notices.filter = Filter::All;
        assert_eq!(notices.filtered(&ctx).len(), 1);
        assert_eq!(notices.filtered(&ctx)[0].id, seen);
        let action = dismiss_button(&notices, &ctx).unwrap();
        notices.handle(&ctx, action);
        assert!(notices.filtered(&ctx).is_empty());
        notices.filter = Filter::Muted;
        assert_eq!(notices.filtered(&ctx)[0].id, excluded);
    }

    #[test]
    fn an_old_banner_can_neither_open_nor_dismiss_the_newest_message() {
        let settings = json!({"notifications":true,"notice_connected":true});
        let mut ctx = context(&settings);
        ctx.page = None;
        let mut notices = Notifications::default();
        notices.access = Access::Allowed;
        notices.policy = Policy::read(&ctx);
        let first = add(&mut notices, "one.app", "First", 1);
        let current = add(&mut notices, "one.app", "Second", 2);
        let open = crate::island::api::BannerAction::Open;
        assert!(notices.handle_banner(&ctx, first.into(), open).is_empty());
        assert!(notices.clients.is_none());
        notices.dismiss_banner(first);
        assert_eq!(notices.inbox.unread(), 2);
        let effects = notices.handle_banner(&ctx, current.into(), open);
        assert!(matches!(effects.as_slice(), [Effect::Open(Page::Notifications)]));
        assert!(notices.filter == Filter::Unread);
        assert_eq!(notices.inbox.unread(), 2);
        assert!(notices.inbox.preview().is_none());
        assert!(notices.inbox.by_id(first).unwrap().unread);
        assert!(notices.clients.is_none());
    }
}
