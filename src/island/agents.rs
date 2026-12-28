//! Native AI sessions, quotas and optional local approval hooks.
//! The frame loop owns all presentation, timing and consent state. Only
//! owned snapshots and one-shot decisions cross worker boundaries.
mod approvals;
mod database;
mod hooks;
mod jobs;
mod labels;
mod model;
mod panel;
mod pipe;
mod quota;
mod records;
mod scan;
mod targets;
mod tracker;

use super::api::{Action, Activity, Context, Effect, Module, Page, Row};
use crate::i18n::t;
use approvals::{Kind, Queue};
use hooks::HookStatus;
use jobs::{Background, ResultEvent};
use model::{Phase, Session, Source};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};
use tracker::Tracker;

pub(crate) use labels::translation;
pub(crate) use pipe::run_hook_if_requested;

#[derive(Default)]
struct AccountState {
    balance: Option<quota::Account>,
    error: Option<&'static str>,
    job: Option<jobs::AccountJob>,
    next: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct Agents {
    worker: Option<Background>,
    listener: Option<pipe::Listener>,
    pipe_error: bool,
    queue: Queue,
    tracker: Tracker,
    snapshot: scan::Snapshot,
    selected: BTreeSet<Source>,
    configuring: BTreeSet<Source>,
    hook_prompt: Option<(Source, bool)>,
    accounts: BTreeMap<Source, AccountState>,
    draft_host: Option<(Source, String)>,
    next: Option<Instant>,
    hook_check: Option<Instant>,
    scan_requested: bool,
    notice: Option<(u32, Phase, Instant)>,
    show_sources: bool,
    selected_quota: Option<Source>,
    busy_jump: bool,
    keys: bool,
    was_connected: bool,
    was_enabled: bool,
    last_sound: Option<Instant>,
}

fn pref(ctx: &Context<'_>, name: &str) -> bool {
    ctx.settings.get(name).and_then(|v| v.as_bool()).unwrap_or(true)
}

fn account_setting(source: Source) -> String {
    format!("agent_account_{}", source.slug())
}

fn alert_sound() {
    use windows::Win32::{
        System::Diagnostics::Debug::MessageBeep, UI::WindowsAndMessaging::MB_ICONINFORMATION,
    };
    // SAFETY: standard asynchronous Windows notification event, no external player.
    unsafe {
        let _ = MessageBeep(MB_ICONINFORMATION);
    }
}

impl Agents {
    fn active_notice(&self, now: Instant) -> Option<&Session> {
        let (id, phase, end) = self.notice?;
        let item = self.tracker.row(id)?;
        // A turn can resume with the same id before its reminder expires.
        (now < end && item.row.phase == phase && !item.front && self.tracker.unseen(&item.row))
            .then_some(&item.row)
    }

    fn sound(&mut self, ctx: &Context<'_>, now: Instant) {
        if !ctx.quiet
            && ctx.visible
            && pref(ctx, "agent_sound")
            && self
                .last_sound
                .is_none_or(|t| now.saturating_duration_since(t) > Duration::from_secs(2))
        {
            alert_sound();
            self.last_sound = Some(now);
        }
    }

    fn select_sources(&mut self, selected: BTreeSet<Source>) {
        if self.selected != selected {
            self.tracker.filter(&selected);
            self.accounts.retain(|source, state| {
                selected.contains(source) || state.job.as_ref().is_some_and(|job| job.removing)
            });
            self.queue
                .pending
                .retain(|card| selected.contains(&card.signal.key.source));
            self.snapshot
                .sessions
                .retain(|key, _| selected.contains(&key.source));
            if !selected.contains(&Source::Codex) {
                self.snapshot.local_limits = None;
            }
            self.snapshot.hooks.retain(|source, _| selected.contains(source));
            self.selected = selected;
            self.scan_requested = true;
        }
    }

