//! Controls carry the ID of the exact row or request, never its visible
//! position. A response from an old editor cannot target the next card.
use super::super::api::{Action, Context, Effect, InputKind, Page, Row};
use super::approvals::{Decision, Kind};
use super::hooks::HookStatus;
use super::model::{short, Phase, Source, ALL};
use super::{account_setting, pref, quota, Agents};
use crate::ai_usage;
use crate::i18n::{fill, t};
use serde_json::json;
use std::time::{Duration, Instant};

const ACCESS: u32 = 1;
const APPROVALS: u32 = 2;
const QUOTAS: u32 = 3;
const SOURCES: u32 = 4;
const REFRESH: u32 = 5;
const UNDO: u32 = 6;
const SHOW_ALL: u32 = 7;
const WAIT_ALERTS: u32 = 8;
const DONE_ALERTS: u32 = 9;
const SOUNDS: u32 = 10;
const TITLES: u32 = 11;
const SORT: u32 = 12;
const GROUP: u32 = 13;
const QUOTA_BACK: u32 = 14;
const RETRY: u32 = 15;
const CLEAR_SEEN: u32 = 16;
const SOURCE: u32 = 100;
const USAGE: u32 = 200;
const SITE: u32 = 300;
const CONNECT: u32 = 400;
const REGION: u32 = 500;
const KEY: u32 = 600;
const CHECK: u32 = 700;
const DISCONNECT: u32 = 800;
const INSTALL: u32 = 900;
const REMOVE: u32 = 1000;
const HOST: u32 = 1100;
const MASK: u32 = 0x00ff_ffff;
const JUMP: u32 = 0x0100_0000;
const SEEN: u32 = 0x0200_0000;
const ARCHIVE: u32 = 0x0300_0000;
pub(super) const ALLOW: u32 = 0x1000_0000;
pub(super) const DENY: u32 = 0x1100_0000;
pub(super) const RETURN: u32 = 0x1200_0000;
const ANSWER: u32 = 0x1300_0000;
const OPTION: u32 = 0x2000_0000;
const CUSTOM: u32 = 0x4000_0000;
const LIMIT: u32 = 0x4400_0000;

fn access() -> Vec<Row> {
    vec![
        Row::text(t("Enable local AI sessions to see activity here. Reading sessions and receiving approvals are separate permissions.")),
        Row::buttons([(ACCESS, t("Features and access"))]),
    ]
}

fn toast(message: &str) -> Vec<Effect> {
    vec![Effect::Toast(t(message).to_owned())]
}

fn set(name: &str, on: bool) -> Vec<Effect> {
    vec![Effect::Set(name.to_owned(), json!(on)), Effect::Refresh]
}

fn due(seconds: i64) -> String {
    if seconds <= 0 {
        return t("Now").to_owned();
    }
    fill("{} ago", &ai_usage::span(seconds))
}

fn card_detail(row: &super::model::Session) -> String {
    let mut detail = vec![row.phase.label().to_owned()];
    if !row.tool.is_empty() {
        detail.push(row.tool.clone());
    }
    if !row.project.is_empty() && row.project != row.title() {
        detail.push(row.project.clone());
    }
    if !row.model.is_empty() {
        detail.push(row.model.clone());
    }
    detail.push(due(ai_usage::now().saturating_sub(row.updated)));
    detail.join(" · ")
}

fn wrap(rows: &mut Vec<Row>, text: &str) {
    // Deliberately keep full request input visible, including the final
    // argument, when the source supplies a long, unbroken command line.
    let mut part = String::new();
    let mut width = 0;
    for c in text.chars() {
        let w = if c.is_ascii() { 1 } else { 2 };
        if width + w > 52 || c == '\n' {
            rows.push(Row::text(std::mem::take(&mut part)));
            width = 0;
        }
        if c != '\n' {
            part.push(c);
            width += w;
        }
    }
    if !part.is_empty() {
        rows.push(Row::text(part));
    }
}