    fn sync(&mut self, ctx: &Context<'_>, now: Instant, out: &mut Vec<Effect>) {
        self.select_sources(Source::enabled_set(ctx));
        if self.was_connected != ctx.on("approvals") {
            self.was_connected = ctx.on("approvals");
            self.scan_requested = true;
            if !self.was_connected {
                self.snapshot.hooks.clear();
            }
        }
        if self.worker.is_none() && self.next.is_none_or(|at| now >= at) {
            self.worker = Background::start(ctx.host);
            if self.worker.is_none() {
                self.next = Some(now + Duration::from_secs(30));
                out.push(Effect::Toast(t("Could not start the session reader").into()));
            }
        }
        let Some(worker) = self.worker.as_mut() else {
            return;
        };
        if !worker.scanning && (self.scan_requested || self.next.is_none_or(|next| now >= next)) {
            let check =
                self.was_connected && (self.scan_requested || self.hook_check.is_none_or(|when| now >= when));
            let request = jobs::Poll {
                selected: self.selected.clone(),
                hooks: check,
                force: self.scan_requested,
                foreground: ctx.foreground,
            };
            if worker.scan(request) {
                self.next = Some(now + Duration::from_secs(if ctx.quiet { 15 } else { 2 }));
                if check {
                    self.hook_check = Some(now + Duration::from_secs(60));
                }
                self.scan_requested = false;
            }
        }
        // A connection is created only after a successful, explicitly
        // requested check. No provider's private login file is consulted.
        if !ctx.quiet && ctx.visible && ctx.page == Some(Page::Quotas) {
            for source in self.selected.iter().copied().filter(|s| quota::remote(*s)) {
                if !ctx.on(&account_setting(source)) {
                    continue;
                }
                let state = self.accounts.entry(source).or_default();
                if state.job.is_none() && state.next.is_none_or(|at| now >= at) {
                    state.next = Some(now + Duration::from_secs(300));
                    state.job = worker.account(source, quota::Task::Refresh);
                    if state.job.is_none() {
                        state.error = Some("Usage service unavailable");
                    }
                }
            }
        }
    }

    fn completed(&mut self, ctx: &Context<'_>, now: Instant, out: &mut Vec<Effect>) {
        while let Some(event) = self
            .worker
            .as_ref()
            .and_then(|worker| worker.events.try_recv().ok())
        {
            match event {
                ResultEvent::Sessions(mut data, sources, foreground) => {
                    if let Some(worker) = &mut self.worker {
                        worker.scanning = false;
                    }
                    if self.selected != sources {
                        self.scan_requested = true;
                        continue;
                    }
                    self.tracker.refresh(
                        &data.sessions,
                        &foreground,
                        &sources,
                        now,
                        crate::ai_usage::now(),
                        ctx.visible && !ctx.quiet,
                    );
                    if data.hooks.is_empty() && self.was_connected {
                        data.hooks = std::mem::take(&mut self.snapshot.hooks);
                    }
                    let changed = data.sessions != self.snapshot.sessions
                        || data.hooks != self.snapshot.hooks
                        || data.local_limits != self.snapshot.local_limits
                        || data.errors != self.snapshot.errors;
                    self.snapshot = data;
                    if changed {
                        out.push(Effect::Refresh);
                    }
                }
                ResultEvent::Hook(source, status) => {
                    self.configuring.remove(&source);
                    self.scan_requested = true;
                    self.pipe_error = false;
                    let message = match status {
                        Some(HookStatus::Installed) => {
                            self.snapshot.hooks.insert(source, HookStatus::Installed);
                            if source == Source::Codex {
                                "Restart Codex and review the new hooks with /hooks"
                            } else {
                                "Restart Claude Code to use the new hooks"
                            }
                        }
                        Some(HookStatus::Missing) => {
                            self.snapshot.hooks.remove(&source);
                            self.queue.pending.retain(|r| r.signal.key.source != source);
                            "WinDock hooks removed. Restart the tool."
                        }
                        _ => "Could not update hooks. Check the profile and file permissions.",
                    };
                    out.push(Effect::Toast(t(message).into()));
                    out.push(Effect::Refresh);
                }
                ResultEvent::Activated(ok) => {
                    self.busy_jump = false;
                    if !ok {
                        out.push(Effect::Toast(t("Could not identify the session window").into()));
                    }
                }
                ResultEvent::Account(source, ticket, result) => {
                    let Some(state) = self.accounts.get_mut(&source) else {
                        continue;
                    };
                    if !state
                        .job
                        .as_ref()
                        .is_some_and(|job| job.accepts(&ticket, source.enabled(ctx)))
                    {
                        continue;
                    }
                    state.job = None;
                    state.next = Some(now + Duration::from_secs(300));
                    state.error = match result {
                        Ok(quota::Reply::Verified(verified)) => {
                            state.job = self
                                .worker
                                .as_ref()
                                .and_then(|worker| worker.account(source, quota::Task::Commit(verified)));
                            state.job.is_none().then_some("Usage service unavailable")
                        }
                        Ok(quota::Reply::Saved(data)) => {
                            state.balance = Some(data);
                            if !ctx.on(&account_setting(source)) {
                                out.push(Effect::Set(account_setting(source), json!(true)));
                            }
                            None
                        }
                        Ok(quota::Reply::Refreshed(data)) => {
                            state.balance = ctx.on(&account_setting(source)).then_some(data);
                            None
                        }
                        Ok(quota::Reply::Removed) => {
                            state.balance = None;
                            if ctx.on(&account_setting(source)) {
                                out.push(Effect::Set(account_setting(source), json!(false)));
                            }
                            out.push(Effect::Toast(t("No saved key remains for this source.").into()));
                            None
                        }
                        Err(error) => Some(error),
                    };
                    if let Some(error) = state.error {
                        out.push(Effect::Toast(t(error).into()));
                    }
                    out.push(Effect::Refresh);
                }
            }
        }
    }

    fn return_requests(&mut self, now: Instant) {
        self.keys = false;
        self.listener = None;
        for card in self.queue.pending.drain(..) {
            // Dropping an unanswered card returns it to the originating client.
            self.tracker.end_wait(&card.signal.key, now);
        }
    }

    /// Closing the listener must leave confirmed hook and account file
    /// writes alive. A cancelled quit can resume polling the same worker.
    pub(crate) fn begin_exit(&mut self) {
        self.return_requests(Instant::now());
    }

    fn handle_hooks(&mut self, ctx: &Context<'_>, now: Instant, out: &mut Vec<Effect>) {
        let mut allowed = 0u8;
        for source in [Source::Claude, Source::Codex] {
            if self.selected.contains(&source)
                && self.snapshot.hooks.get(&source) == Some(&HookStatus::Installed)
            {
                allowed |= 1 << source as u8;
            }
        }
        let connected = |source: Source| source.approvals() && allowed & (1 << source as u8) != 0;
        let enabled = ctx.on("approvals") && ctx.visible && !ctx.quiet && allowed != 0;
        if !enabled {
            self.return_requests(now);
            return;
        }
        if let Some(listener) = &self.listener {
            listener.limit(allowed);
        }
        self.queue.pending.retain(|r| connected(r.signal.key.source));
        if self.listener.is_none() && !self.pipe_error {
            self.listener = pipe::Listener::start(ctx.host, allowed);
            self.pipe_error = self.listener.is_none();
        }
        while let Some(event) = self.listener.as_ref().and_then(|l| l.rx.try_recv().ok()) {
            match event {
                pipe::Event::Unavailable => {
                    self.listener = None;
                    self.pipe_error = true;
                    self.queue.pending.clear();
                    out.push(Effect::Toast(
                        t("Approval connection unavailable. Use the original tool.").into(),
                    ));
                }
                pipe::Event::Status(signal) if connected(signal.key.source) => {
                    // A later terminal event can arrive before an approval
                    // helper notices that the requesting tool moved on.
                    if !self.queue.reconcile(&signal) {
                        out.push(Effect::Refresh);
                        continue;
                    }
                    let front = signal.pid.is_some_and(|pid| {
                        ctx.foreground != 0
                            && crate::shell::window_pid(windows::Win32::Foundation::HWND(ctx.foreground as _))
                                == pid
                    });
                    self.tracker.signal(signal, now, front, true);
                    self.next = None;
                }
                pipe::Event::Incoming(card) if connected(card.signal.key.source) => {
                    self.tracker.signal(card.signal.clone(), now, card.front, false);
                    if !card.front && card.live(now) {
                        self.queue.pending.push_back(card);
                    }
                }
                pipe::Event::Closed(id, ok) => {
                    let closed = self
                        .queue
                        .pending
                        .iter()
                        .find(|r| r.token == id)
                        .map(|r| (r.signal.key.clone(), r.submitted));
                    self.queue.close(id);
                    if let Some((key, submitted)) = closed {
                        if !self.queue.pending.iter().any(|r| r.signal.key == key) {
                            self.tracker.end_wait(&key, now);
                        }
                        if submitted && !ok {
                            out.push(Effect::Toast(t("The request ended in the original tool").into()));
                        }
                    }
                }
                _ => {}
            }
            out.push(Effect::Refresh);
        }
        // The worker can close between try_recv() and this pass. Invalidate
        // its controls immediately, even if the close event is still queued.
        let mut ended = Vec::new();
        self.queue.pending.retain(|card| {
            if card.expires > now && card.alive.load(std::sync::atomic::Ordering::Acquire) {
                return true;
            }
            ended.push(card.signal.key.clone());
            false
        });
        for key in ended {
            if !self.queue.pending.iter().any(|c| c.signal.key == key) {
                self.tracker.end_wait(&key, now);
            }
        }
        let open = ctx.page == Some(Page::Approvals);
        // 导航到审批页不等于用户已经看到它。由真实窗口首次显示正文后才开始防误触计时。
        if !open {self.queue.visible(false,now);}
        self.keys = open && !ctx.typing && ctx.on("approval_keys");
        if let Some(card) = self.queue.pending.front_mut() {
            if !card.shown && !ctx.typing && !card.submitted {
                card.shown = true;
                if !open {
                    out.push(Effect::Alert(Page::Approvals, None));
                    self.sound(ctx, now);
                }
            }
        }
    }