/// 单个路径或命令放到独立的原生文本区。多参数保持完整 JSON，包括最后一个参数。
fn request_input(details: &str) -> Row {
    let fields = serde_json::from_str::<serde_json::Value>(details).ok();
    let simple = fields
        .as_ref()
        .and_then(|v| v.as_object())
        .filter(|m| m.len() == 1)
        .and_then(|m| m.iter().next())
        .and_then(|(key, value)| {
            let caption = match key.as_str() {
                "file_path" | "path" => "File path",
                "command" => "Command",
                _ => return None,
            };
            let text = value.as_str()?;
            if text.trim().is_empty() || text.chars().any(char::is_control) {
                return None;
            }
            Some((caption, text))
        });
    let (caption, text) = simple.unwrap_or(("Request details", details));
    Row::Verbatim {
        caption: t(caption).to_owned(),
        text: text
            .chars()
            .map(|c| match c {
                '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => format!("\\u{:04x}", c as u32),
                _ => c.to_string(),
            })
            .collect(),
    }
}

impl Agents {
    pub(super) fn back_inside(&mut self, ctx: &Context<'_>, page: Page) -> Option<Vec<Effect>> {
        if !ctx.on("agents") {
            return None;
        }
        match page {
            // Escape closes the view, not the tool's outstanding request.
            Page::Approvals if self.queue.active().is_some() => {
                self.keys = false;
                self.queue.visible(false, Instant::now());
                Some(vec![Effect::Close])
            }
            Page::Agents if self.show_sources && self.notice.is_none() => {
                Some(self.perform(ctx, page, Action::Click(SOURCES)))
            }
            Page::Quotas if self.selected_quota.is_some() => {
                Some(self.perform(ctx, page, Action::Click(QUOTA_BACK)))
            }
            _ => None,
        }
    }

    pub(super) fn rows_for(&self, ctx: &Context<'_>, page: Page) -> Vec<Row> {
        if !ctx.on("agents") {
            let mut rows = access();
            if !ctx.enabled {
                return rows;
            }
            rows.push(Row::heading(t("Remove local connections")));
            for source in [Source::Claude, Source::Codex] {
                rows.push(Row::item(
                    REMOVE + source as u32,
                    source.name(),
                    t("Remove hooks"),
                ));
            }
            // The preference file may have been reset independently of the
            // protected account files. Removal must never require signing in.
            for source in ALL.into_iter().filter(|s| quota::remote(*s)) {
                let label = if ctx.on(&account_setting(source)) {
                    "Disconnect"
                } else {
                    "Remove saved key if present"
                };
                rows.push(Row::item(DISCONNECT + source as u32, source.name(), t(label)));
            }
            return rows;
        }
        match page {
            Page::Approvals => self.approval_rows(ctx),
            Page::Quotas => self.usage_rows(ctx),
            Page::Agents if self.show_sources && self.notice.is_none() => self.source_rows(ctx),
            Page::Agents => self.session_rows(ctx),
            _ => Vec::new(),
        }
    }