    pub(crate) fn shortcut(&self, key: u32) -> Option<Action> {
        let request = self.queue.active()?;
        if !self.keys || !request.armed(Instant::now()) {
            return None;
        }
        let verb = match (key, &request.kind) {
            (0x59, Kind::Permission { .. }) => panel::ALLOW,
            (0x4e, Kind::Permission { .. }) => panel::DENY,
            (0x54, _) => panel::RETURN,
            _ => return None,
        };
        Some(Action::Click(verb | request.token))
    }

    pub(crate) fn approval_frame(&mut self, visible:bool) {
        self.queue.visible(visible, Instant::now());
    }

    fn jump(&mut self, row: Session) -> Vec<Effect> {
        if self.busy_jump {
            return Vec::new();
        }
        self.busy_jump = self.worker.as_ref().is_some_and(|w| w.jump(row));
        if self.busy_jump {
            vec![Effect::Close]
        } else {
            vec![Effect::Toast(t("Could not identify the session window").into())]
        }
    }
}

impl Module for Agents {
    fn poll(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        let mut out = Vec::new();
        let now = Instant::now();
        let had_request = self.queue.active().is_some();
        if !ctx.on("agents") {
            if self.was_enabled || !ctx.enabled && self.worker.is_some() {
                *self = Self::default();
                out.extend([
                    Effect::Dismiss(Page::Approvals),
                    Effect::Dismiss(Page::Agents),
                    Effect::Refresh,
                ]);
            }
            // Explicit removal remains available after a user withdraws
            // session permission. This branch must never schedule a scan.
            if ctx.enabled {
                self.completed(ctx, now, &mut out);
            }
            return out;
        }
        self.was_enabled = true;
        self.tracker.read(ctx);
        self.sync(ctx, now, &mut out);
        self.completed(ctx, now, &mut out);
        self.handle_hooks(ctx, now, &mut out);
        if had_request && self.queue.active().is_none() {
            out.extend([Effect::Dismiss(Page::Approvals), Effect::Refresh]);
        }
        let blocked = !ctx.visible || ctx.quiet || ctx.typing || self.queue.active().is_some();
        if let Some(id) = self.tracker.ready(
            now,
            blocked,
            pref(ctx, "agent_wait_alerts"),
            pref(ctx, "agent_done_alerts"),
        ) {
            if ctx.page.is_none() || self.notice.is_some() && ctx.page == Some(Page::Agents) {
                if let Some(item) = self.tracker.row(id) {
                    self.notice = Some((id, item.row.phase, now + Duration::from_secs(5)));
                    out.push(Effect::Alert(Page::Agents, Some(5)));
                    self.sound(ctx, now);
                }
            }
        }
        if self.notice.is_some() && (blocked || self.active_notice(now).is_none()) {
            self.notice = None;
            out.push(Effect::Dismiss(Page::Agents));
        }
        if self.tracker.undo.is_some_and(|(_, end)| now >= end) {
            self.tracker.undo = None;
            out.push(Effect::Refresh);
        }
        out.extend(self.tracker.save());
        out
    }