    fn session_rows(&self, ctx: &Context<'_>) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some((id, _, _)) = self.notice {
            if let Some(item) = self.tracker.row(id) {
                rows.push(Row::heading(item.row.phase.label()));
                rows.push(Row::item(
                    JUMP | id,
                    format!("{} · {}", item.row.key.source.name(), item.row.title()),
                    card_detail(&item.row),
                ));
                rows.push(Row::buttons([
                    (SEEN | id, t("Mark seen")),
                    (SHOW_ALL, t("All sessions")),
                ]));
                return rows;
            }
        }
        rows.push(Row::buttons([
            (APPROVALS, t("Approvals")),
            (QUOTAS, t("Usage")),
            (SOURCES, t("Sources")),
        ]));
        if let Some(card) = self.queue.active() {
            rows.push(Row::item(
                APPROVALS,
                format!("{} · {}", card.signal.key.source.name(), t("Approval needed")),
                fill("{} requests waiting", &self.queue.pending.len().to_string()),
            ));
        }
        if self.tracker.undo.is_some() {
            rows.push(Row::buttons([(UNDO, t("Undo archive"))]));
        }
        let mut items: Vec<_> = self.tracker.visible().collect();
        let sort = ctx.settings["agent_sort"].as_u64().unwrap_or(0) % 3;
        let group = ctx.settings["agent_group"].as_u64().unwrap_or(0) % 3;
        let grouping = |row: &super::model::Session| match group {
            1 => row.key.source.name().to_owned(),
            2 if !row.project.is_empty() => row.project.clone(),
            2 => t("Other projects").to_owned(),
            _ => String::new(),
        };
        items.sort_by_cached_key(|item| {
            (
                grouping(&item.row),
                if sort == 1 { item.row.phase.rank() } else { 0 },
                if sort == 2 {
                    item.id as i64
                } else {
                    item.row.updated.saturating_neg()
                },
            )
        });
        if items.is_empty() {
            let message = if self.selected.is_empty() {
                "Choose a session source"
            } else if self.worker.as_ref().is_some_and(|w| w.scanning) && self.snapshot.found.is_empty() {
                "Reading local sessions…"
            } else {
                "No sessions in the last two hours"
            };
            rows.push(Row::text(t(message)));
            rows.push(Row::buttons([(REFRESH, t("Refresh"))]));
            return rows;
        }
        rows.push(Row::buttons([
            (
                SORT,
                t(["Recent first", "Status first", "First seen"][sort as usize]),
            ),
            (GROUP, t(["No grouping", "By tool", "By project"][group as usize])),
            (REFRESH, t("Refresh")),
        ]));
        let mut current = String::new();
        for item in items {
            let session = &item.row;
            let group = grouping(session);
            if current != group {
                current = group;
                rows.push(Row::heading(current.clone()));
            }
            let unseen =
                self.tracker.unseen(session) && (session.phase.attention() || session.phase == Phase::Done);
            let dot = if unseen { "• " } else { "" };
            rows.push(Row::item(
                JUMP | item.id,
                format!("{dot}{} · {}", session.key.source.name(), session.title()),
                card_detail(session),
            ));
            let mut actions = vec![(JUMP | item.id, t("Return to app"))];
            if unseen {
                actions.push((SEEN | item.id, t("Mark seen")));
            }
            actions.push((ARCHIVE | item.id, t("Archive")));
            rows.push(Row::buttons(actions));
        }
        rows.push(Row::buttons([(CLEAR_SEEN, t("Mark all seen"))]));
        rows
    }

    fn source_rows(&self, ctx: &Context<'_>) -> Vec<Row> {
        let mut rows = vec![
            Row::buttons([
                (SOURCES, t("All sessions")),
                (APPROVALS, t("Approvals")),
                (QUOTAS, t("Usage")),
            ]),
            Row::heading(t("Session alerts")),
            Row::toggle(
                WAIT_ALERTS,
                t("Waiting for your input"),
                pref(ctx, "agent_wait_alerts"),
            ),
            Row::toggle(
                DONE_ALERTS,
                t("Task completion and failure"),
                pref(ctx, "agent_done_alerts"),
            ),
            Row::toggle(SOUNDS, t("Alert sound"), pref(ctx, "agent_sound")),
            Row::toggle(
                TITLES,
                t("Show session titles in the menu bar"),
                pref(ctx, "agent_titles"),
            ),
            Row::heading(t("AI sources")),
            Row::text(t(
                "Only selected sources are read. Account connections and approval hooks are optional.",
            )),
        ];
        for source in ALL {
            let enabled = source.enabled(ctx);
            rows.push(Row::toggle(SOURCE + source as u32, source.name(), enabled));
            let label = if enabled && self.snapshot.errors.contains(&source) {
                t("Source is busy or its data format has changed")
            } else {
                source.capabilities()
            };
            rows.push(Row::text(label));
        }
        rows
    }

    fn approval_rows(&self, ctx: &Context<'_>) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some(request) = self.queue.active() {
            let source = request.signal.key.source;
            let token = request.token;
            let session = self.tracker.by_key(&request.signal.key);
            let title = session.map(|s| s.row.title()).unwrap_or_else(|| t("Session"));
            rows.push(Row::heading(format!("{} · {title}", source.name())));
            let seconds = request
                .expires
                .saturating_duration_since(Instant::now())
                .as_secs();
            rows.push(Row::text(format!(
                "{} · {} · {}",
                request.signal.tool,
                fill("Returns to the app in {} s", &seconds.to_string()),
                fill("{} requests waiting", &self.queue.pending.len().to_string())
            )));
            if request.submitted {
                rows.push(Row::text(t("Waiting for confirmation…")));
                return rows;
            }
            match &request.kind {
                Kind::Permission { details } => {
                    rows.push(request_input(details));
                    rows.push(Row::buttons([
                        (RETURN | token, t("Use app")),
                        (DENY | token, t("Deny")),
                        (ALLOW | token, t("Allow once")),
                    ]));
                    if ctx.on("approval_keys") {
                        rows.push(Row::text(t(
                            "On this page, use Ctrl+Shift+Y to allow, N to deny or T to return to the app.",
                        )));
                    }
                }
                Kind::Questions(questions) => {
                    if ctx.on("approval_keys") {
                        rows.push(Row::text(t("Ctrl+Shift+T returns the question to the app.")));
                    }
                    for (i, question) in questions.iter().enumerate() {
                        wrap(&mut rows, &question.text);
                        if question.multiple {
                            rows.push(Row::text(t("Choose any that apply")));
                        }
                        let answers = request.answers.get(&i);
                        for (j, (label, detail)) in question.options.iter().enumerate() {
                            let id = (OPTION + ((i * 8 + j) as u32) * (1 << 24)) | token;
                            let checked = answers.is_some_and(|v| v.contains(label));
                            rows.push(Row::item(
                                id,
                                format!("{} {label}", if checked { "✓" } else { "○" }),
                                detail,
                            ));
                        }
                        let custom = (CUSTOM + (i as u32) * (1 << 24)) | token;
                        let answer = answers.map(|v| v.join(", ")).unwrap_or_default();
                        rows.push(Row::item(custom, t("Write an answer"), short(&answer, 100)));
                    }
                    rows.push(Row::buttons([
                        (RETURN | token, t("Use app")),
                        (ANSWER | token, t("Submit answers")),
                    ]));
                }
            }
            return rows;
        }
        if !ctx.on("approvals") {
            rows.push(Row::text(t(
                "Enable approval connections first. Removing a hook is always available.",
            )));
            rows.push(Row::buttons([(ACCESS, t("Features and access"))]));
        } else {
            rows.push(Row::text(t("No requests awaiting approval")));
            rows.push(Row::text(t(
                "Only live tool requests can be approved. A waiting session can always be opened in its app.",
            )));
        }
        if self.pipe_error {
            rows.push(Row::text(t(
                "Approval connection unavailable. Use the original tool.",
            )));
            rows.push(Row::buttons([(RETRY, t("Retry"))]));
        }
        for source in [Source::Codex, Source::Claude] {
            rows.push(Row::heading(source.name()));
            let enabled = source.enabled(ctx) && ctx.on("approvals");
            let status = self.snapshot.hooks.get(&source);
            if self.configuring.contains(&source) {
                rows.push(Row::text(t("Updating hooks…")));
                continue;
            }
            if enabled {
                rows.push(Row::text(t(match status {
                    Some(HookStatus::Installed) if source == Source::Codex => {
                        "Hooks installed. Review them in /hooks. Cloud sessions may not deliver requests."
                    }
                    Some(HookStatus::Installed) => "Hooks installed. Restart Claude Code to activate them.",
                    Some(HookStatus::Outdated) => "Hook settings need repair",
                    Some(HookStatus::Unreadable) => "Cannot read the tool profile",
                    _ => "Approval hooks have not been installed",
                })));
                rows.push(Row::buttons([
                    (INSTALL + source as u32, t("Install or repair")),
                    (REMOVE + source as u32, t("Remove hooks")),
                ]));
            } else {
                rows.push(Row::buttons([(REMOVE + source as u32, t("Remove hooks"))]));
            }
        }
        rows.push(Row::text(t(
            "Closing the panel leaves requests pending. After 120 seconds the original tool takes over.",
        )));
        rows
    }

    fn usage_rows(&self, ctx: &Context<'_>) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut gauges = Vec::new();
        let summary = if ctx.on("ai_usage") {
            ai_usage::summary()
        } else {
            None
        };
        let now = ai_usage::now();
        if self.selected_quota.is_some() {
            rows.push(Row::buttons([(QUOTA_BACK, t("All sources"))]));
        } else {
            rows.push(Row::buttons([(SOURCES, t("Sources")), (REFRESH, t("Refresh"))]));
        }
        for source in ALL.into_iter().filter(|s| s.quotas()) {
            if self.selected_quota.is_some_and(|selected| selected != source) {
                continue;
            }
            let connected = ctx.on(&account_setting(source));
            if !source.enabled(ctx) && !connected {
                continue;
            }
            let account = self.accounts.get(&source);
            let cached = account.and_then(|s| s.balance.as_ref());
            let mut values = quota::local(
                source,
                summary.as_deref(),
                self.snapshot.local_limits.as_ref(),
                now,
            );
            if let Some(data) = cached.filter(|_| source.enabled(ctx)) {
                values.extend(
                    data.limits
                        .iter()
                        .filter(|limit| limit.reset == 0 || limit.reset > now)
                        .cloned(),
                );
            }
            if self.selected_quota.is_none() && source.enabled(ctx) {
                let limiting = values
                    .iter()
                    .filter_map(|item| item.remaining.map(|v| (item, v)))
                    .filter(|(_, v)| (0.0..=1.0).contains(v))
                    .min_by(|a, b| a.1.total_cmp(&b.1));
                if let Some((item, remaining)) = limiting {
                    gauges.push(super::super::api::Quota {
                        id: USAGE + source as u32,
                        source: source.name().to_owned(),
                        period: t(&item.label).to_owned(),
                        remaining,
                    });
                }
            }
            if self.selected_quota.is_none() {
                let detail = if !source.enabled(ctx) {
                    t("Source disabled")
                } else if account.is_some_and(|a| a.job.is_some()) {
                    t("Checking usage…")
                } else if let Some(error) = account.and_then(|a| a.error) {
                    t(error)
                } else if values.is_empty() && quota::remote(source) && !connected {
                    t("Connect an account to view usage")
                } else if values.is_empty() {
                    t("No usage data. View details in the app.")
                } else {
                    t("Usage details")
                };
                rows.push(Row::item(USAGE + source as u32, source.name(), detail));
            } else {
                rows.push(Row::heading(source.name()));
                if let Some(data) = cached {
                    rows.push(Row::text(format!(
                        "{} · {}",
                        data.host,
                        due(now.saturating_sub(data.as_of))
                    )));
                }
                if let Some(error) = account.and_then(|a| a.error) {
                    rows.push(Row::text(t(error)));
                }
                if values.is_empty() && !quota::remote(source) {
                    rows.push(Row::text(t(match source {
                        Source::WorkBuddy => {
                            "Check credits in WorkBuddy. Local sessions are independent of sign-in."
                        }
                        Source::Claude if !ctx.on("ai_usage") => {
                            "Turn on AI usage in the WinDock menu bar for local statistics."
                        }
                        _ => "No usage data. View details in the app.",
                    })));
                }
            }
            for value in values {
                let reset = if value.reset > now {
                    format!(" · {}", fill("Resets in {}", &ai_usage::span(value.reset - now)))
                } else {
                    String::new()
                };
                let label = t(&value.label);
                if let Some(remaining) = value.remaining {
                    let amount = format!("{:.0}%", remaining * 100.0);
                    rows.push(Row::progress(
                        format!("{label} · {}{reset}", fill("{} left", &amount)),
                        remaining,
                    ));
                }
                if !value.amount.is_empty() {
                    rows.push(Row::text(format!("{label} · {}", t(&value.amount))));
                }
            }
            if self.selected_quota.is_some() {
                if source.enabled(ctx) && quota::account_link(source).is_some() {
                    rows.push(Row::buttons([(SITE + source as u32, t("Open usage page"))]));
                }
                if quota::remote(source) && !account.is_some_and(|a| a.job.is_some()) {
                    rows.push(Row::text(t(
                        "A key you supply is checked over HTTPS and protected by Windows for this user.",
                    )));
                    if source.enabled(ctx) {
                        if source == Source::Relay {
                            rows.push(Row::buttons([(
                                HOST + source as u32,
                                t("Connect New API server"),
                            )]));
                        } else {
                            rows.push(Row::buttons(quota::hosts(source).iter().enumerate().map(
                                |(i, host)| {
                                    let code = if i == 0 { CONNECT } else { REGION };
                                    (code + source as u32, host.to_string())
                                },
                            )));
                        }
                    }
                    if connected && source.enabled(ctx) {
                        rows.push(Row::buttons([
                            (CHECK + source as u32, t("Refresh")),
                            (DISCONNECT + source as u32, t("Disconnect")),
                        ]));
                    } else {
                        let label = if connected {
                            "Disconnect"
                        } else {
                            "Remove saved key if present"
                        };
                        rows.push(Row::buttons([(DISCONNECT + source as u32, t(label))]));
                    }
                } else if account.is_some_and(|a| a.job.is_some()) {
                    rows.push(Row::text(t("Checking usage…")));
                }
            }
        }
        if !gauges.is_empty() {
            rows.insert(1, Row::Quotas(gauges));
            rows.insert(1, Row::heading(t("Lowest remaining quota per source")));
        }
        if !ALL.into_iter().any(|s| s.quotas() && s.enabled(ctx)) {
            rows.push(Row::text(t("Choose a usage source")));
        }
        rows
    }

    fn respond(&mut self, ctx: &Context<'_>, action: Action) -> Vec<Effect> {
        let id = match &action {
            Action::Click(v) | Action::Confirmed(v) | Action::Edited(v, _) => *v,
            _ => return Vec::new(),
        };
        let now = Instant::now();
        let token = id & MASK;
        let verb = id & !MASK;
        if !ctx.on("approvals")
            || ctx.quiet
            || !ctx.visible
            || ctx.page != Some(Page::Approvals)
            || (ctx.typing && !matches!(action, Action::Edited(_, _)))
        {
            return Vec::new();
        }
        let Some(card) = self.queue.pending.front_mut() else {
            return Vec::new();
        };
        if card.token != token || !card.armed(now) || !card.signal.key.source.enabled(ctx) {
            return Vec::new();
        }
        if (OPTION..CUSTOM).contains(&verb) && matches!(action, Action::Click(_)) {
            let option = ((verb - OPTION) >> 24) as usize;
            card.select(option / 8, option % 8);
            return vec![Effect::Refresh];
        }
        if (CUSTOM..LIMIT).contains(&verb) {
            let index = ((verb - CUSTOM) >> 24) as usize;
            let Kind::Questions(questions) = &card.kind else {
                return Vec::new();
            };
            let Some(question) = questions.get(index) else {
                return Vec::new();
            };
            match action {
                Action::Click(_) => {
                    return vec![Effect::Edit(
                        id,
                        question.text.clone(),
                        String::new(),
                        InputKind::Multiline,
                    )]
                }
                Action::Edited(_, value) if !value.trim().is_empty() && value.len() <= 4096 => {
                    card.answers.insert(index, vec![value.trim().to_owned()]);
                    return vec![Effect::Refresh];
                }
                _ => return Vec::new(),
            }
        }
        let decision = match (verb, action) {
            (ALLOW, Action::Click(_)) => {
                let Kind::Permission { details } = &card.kind else {
                    return Vec::new();
                };
                // For long tool inputs the small surface may be scrolled or
                // clipped. Require review of the full action before approval.
                if details.chars().count() > 52 {
                    return vec![Effect::Confirm(
                        id,
                        format!(
                            "{} · {}\n\n{}\n\n{}",
                            card.signal.key.source.name(),
                            card.signal.tool,
                            details,
                            t("Allow this request once?")
                        ),
                    )];
                }
                Decision::Allow
            }
            (ALLOW, Action::Confirmed(_)) => Decision::Allow,
            (DENY, Action::Click(_)) => Decision::Deny,
            (RETURN, Action::Click(_)) => Decision::Return,
            (ANSWER, Action::Click(_)) => {
                let Some(answer) = card.answer() else {
                    return toast("Answer every question first");
                };
                answer
            }
            _ => return Vec::new(),
        };
        let target = if decision == Decision::Return {
            self.tracker.by_key(&card.signal.key).map(|item| item.row.clone())
        } else {
            None
        };
        if !self.queue.decide(token, decision, now) {
            return toast("The request is no longer active");
        }
        if let Some(row) = target {
            return self.jump(row);
        }
        vec![Effect::Refresh]
    }

    fn account_job(&mut self, source: Source, task: quota::Task) -> Vec<Effect> {
        let state = self.accounts.entry(source).or_default();
        if state.job.is_some() {
            return Vec::new();
        }
        state.job = self
            .worker
            .as_ref()
            .and_then(|worker| worker.account(source, task));
        if state.job.is_some() {
            state.next = Some(Instant::now() + Duration::from_secs(300));
            vec![Effect::Refresh]
        } else {
            toast("Usage service unavailable")
        }
    }

    fn provider_action(&mut self, ctx: &Context<'_>, page: Page, id: u32, action: Action) -> Vec<Effect> {
        let Some(source) = ALL.get((id % 100) as usize).copied() else {
            return Vec::new();
        };
        let verb = id - source as u32;
        if page == Page::Agents && verb == SOURCE {
            return match action {
                Action::Click(_) if source.enabled(ctx) => set(&source.setting(), false),
                Action::Click(_) => vec![Effect::Confirm(
                    id,
                    fill("Enable {} as a local AI source?", source.name()),
                )],
                Action::Confirmed(_) => set(&source.setting(), true),
                _ => Vec::new(),
            };
        }
        if (page == Page::Approvals || !ctx.on("agents"))
            && source.approvals()
            && matches!(verb, INSTALL | REMOVE)
        {
            let install = verb == INSTALL;
            if install && (!ctx.on("approvals") || !source.enabled(ctx)) {
                return Vec::new();
            }
            if self.configuring.contains(&source) {
                return Vec::new();
            }
            if matches!(action, Action::Click(_)) {
                self.hook_prompt = Some((source, install));
                let path = if source == Source::Claude {
                    "Claude Code · settings.json"
                } else {
                    "Codex · hooks.json"
                };
                let detail = if install {
                    "Add WinDock hooks to this profile? Session events and approval requests will be sent only to this computer. Review and trust the hooks in the tool."
                } else {
                    "Remove only WinDock hooks from this profile?"
                };
                return vec![Effect::Confirm(id, format!("{path}\n\n{}", t(detail)))];
            }
            if matches!(action, Action::Confirmed(_)) && self.hook_prompt.take() == Some((source, install)) {
                if self.worker.is_none() {
                    self.worker = super::Background::start(ctx.host);
                }
                if self.worker.as_ref().is_some_and(|w| w.configure(source, install)) {
                    self.configuring.insert(source);
                    return vec![Effect::Refresh];
                }
                return toast("Could not update hooks. Check the profile and file permissions.");
            }
            return Vec::new();
        }
        if verb == DISCONNECT
            && quota::remote(source)
            && (!ctx.on("agents") || self.selected_quota == Some(source))
        {
            return match action {
                Action::Click(_) => {
                    self.draft_host = Some((source, String::new()));
                    vec![Effect::Confirm(
                        id,
                        fill("Remove the saved {} key from this computer?", source.name()),
                    )]
                }
                Action::Confirmed(_) if self.draft_host.take() == Some((source, String::new())) => {
                    if self.worker.is_none() {
                        self.worker = super::Background::start(ctx.host);
                    }
                    self.account_job(source, quota::Task::Disconnect)
                }
                _ => Vec::new(),
            };
        }
        if page != Page::Quotas || !source.quotas() {
            return Vec::new();
        }
        if verb == USAGE && matches!(action, Action::Click(_)) {
            self.selected_quota = Some(source);
            return vec![Effect::PushScroll, Effect::Refresh];
        }
        if self.selected_quota != Some(source) {
            return Vec::new();
        }
        if !source.enabled(ctx) {
            return Vec::new();
        }
        match (verb, action) {
            (SITE, Action::Click(_)) => {
                if !self.busy_jump {
                    self.busy_jump = self.worker.as_ref().is_some_and(|w| w.website(source));
                }
                Vec::new()
            }
            (HOST, Action::Click(_)) if source == Source::Relay => vec![Effect::Edit(
                id,
                t("New API hostname over HTTPS").into(),
                String::new(),
                InputKind::Line,
            )],
            (HOST, Action::Edited(_, value)) if source == Source::Relay => {
                let host = value
                    .trim()
                    .trim_start_matches("https://")
                    .trim_end_matches('/')
                    .to_ascii_lowercase();
                if !quota::valid_host(source, &host) {
                    return toast("Enter a valid HTTPS hostname without a path");
                }
                self.draft_host = Some((source, host.clone()));
                vec![Effect::Confirm(
                    CONNECT + source as u32,
                    fill("Send a usage key only to {} and save it on this device?", &host),
                )]
            }
            (CONNECT | REGION, Action::Click(_)) => {
                let Some(host) = quota::hosts(source).get(usize::from(verb == REGION)) else {
                    return Vec::new();
                };
                self.draft_host = Some((source, host.to_string()));
                vec![Effect::Confirm(
                    id,
                    fill("Send a usage key only to {} and save it on this device?", host),
                )]
            }
            (CONNECT | REGION, Action::Confirmed(_)) => {
                let Some((selected, host)) = &self.draft_host else {
                    return Vec::new();
                };
                if *selected != source {
                    return Vec::new();
                }
                vec![Effect::Edit(
                    KEY + source as u32,
                    fill("API key for {}", host),
                    String::new(),
                    InputKind::Secret,
                )]
            }
            (KEY, Action::Edited(_, key)) => {
                let Some((selected, host)) = self.draft_host.take() else {
                    return Vec::new();
                };
                if selected != source {
                    return Vec::new();
                }
                self.account_job(source, quota::Task::Connect { host, key })
            }
            (CHECK, Action::Click(_)) if quota::remote(source) && ctx.on(&account_setting(source)) => {
                self.account_job(source, quota::Task::Refresh)
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn perform(&mut self, ctx: &Context<'_>, page: Page, action: Action) -> Vec<Effect> {
        let id = match &action {
            Action::Click(id) | Action::Confirmed(id) | Action::Edited(id, _) => *id,
            _ => return Vec::new(),
        };
        if id == ACCESS && matches!(action, Action::Click(_)) {
            return vec![Effect::Open(Page::Permissions)];
        }
        if !ctx.enabled {
            return Vec::new();
        }
        if !ctx.on("agents") {
            if matches!(id / 100 * 100, REMOVE | DISCONNECT) {
                return self.provider_action(ctx, page, id, action);
            }
            return Vec::new();
        }
        if page == Page::Approvals && id >= ALLOW {
            return self.respond(ctx, action);
        }
        if (SOURCE..HOST + 100).contains(&id) {
            return self.provider_action(ctx, page, id, action);
        }
        if !matches!(action, Action::Click(_)) {
            return Vec::new();
        }
        match id {
            APPROVALS => return vec![Effect::Open(Page::Approvals)],
            QUOTAS => {
                self.selected_quota = None;
                return vec![Effect::Open(Page::Quotas)];
            }
            SOURCES if page == Page::Quotas => {
                self.show_sources = true;
                return vec![Effect::Open(Page::Agents)];
            }
            SOURCES => {
                self.show_sources = !self.show_sources;
                return vec![
                    if self.show_sources {
                        Effect::PushScroll
                    } else {
                        Effect::PopScroll
                    },
                    Effect::Refresh,
                ];
            }
            REFRESH => self.scan_requested = true,
            UNDO => self.tracker.undo(Instant::now()),
            SHOW_ALL => {
                self.notice = None;
                self.show_sources = false;
            }
            WAIT_ALERTS => return set("agent_wait_alerts", !pref(ctx, "agent_wait_alerts")),
            DONE_ALERTS => return set("agent_done_alerts", !pref(ctx, "agent_done_alerts")),
            SOUNDS => return set("agent_sound", !pref(ctx, "agent_sound")),
            TITLES => return set("agent_titles", !pref(ctx, "agent_titles")),
            SORT | GROUP => {
                let key = if id == SORT { "agent_sort" } else { "agent_group" };
                return vec![
                    Effect::Set(
                        key.to_owned(),
                        json!((ctx.settings[key].as_u64().unwrap_or(0) % 3 + 1) % 3),
                    ),
                    Effect::Refresh,
                ];
            }
            QUOTA_BACK => {
                self.selected_quota = None;
                self.draft_host = None;
                return vec![Effect::PopScroll, Effect::Refresh];
            }
            RETRY => {
                self.pipe_error = false;
                self.scan_requested = true;
            }
            CLEAR_SEEN => {
                let ids: Vec<_> = self.tracker.visible().map(|i| i.id).collect();
                for id in ids {
                    self.tracker.mark_seen(id);
                }
            }
            _ if page == Page::Agents => {
                let token = id & MASK;
                let Some(item) = self.tracker.row(token) else {
                    return Vec::new();
                };
                if !item.row.key.source.enabled(ctx) {
                    return Vec::new();
                }
                match id & !MASK {
                    JUMP => {
                        let row = item.row.clone();
                        self.tracker.mark_seen(token);
                        return self.jump(row);
                    }
                    SEEN => {
                        self.tracker.mark_seen(token);
                        self.notice = None;
                    }
                    ARCHIVE => self.tracker.archive(token, Instant::now()),
                    _ => return Vec::new(),
                }
            }
            _ => return Vec::new(),
        }
        let mut effects = vec![Effect::Refresh];
        effects.extend(self.tracker.save());
        effects
    }
}