    fn activities(&self, ctx: &Context<'_>) -> Vec<Activity> {
        if !ctx.on("agents") {
            return Vec::new();
        }
        if let Some(card) = self.queue.active() {
            let label = if matches!(card.kind, Kind::Questions(_)) {
                t("Reply requested")
            } else {
                t("Approval needed")
            };
            return vec![Activity::new(
                Page::Approvals,
                100,
                format!("{} · {label}", card.signal.key.source.name()),
                self.queue.pending.len() as u32,
            )];
        }
        if let Some(row) = self.active_notice(Instant::now()) {
            vec![Activity::new(
                Page::Agents,
                80,
                format!("{} · {}", row.key.source.name(), row.phase.label()),
                1,
            )]
        } else {
            Vec::new()
        }
    }

    fn rows(&self, ctx: &Context<'_>, page: Page) -> Vec<Row> {
        self.rows_for(ctx, page)
    }

    fn act(&mut self, ctx: &Context<'_>, page: Page, action: Action) -> Vec<Effect> {
        self.perform(ctx, page, action)
    }

    fn back(&mut self, ctx: &Context<'_>, page: Page) -> Option<Vec<Effect>> {
        self.back_inside(ctx, page)
    }

    fn leaving(&mut self, page: Page) {
        match page {
            Page::Approvals => {
                self.keys = false;
                self.queue.visible(false, Instant::now());
                self.hook_prompt = None;
            }
            Page::Agents => self.notice = None,
            Page::Quotas => self.draft_host = None,
            _ => {}
        }
    }

    fn shutdown(&mut self) {
        // A cancelled quit can resume this instance. Never retain busy flags
        // or an installed-hook snapshot from workers which no longer exist.
        *self = Self::default();
    }
}

#[cfg(test)]
pub(super) fn sample_request_rows() -> Vec<Row> {
    use approvals::{Request, Signal};
    let event = json!({"session_id":"sample","tool_name":"Read","tool_input":{"file_path":"src/menubar.rs"}});
    let now = Instant::now();
    let signal = Signal::parse(Source::Codex, "PermissionRequest", &event, None).unwrap();
    let action = Kind::parse(&signal, &event).unwrap();
    let (card, _rx) = Request::new(signal, action, now, false);
    let mut agents = Agents::default();
    agents.queue.pending.push_back(card);
    agents.queue.visible(true, now);
    let settings = json!({"agents":true,"approvals":true});
    agents.rows(
        &Context {
            host: 0,
            window: 0,
            page: Some(Page::Approvals),
            settings: &settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        },
        Page::Approvals,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use approvals::{Decision, Request, Signal, ARM_DELAY};

    fn context(settings: &serde_json::Value) -> Context<'_> {
        Context {
            host: 0,
            window: 0,
            page: Some(Page::Approvals),
            settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        }
    }

    fn synthetic(now: Instant) -> (Request, std::sync::mpsc::Receiver<Decision>) {
        let event = json!({"session_id":"sample","tool_name":"Read","tool_input":{"path":"sample"}});
        let signal = Signal::parse(Source::Claude, "PermissionRequest", &event, None).unwrap();
        let request = Kind::parse(&signal, &event).unwrap();
        Request::new(signal, request, now, false)
    }

    #[test]
    fn only_a_live_agent_reminder_appears_in_the_strip() {
        let values = json!({"agents":true});
        let ctx = context(&values);
        let now = Instant::now();
        let mut agents = Agents::default();
        let key = model::Key::new(Source::Codex, "sample").unwrap();
        let update = |agents: &mut Agents, phase| {
            let mut row = Session::new(key.clone());
            row.begin(Some("turn"), 10, true);
            row.phase = phase;
            agents.tracker.refresh(
                &BTreeMap::from([(key.clone(), row)]),
                &BTreeSet::new(),
                &BTreeSet::from([Source::Codex]),
                now,
                10,
                true,
            );
        };
        update(&mut agents, Phase::Running);
        assert!(agents.activities(&ctx).is_empty());
        update(&mut agents, Phase::Waiting);
        assert!(agents.activities(&ctx).is_empty());
        let id = agents.tracker.ready(now + Duration::from_secs(3), false, true, true).unwrap();
        let end = now + Duration::from_secs(8);
        agents.notice = Some((id, Phase::Waiting, end));
        assert_eq!(agents.activities(&ctx)[0].page, Page::Agents);
        assert!(agents.active_notice(end).is_none());
        update(&mut agents, Phase::Running);
        assert!(agents.activities(&ctx).is_empty());
    }

    #[test]
    fn no_sessions_or_approvals_are_started_without_permission() {
        let values = json!({"approvals":true,"agent_source_claude":true});
        let ctx = context(&values);
        let mut agents = Agents::default();
        assert!(agents.poll(&ctx).is_empty());
        assert!(agents.worker.is_none());
        assert!(agents.listener.is_none());
        assert!(Source::enabled_set(&ctx).is_empty());
        assert!(agents.activities(&ctx).is_empty());
    }

    #[test]
    fn revoking_a_source_cancels_its_attempt_and_reenabling_rejects_late_replies() {
        use std::sync::atomic::Ordering;
        let source = Source::DeepSeek;
        let mut agents = Agents::default();
        agents.select_sources(BTreeSet::from([source]));
        let job = jobs::AccountJob::new(false);
        let old = job.ticket();
        assert!(job.accepts(&old, true));
        assert!(!job.accepts(&old, false));
        agents.accounts.entry(source).or_default().job = Some(job);
        agents.select_sources(BTreeSet::new());
        assert!(old.load(Ordering::Acquire));
        agents.select_sources(BTreeSet::from([source]));
        let current = jobs::AccountJob::new(false);
        assert!(!current.accepts(&old, true));
        let removal = jobs::AccountJob::new(true);
        assert!(removal.accepts(&removal.ticket(), false));
        assert!(!removal.accepts(&current.ticket(), true));
    }

    #[test]
    fn resetting_preferences_does_not_remove_the_local_key_cleanup_action() {
        let values = json!({});
        let ctx = context(&values);
        let mut agents = Agents::default();
        let rows = agents.rows(&ctx, Page::Quotas);
        let actions = rows
            .iter()
            .filter_map(|row| match row {
                Row::Item { id, .. } if (800..900).contains(id) => Some(*id),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            actions.len(),
            model::ALL.iter().filter(|&&s| quota::remote(s)).count()
        );
        for id in actions {
            assert!(
                matches!(agents.act(&ctx, Page::Quotas, Action::Click(id)).as_slice(),
                [Effect::Confirm(token, _)] if *token == id)
            );
        }
        assert!(agents.worker.is_none() && agents.listener.is_none());
    }

    #[test]
    fn a_cancelled_shutdown_can_resume_without_stale_jobs_or_hook_state() {
        let mut agents = Agents {
            busy_jump: true,
            keys: true,
            was_enabled: true,
            hook_prompt: Some((Source::Codex, true)),
            ..Default::default()
        };
        agents.configuring.insert(Source::Codex);
        agents
            .snapshot
            .hooks
            .insert(Source::Claude, HookStatus::Installed);
        let job = jobs::AccountJob::new(false);
        let old = job.ticket();
        agents.accounts.entry(Source::DeepSeek).or_default().job = Some(job);
        agents.shutdown();
        assert!(old.load(std::sync::atomic::Ordering::Acquire));
        assert!(!agents.busy_jump && !agents.keys && !agents.was_enabled);
        assert!(agents.configuring.is_empty() && agents.hook_prompt.is_none());
        assert!(agents.accounts.is_empty() && agents.snapshot.hooks.is_empty());
    }

    #[test]
    fn beginning_exit_returns_only_unanswered_cards_and_keeps_file_jobs_alive() {
        use std::sync::atomic::Ordering;
        let mut agents = Agents {
            keys: true,
            ..Default::default()
        };
        let previous = Instant::now() - ARM_DELAY;
        let (answered, answer) = synthetic(previous);
        let (waiting, fallback) = synthetic(previous);
        let token = answered.token;
        agents.queue.pending.extend([answered, waiting]);
        agents.queue.visible(true, previous);
        assert!(agents.queue.decide(token, Decision::Deny, Instant::now()));
        let job = jobs::AccountJob::new(true);
        let pending = job.ticket();
        agents.accounts.entry(Source::Relay).or_default().job = Some(job);
        agents.configuring.insert(Source::Claude);
        agents.begin_exit();
        agents.begin_exit();
        assert_eq!(answer.try_recv(), Ok(Decision::Deny));
        assert_eq!(fallback.try_recv(), Ok(Decision::Return));
        assert!(agents.queue.active().is_none() && !agents.keys);
        assert!(!pending.load(Ordering::Acquire));
        assert!(agents.configuring.contains(&Source::Claude));
        agents.shutdown();
        assert!(pending.load(Ordering::Acquire));
    }

    #[test]
    fn unprompted_hook_confirmation_is_inert() {
        let values = json!({"approvals":true,"agents":true});
        let ctx = context(&values);
        let mut agents = Agents::default();
        assert!(agents
            .act(&ctx, Page::Approvals, Action::Confirmed(900))
            .is_empty());
        assert!(agents.configuring.is_empty());
        assert!(agents.worker.is_none());
    }

    #[test]
    fn preparing_or_hiding_an_approval_does_not_arm_it_or_extend_its_deadline(){
        let mut agents=Agents::default();
        let (card,rx)=synthetic(Instant::now()-ARM_DELAY);
        let expiry=card.expires;
        agents.queue.pending.push_back(card);
        agents.approval_frame(false);
        assert!(agents.queue.active().unwrap().visible_since.is_none());
        agents.approval_frame(true);
        let first=agents.queue.active().unwrap().visible_since.unwrap();
        assert!(!agents.queue.active().unwrap().armed(first));
        agents.approval_frame(true);
        assert_eq!(agents.queue.active().unwrap().visible_since,Some(first));
        agents.approval_frame(false);
        assert!(!agents.queue.active().unwrap().armed(first+ARM_DELAY));
        assert_eq!(agents.queue.active().unwrap().expires,expiry);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn closing_an_approval_leaves_it_pending_but_immediately_disarms_the_keys() {
        let values = json!({"approvals":true,"agents":true,"approval_keys":true});
        let ctx = context(&values);
        let mut agents = Agents::default();
        let start = Instant::now() - ARM_DELAY;
        let (card, response) = synthetic(start);
        agents.queue.pending.push_back(card);
        agents.queue.visible(true, start);
        agents.keys = true;
        let answer = agents.shortcut(b'Y' as u32).unwrap();
        assert!(matches!(
            agents.back(&ctx, Page::Approvals).as_deref(),
            Some([Effect::Close])
        ));
        agents.leaving(Page::Approvals);
        assert!(agents.shortcut(b'Y' as u32).is_none());
        assert!(agents.act(&ctx, Page::Approvals, answer).is_empty());
        assert!(response.try_recv().is_err());
        assert_eq!(agents.activities(&ctx)[0].priority, 100);
        agents.shutdown();
        assert_eq!(response.try_recv(), Ok(Decision::Return));
    }

    #[test]
    fn back_exits_the_source_or_account_detail_before_the_panel() {
        let values = json!({"agents":true});
        let ctx = context(&values);
        let mut agents = Agents {
            show_sources: true,
            selected_quota: Some(Source::ZCode),
            draft_host: Some((Source::ZCode, "api.z.ai".into())),
            ..Default::default()
        };
        for page in [Page::Agents, Page::Quotas] {
            let effects = agents.back(&ctx, page).unwrap();
            assert!(matches!(&effects[..], [Effect::PopScroll, Effect::Refresh]));
            assert!(agents.back(&ctx, page).is_none());
        }
        assert!(agents.draft_host.is_none());
    }

    #[test]
    fn quiet_mode_hidden_menu_or_revoked_access_hands_unanswered_requests_back() {
        for (quiet, visible, allowed) in [(true, true, true), (false, false, true), (false, true, false)] {
            let values = json!({"approvals":allowed,"agents":true});
            let ctx = Context {
                quiet,
                visible,
                ..context(&values)
            };
            let mut agents = Agents::default();
            agents.selected.insert(Source::Claude);
            agents
                .snapshot
                .hooks
                .insert(Source::Claude, HookStatus::Installed);
            let (card, response) = synthetic(Instant::now());
            agents.queue.pending.push_back(card);
            let mut effects = Vec::new();
            agents.handle_hooks(&ctx, Instant::now(), &mut effects);
            assert!(agents.listener.is_none());
            assert!(agents.queue.active().is_none());
            assert_eq!(response.try_recv(), Ok(Decision::Return));
            assert!(effects.is_empty());
        }
    }
}
