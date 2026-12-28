//! Native IMAP mail for Dynamic Island. Only the explicit account vault is
//! persisted. Headers, the current reader and unsent drafts stay in memory.
mod actions;
mod mime;
mod model;
mod protocol;
mod rich;
mod text;
mod view;
mod worker;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::api::{Action, Activity, Banner, BannerAction, BannerKind, Context, Effect, InputKind, Module, Page, Row};
use super::tools::Store;
use crate::i18n::t;
use model::{Account, Draft, Endpoint, Fault, Header, Identity, Result, Snapshot, Vault, MAX_ACCOUNTS};
pub(crate) use text::translation;
use worker::{Event, Request, ResultData, Ticket, Worker};

const BACKOFF: [u64; 6] = [5, 15, 30, 60, 120, 300];
const CONNECT_LIMIT: Duration = Duration::from_secs(75);
const READY_LIMIT: Duration = Duration::from_secs(150);
const PREVIEW: Duration = Duration::from_secs(5);
const BODY_PAGE: usize = 8;

struct Client {
    account: Account,
    worker: Option<Worker>,
    inbox: Snapshot,
    rows: HashMap<Identity, u32>,
    ready: bool,
    refreshing: bool,
    failure: Option<Fault>,
    interruptions: Vec<Instant>,
    attempts: usize,
    retry: Option<Instant>,
    last: Option<Instant>,
    sending: bool,
    delivery: Option<Fault>,
    draft: Draft,
}

impl Client {
    fn new(account: Account) -> Self {
        Self {
            account,
            worker: None,
            inbox: Snapshot::default(),
            rows: HashMap::new(),
            ready: false,
            refreshing: false,
            failure: None,
            interruptions: Vec::new(),
            attempts: 0,
            retry: None,
            last: None,
            sending: false,
            delivery: None,
            draft: Draft::default(),
        }
    }

    fn stop(&mut self) {
        self.worker = None;
        self.ready = false;
        self.refreshing = false;
        self.retry = None;
        if self.sending {
            self.delivery = Some(Fault::Uncertain);
        }
        self.sending = false;
    }

    fn failed(&mut self, fault: Fault, now: Instant) {
        self.stop();
        if fault == Fault::WorkerStopped {
            self.interruptions
                .retain(|at| now.saturating_duration_since(*at) < Duration::from_secs(600));
            self.interruptions.push(now);
            if self.interruptions.len() > 3 {
                self.failure = Some(Fault::Disconnected);
                return;
            }
        }
        self.failure = Some(fault);
        if !matches!(fault, Fault::Authentication | Fault::Secret) {
            let delay = BACKOFF[self.attempts.min(BACKOFF.len() - 1)];
            self.retry = Some(now + Duration::from_secs(delay));
            self.attempts = self.attempts.saturating_add(1);
        }
    }

    fn try_start(&mut self, host: isize, now: Instant) {
        if self.account.paused
            || self.worker.is_some()
            || self.retry.is_some_and(|at| now < at)
            || matches!(
                self.failure,
                Some(Fault::Authentication | Fault::Secret | Fault::Disconnected)
            )
        {
            return;
        }
        self.retry = None;
        match Worker::start(host, self.account.clone(), None) {
            Ok(worker) => self.worker = Some(worker),
            Err(e) => self.failed(e, now),
        }
    }

    fn request(&self, request: Request) -> Result<()> {
        self.worker
            .as_ref()
            .filter(|_| self.ready && !self.account.paused)
            .ok_or(Fault::Connection)?
            .request(request)
    }

    fn update(&mut self, inbox: Snapshot, sequence: &mut u32, now: Instant) {
        self.rows
            .retain(|key, _| inbox.latest.iter().any(|h| h.identity == *key));
        for h in &inbox.latest {
            self.rows.entry(h.identity).or_insert_with(|| next_id(sequence));
        }
        self.inbox = inbox;
        self.ready = true;
        self.refreshing = false;
        self.failure = None;
        self.last = Some(now);
        self.attempts = 0;
        self.retry = None;
    }
}

struct Enrollment {
    id: u32,
    email: String,
    server: String,
    editing: bool,
    worker: Option<Worker>,
    approved: Option<(u32, Endpoint)>,
    error: Option<Fault>,
}

struct Reader {
    ticket: Ticket,
    header: Header,
    content: Option<mime::Document>,
    busy: bool,
    error: Option<Fault>,
    saved: Option<PathBuf>,
    page: usize,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.ticket.cancel();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum View {
    #[default]
    Inbox,
    Accounts,
    Enroll,
    Compose,
    Review,
    Read,
}

enum Confirm {
    Connect(Endpoint),
    DeleteAccount(u32),
    Send(u32, Draft),
    Discard(u32),
    Reader(Ticket, worker::Action),
    Visit(url::Url),
    Preview,
}

struct Preview {
    account: u32,
    message: Identity,
    row: u32,
    until: Instant,
    burst_limit: Instant,
    arrived: Instant,
    count: usize,
    hovered: Option<Instant>,
}

impl Preview {
    fn id(&self) -> u64 {
        (u64::from(self.account) << 32) | u64::from(self.row)
    }

    fn active(&self, now: Instant) -> bool {
        self.hovered.is_some() || now < self.until
    }

    fn resume(&mut self, now: Instant) {
        if let Some(started) = self.hovered.take() {
            let paused = now.saturating_duration_since(started);
            self.until += paused;
            self.burst_limit += paused;
        }
    }
}

#[derive(Default)]
pub(crate) struct Mail {
    vault: Store<Vault>,
    clients: Vec<Client>,
    selected: Option<u32>,
    initialized: bool,
    enabled: bool,
    managing_saved: bool,
    view: View,
    enroll: Option<Enrollment>,
    reader: Option<Reader>,
    pending: Option<(u32, Confirm)>,
    sequence: u32,
    review_page: usize,
    preview: Option<Preview>,
    next_preview: Option<Preview>,
}

fn next_id(sequence: &mut u32) -> u32 {
    *sequence = *sequence % 0x00ff_ffff + 1;
    *sequence
}

impl Mail {
    fn current(&self) -> Option<&Client> {
        self.clients.iter().find(|c| Some(c.account.id) == self.selected)
    }

    fn current_mut(&mut self) -> Option<&mut Client> {
        self.clients
            .iter_mut()
            .find(|c| Some(c.account.id) == self.selected)
    }

    fn persist(&mut self) {
        self.vault.data.accounts = self.clients.iter().map(|c| c.account.clone()).collect();
        self.vault.changed();
    }

    fn preview_header(&self, preview: &Preview) -> Option<&Header> {
        let client = self.clients.iter().find(|c| {
            c.account.id == preview.account && !c.account.paused
                && c.rows.get(&preview.message) == Some(&preview.row)
        })?;
        client.inbox.latest.iter().find(|h| h.identity == preview.message && h.unread)
    }

    fn present(&mut self, account: u32, message: Identity, row: u32, now: Instant) {
        let active = self.preview.as_ref().filter(|p| p.active(now));
        let hovered = active.and_then(|p| p.hovered);
        let burst_limit = active.map_or(now + PREVIEW * 2, |p| p.burst_limit);
        let count = active.map_or(1, |p| p.count.saturating_add(1));
        let preview = Preview {
            account,
            message,
            row,
            until: (hovered.unwrap_or(now) + PREVIEW).min(burst_limit),
            burst_limit,
            arrived: now,
            count,
            hovered,
        };
        // Freeze both the target and the visible timer under the pointer.
        // Only the newest pending arrival should replace this card on leave.
        if hovered.is_some() {
            if let Some(current) = &mut self.preview {
                current.count = count;
            }
            self.next_preview = Some(preview);
        } else {
            self.next_preview = None;
            self.preview = Some(preview);
        }
    }

    fn release_preview(&mut self, now: Instant, retire: bool) {
        let next = self.next_preview.take().filter(|p| self.preview_header(p).is_some());
        if retire || next.is_some() {
            self.preview = next;
        }
        if let Some(p) = &mut self.preview {
            p.resume(now);
        }
    }

    fn clear_previews(&mut self) {
        self.preview = None;
        self.next_preview = None;
    }

    fn expire_preview(&mut self, now: Instant, quiet: bool) {
        if quiet || self.preview.as_ref().is_none_or(|p| !p.active(now)) {
            self.clear_previews();
            return;
        }
        if self.next_preview.as_ref().is_some_and(|p| self.preview_header(p).is_none()) {
            self.next_preview = None;
        }
        if self.preview.as_ref().is_some_and(|p| self.preview_header(p).is_none()) {
            self.release_preview(now, true);
        }
    }

    fn select(&mut self, id: u32) {
        self.clear_previews();
        self.reader = None;
        self.pending = None;
        self.selected = Some(id);
        self.view = View::Inbox;
    }

    fn stop(&mut self) {
        self.managing_saved = false;
        self.clear_previews();
        self.reader = None;
        self.pending = None;
        self.enroll = None;
        self.view = View::Inbox;
        for c in &mut self.clients {
            c.stop();
            c.inbox = Snapshot::default();
            c.rows.clear();
            c.last = None;
        }
        self.enabled = false;
    }

    fn poll_enrollment(&mut self, now: Instant) -> bool {
        let Some(e) = &mut self.enroll else { return false };
        let Some(worker) = &e.worker else { return false };
        let event = if now.saturating_duration_since(worker.started) >= CONNECT_LIMIT {
            Some(Event::Offline(Fault::TimedOut))
        } else {
            worker.receive()
        };
        match event {
            Some(Event::Connected(account, snapshot)) if e.id == account.id => {
                let id = account.id;
                let mut client = Client::new(account);
                client.worker = e.worker.take();
                client.update(snapshot, &mut self.sequence, now);
                if let Some(old) = self.clients.iter_mut().find(|c| c.account.id == id) {
                    client.draft = std::mem::take(&mut old.draft);
                    client.delivery = old.delivery;
                    *old = client;
                } else if self.clients.len() < MAX_ACCOUNTS {
                    self.clients.push(client);
                } else {
                    e.error = Some(Fault::InvalidAccount);
                    return true;
                }
                self.persist();
                self.enroll = None;
                if self.view == View::Enroll {
                    self.select(id);
                }
            }
            Some(Event::Offline(error)) => {
                e.worker = None;
                e.error = Some(error);
            }
            _ => return false,
        }
        true
    }

    fn reader_result(&mut self, id: u32, ticket: Ticket, result: Result<ResultData>) {
        if self.selected != Some(id) {
            return;
        }
        let Some(r) = self.reader.as_mut().filter(|r| r.ticket.matches(&ticket)) else {
            return;
        };
        r.busy = false;
        r.error = None;
        match result {
            Ok(ResultData::Document(doc)) => {
                r.content = Some(doc);
                r.page = 0;
            }
            Ok(ResultData::Image(index, image)) => {
                if let Some(block) = r.content.as_mut().and_then(|doc| doc.blocks.get_mut(index)) {
                    *block = rich::Block::Image(image);
                }
            }
            Ok(ResultData::Reply(draft)) => {
                self.reader = None;
                self.view = View::Compose;
                if let Some(c) = self.current_mut() {
                    c.draft = draft;
                    c.delivery = None;
                }
            }
            Ok(ResultData::Marked) => r.header.unread = false,
            Ok(ResultData::Saved(path)) => r.saved = Some(path),
            Err(e) => r.error = Some(e),
        }
    }

    fn process(
        &mut self,
        n: usize,
        event: Event,
        ctx: &Context<'_>,
        effects: &mut Vec<Effect>,
        now: Instant,
    ) {
        let c = &mut self.clients[n];
        let id = c.account.id;
        match event {
            Event::Connected(_, inbox) | Event::Inbox(inbox) => {
                let arrival = if c.ready && !c.account.paused && !ctx.quiet && ctx.visible
                    && !ctx.typing && ctx.page.is_none()
                {
                    inbox.arrived_since(&c.inbox).map(|item| item.identity)
                } else {
                    None
                };
                if Some(id) == self.selected
                    && self
                        .reader
                        .as_ref()
                        .is_some_and(|r| r.ticket.identity.validity != inbox.validity)
                {
                    self.reader = None;
                    self.view = View::Inbox;
                    if ctx.page == Some(Page::Mail) {
                        effects.push(Effect::PopScroll);
                    }
                    effects.push(Effect::Toast(t(Fault::Changed.message()).into()));
                }
                if self.selected == Some(id) {
                    if let Some(r) = &mut self.reader {
                        if let Some(h) = inbox.latest.iter().find(|v| v.identity == r.header.identity) {
                            r.header.unread = h.unread;
                        }
                    }
                }
                c.update(inbox, &mut self.sequence, now);
                if let Some(message) = arrival {
                    if let Some(&row) = c.rows.get(&message) {
                        self.present(id, message, row, now);
                    }
                }
            }
            Event::Offline(error) => {
                c.failed(error, now);
                if self.selected == Some(id) {
                    if let Some(r) = &mut self.reader {
                        if r.busy {
                            r.busy = false;
                            r.error = Some(error);
                        }
                    }
                }
            }
            Event::Read(ticket, result) => self.reader_result(id, ticket, result),
            Event::Sent(result) => {
                c.sending = false;
                c.delivery = result.err();
                if result.is_ok() {
                    c.draft = Draft::default();
                    if self.selected == Some(id) && self.view == View::Compose {
                        self.view = View::Inbox;
                        if ctx.page == Some(Page::Mail) {
                            effects.push(Effect::PopScroll);
                        }
                    }
                }
                let label = result.err().map_or("Email sent.", Fault::message);
                effects.push(Effect::Toast(t(label).into()));
            }
        }
    }

    fn check(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        let online = ctx.on("mail");
        let now = Instant::now();
        self.expire_preview(now, !online || ctx.quiet || !ctx.visible || ctx.typing);
        if !online {
            if self.enabled {
                self.stop();
            }
            if !ctx.enabled || !self.managing_saved || ctx.page != Some(Page::Mail) {
                return vec![];
            }
        } else if self.managing_saved {
            self.managing_saved = false;
            self.pending = None;
            self.view = View::Inbox;
        }
        self.enabled = online;
        self.vault.start(ctx.host);
        let mut effects = Vec::new();
        if self.vault.poll() {
            effects.push(Effect::Refresh);
        }
        if self.vault.conflicted() {
            if self.enroll.is_some() || self.clients.iter().any(|c| c.worker.is_some()) {
                self.stop();
            }
            return effects;
        }
        if !self.vault.ready {
            return effects;
        }
        if !self.initialized {
            let mut previous = std::mem::take(&mut self.clients);
            for a in &self.vault.data.accounts {
                self.sequence = self.sequence.max(a.id);
                let mut client = Client::new(a.clone());
                if let Some(old) = previous.iter_mut().find(|c| c.account.endpoint == a.endpoint) {
                    client.draft = std::mem::take(&mut old.draft);
                    client.delivery = old.delivery;
                }
                self.clients.push(client);
            }
            self.selected = self.clients.first().map(|c| c.account.id);
            self.initialized = true;
        }
        // Opening the local removal list must not sign any mailbox in.
        if !online {
            return effects;
        }
        if self.poll_enrollment(now) {
            effects.push(Effect::Refresh);
        }
        let mut changed = false;
        for i in 0..self.clients.len() {
            self.clients[i].try_start(ctx.host, now);
            for _ in 0..12 {
                let c = &self.clients[i];
                let Some(worker) = &c.worker else { break };
                let base = c.last.filter(|_| c.ready).unwrap_or(worker.started);
                let timeout = if c.ready { READY_LIMIT } else { CONNECT_LIMIT };
                let event = worker.receive().or_else(|| {
                    (now.saturating_duration_since(base) >= timeout)
                        .then_some(Event::Offline(Fault::TimedOut))
                });
                let Some(event) = event else { break };
                self.process(i, event, ctx, &mut effects, now);
                changed = true;
            }
        }
        if changed {
            self.expire_preview(now, false);
            if ctx.page == Some(Page::Mail) {
                effects.push(Effect::Refresh);
            }
        }
        effects
    }

    fn unread(&self) -> u32 {
        self.clients
            .iter()
            .filter(|c| !c.account.paused)
            .fold(0u32, |total, c| total.saturating_add(c.inbox.unread))
    }
}

impl Module for Mail {
    fn banner(&self, ctx: &Context<'_>) -> Option<Banner> {
        if !ctx.on("mail") || ctx.quiet || ctx.typing || !ctx.visible || ctx.page.is_some() {
            return None;
        }
        let p = self.preview.as_ref().filter(|p| p.active(Instant::now()))?;
        let header = self.preview_header(p)?;
        let show = ctx.on("mail_preview");
        Some(Banner {
            page: Page::Mail,
            arrived: p.arrived,
            id: p.id(),
            kind: BannerKind::Mail,
            app_id: String::new(),
            window: None,
            app: t("Mail").into(),
            title: if show { model::clean(&header.sender, 36) } else { t("New email").into() },
            body: if show { model::clean(&header.subject, 80) } else { String::new() },
            count: p.count,
        })
    }

    fn banner_action(&mut self, ctx: &Context<'_>, id: u64, action: BannerAction) -> Vec<Effect> {
        let Some(p) = self.preview.as_ref().filter(|p| p.id() == id) else {
            return Vec::new();
        };
        let now = Instant::now();
        match action {
            // A closing card may already be hidden by another panel. Late
            // events from it must not unpin a newer message.
            BannerAction::Retire => self.release_preview(now, true),
            BannerAction::Hover(false) => self.release_preview(now, false),
            _ if self.banner(ctx).is_none() => return Vec::new(),
            BannerAction::Open => {
                let (account, message) = (p.account, p.message);
                let read = Action::Click(actions::key(0, actions::UNREAD));
                let mut effects = self.act(ctx, Page::Mail, read);
                if self.selected == Some(account)
                    && self.reader.as_ref().is_some_and(|r| r.ticket.identity == message)
                {
                    effects.push(Effect::Open(Page::Mail));
                }
                return effects;
            }
            BannerAction::Dismiss => self.release_preview(now, true),
            BannerAction::Hover(true) => {
                if let Some(p) = &mut self.preview { p.hovered.get_or_insert(now); }
            }
        }
        Vec::new()
    }

    fn poll(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        self.check(ctx)
    }

    fn activities(&self, ctx: &Context<'_>) -> Vec<Activity> {
        if !ctx.on("mail") {
            return Vec::new();
        }
        let total = self.unread();
        if total == 0 {
            return Vec::new();
        }
        // 活动标题也会出现在工具页和读屏中。仅由 banner 提供获准展示的发件人和主题。
        if !ctx.quiet && ctx.visible && !ctx.typing && self.preview.as_ref().is_some_and(|p| {
            p.active(Instant::now()) && self.preview_header(p).is_some()
        }) {
            return vec![Activity::new(Page::Mail, 60, t("New email"), total)];
        }
        vec![Activity::new(Page::Mail, 12, t("Unread mail"), total)]
    }

    fn rows(&self, ctx: &Context<'_>, _: Page) -> Vec<Row> {
        self.view_rows(ctx)
    }

    fn act(&mut self, ctx: &Context<'_>, _: Page, action: Action) -> Vec<Effect> {
        let result = self.handle(ctx, action);
        if self.preview.is_none() {
            self.next_preview = None;
        }
        match result {
            Ok(effects) => effects,
            Err(error) => vec![Effect::Toast(t(error.message()).into()), Effect::Refresh],
        }
    }

    fn back(&mut self, _ctx: &Context<'_>, _: Page) -> Option<Vec<Effect>> {
        self.pending = None;
        if self.managing_saved {
            self.managing_saved = false;
            self.view = View::Inbox;
            return Some(vec![Effect::PopScroll]);
        }
        let effect = match self.view {
            View::Review => {
                self.view = View::Compose;
                Effect::PopScroll
            }
            View::Compose | View::Read => {
                self.reader = None;
                self.view = View::Inbox;
                Effect::PopScroll
            }
            View::Enroll => {
                self.enroll = None;
                self.view = if self.clients.is_empty() {
                    View::Inbox
                } else {
                    View::Accounts
                };
                Effect::Refresh
            }
            View::Accounts => {
                self.view = View::Inbox;
                Effect::Refresh
            }
            View::Inbox => return None,
        };
        Some(vec![effect])
    }

    fn leaving(&mut self, page: Page) {
        if page != Page::Mail {
            return;
        }
        self.clear_previews();
        self.managing_saved = false;
        self.reader = None;
        self.pending = None;
        if let Some(e) = &mut self.enroll {
            e.approved = None;
        }
        if self.view == View::Read {
            self.view = View::Inbox;
        }
    }

    fn shutdown(&mut self) {
        self.stop();
        self.clients.clear();
        self.vault.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(id: u32) -> Client {
        Client::new(Account {
            id,
            endpoint: Endpoint::parse(&format!("user{id}@example.org"), "").unwrap(),
            paused: false,
            sealed: Arc::new(Vec::new()),
        })
    }

    fn banner_context(settings: &serde_json::Value) -> Context<'_> {
        Context {
            host: 0,
            window: 0,
            page: None,
            settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        }
    }

    // Feed synthetic snapshots straight into the main-loop handler. Neither
    // the account vault nor any mail worker is started by these tests.
    fn mailboxes() -> Mail {
        let mut mail = Mail::default();
        mail.vault.ready = true;
        mail.clients = vec![client(10), client(20)];
        for c in &mut mail.clients {
            c.inbox.validity = 7;
            c.ready = true;
        }
        mail.selected = Some(10);
        mail
    }

    fn deliver(mail: &mut Mail, ctx: &Context<'_>, index: usize, uid: u32, now: Instant) {
        let mut latest = mail.clients[index].inbox.latest.clone();
        latest.insert(0, Header::parse(
            b"From: Lin <lin@example.org>\r\nSubject: Sample\r\n\r\n",
            Identity { validity: 7, uid },
            true,
        ).unwrap());
        let snapshot = Snapshot {
            validity: 7,
            unread: latest.len() as u32,
            latest,
            uid_next: Some(uid + 1),
        };
        mail.process(index, Event::Inbox(snapshot), ctx, &mut Vec::new(), now);
    }

    #[test]
    fn mail_activity_keeps_sender_and_subject_in_the_authorized_preview_only() {
        let settings = serde_json::json!({"mail":true, "mail_preview":true});
        let ctx = banner_context(&settings);
        let mut mail = mailboxes();
        deliver(&mut mail, &ctx, 0, 1, Instant::now());
        let activity = mail.activities(&ctx).pop().unwrap();
        assert_eq!((activity.priority, activity.count), (60, 1));
        assert_eq!(activity.title, t("New email"));
        let banner = mail.banner(&ctx).unwrap();
        assert!(banner.title.contains("Lin"));
        assert_eq!(banner.body, "Sample");
    }

    #[test]
    fn mail_banner_bursts_are_bounded_except_for_time_spent_hovering() {
        let settings = serde_json::json!({"mail": true});
        let ctx = banner_context(&settings);
        let mut mail = mailboxes();
        let now = Instant::now();
        let at = |seconds| now + Duration::from_secs(seconds);
        for (uid, seconds) in [(1, 0), (2, 4), (3, 8)] {
            deliver(&mut mail, &ctx, 0, uid, at(seconds));
        }
        let current = mail.preview.as_mut().unwrap();
        assert_eq!(current.until, now + PREVIEW * 2);
        current.hovered = Some(at(9));
        deliver(&mut mail, &ctx, 0, 4, at(25));
        deliver(&mut mail, &ctx, 0, 5, at(27));
        mail.expire_preview(at(30), false);
        assert_eq!(mail.preview.as_ref().unwrap().message.uid, 3);
        assert_eq!(mail.preview.as_ref().unwrap().count, 5);
        mail.release_preview(at(31), false);
        let current = mail.preview.as_ref().unwrap();
        assert_eq!((current.message.uid, current.count), (5, 5));
        assert_eq!(current.until, at(32));
        mail.expire_preview(at(32), false);
        assert!(mail.preview.is_none() && mail.next_preview.is_none());
        deliver(&mut mail, &ctx, 0, 6, at(33));
        assert_eq!(mail.preview.as_ref().unwrap().count, 1);
    }

    #[test]
    fn mail_banner_opens_the_pinned_account_and_message_without_marking_it_read() {
        let settings = serde_json::json!({"mail": true, "mail_preview": true});
        let ctx = banner_context(&settings);
        let mut mail = mailboxes();
        deliver(&mut mail, &ctx, 1, 1, Instant::now());
        let original = mail.banner(&ctx).unwrap();
        assert!(original.title.contains("Lin") && original.body == "Sample");
        mail.banner_action(&ctx, original.id, BannerAction::Hover(true));
        // The same UID in a different account and a newer UID in the first
        // account must never redirect a click on the pinned message.
        deliver(&mut mail, &ctx, 0, 1, Instant::now());
        deliver(&mut mail, &ctx, 1, 2, Instant::now());
        let effects = mail.banner_action(&ctx, original.id, BannerAction::Open);
        assert!(matches!(effects.last(), Some(Effect::Open(Page::Mail))));
        assert_eq!(mail.selected, Some(20));
        assert_eq!(mail.reader.as_ref().unwrap().ticket.identity, Identity { validity: 7, uid: 1 });
        assert!(mail.reader.as_ref().unwrap().header.unread);
        assert_eq!(mail.unread(), 3);
        assert!(mail.preview.is_none() && mail.next_preview.is_none());
        assert!(mail.clients.iter().all(|c| c.worker.is_none()));
    }

    #[test]
    fn mail_banner_retire_releases_only_newer_mail_and_stale_actions_are_inert() {
        let settings = serde_json::json!({"mail": true});
        let ctx = banner_context(&settings);
        let mut mail = mailboxes();
        deliver(&mut mail, &ctx, 0, 1, Instant::now());
        let first = mail.banner(&ctx).unwrap();
        assert!(first.body.is_empty() && !first.title.contains("Lin"));
        mail.banner_action(&ctx, first.id, BannerAction::Hover(true));
        deliver(&mut mail, &ctx, 0, 2, Instant::now());
        mail.banner_action(&ctx, first.id, BannerAction::Retire);
        let second = mail.banner(&ctx).unwrap();
        assert_ne!(first.id, second.id);
        mail.banner_action(&ctx, second.id, BannerAction::Hover(true));
        for stale in [BannerAction::Hover(false), BannerAction::Retire, BannerAction::Open] {
            assert!(mail.banner_action(&ctx, first.id, stale).is_empty());
        }
        assert!(mail.preview.as_ref().unwrap().hovered.is_some());
        mail.banner_action(&ctx, second.id, BannerAction::Dismiss);
        assert!(mail.preview.is_none() && mail.next_preview.is_none() && mail.reader.is_none());
        assert_eq!(mail.unread(), 2);
    }

    #[test]
    fn mail_banner_discards_invalid_messages_and_clears_pending_on_exit() {
        let settings = serde_json::json!({"mail": true});
        let ctx = banner_context(&settings);
        let mut mail = mailboxes();
        deliver(&mut mail, &ctx, 0, 1, Instant::now());
        let id = mail.banner(&ctx).unwrap().id;
        mail.clients[0].inbox.latest[0].unread = false;
        assert!(mail.banner_action(&ctx, id, BannerAction::Open).is_empty());
        mail.expire_preview(Instant::now(), false);
        assert!(mail.reader.is_none() && mail.preview.is_none());
        deliver(&mut mail, &ctx, 0, 2, Instant::now());
        let id = mail.banner(&ctx).unwrap().id;
        mail.banner_action(&ctx, id, BannerAction::Hover(true));
        deliver(&mut mail, &ctx, 0, 3, Instant::now());
        assert!(mail.next_preview.is_some());
        mail.leaving(Page::Mail);
        assert!(mail.preview.is_none() && mail.next_preview.is_none());
    }

    #[test]
    fn mail_banner_rechecks_privacy_and_never_replays_a_hidden_queue() {
        let settings = serde_json::json!({"mail": true, "mail_preview": true});
        let hidden = serde_json::json!({"mail": true, "mail_preview": false});
        let mut ctx = banner_context(&settings);
        let mut mail = mailboxes();
        deliver(&mut mail, &ctx, 0, 1, Instant::now());
        let id = mail.banner(&ctx).unwrap().id;
        mail.banner_action(&ctx, id, BannerAction::Hover(true));
        deliver(&mut mail, &ctx, 0, 2, Instant::now());
        ctx.settings = &hidden;
        assert!(mail.banner(&ctx).unwrap().body.is_empty());
        ctx.quiet = true;
        assert!(mail.banner(&ctx).is_none());
        mail.expire_preview(Instant::now(), ctx.quiet);
        ctx.quiet = false;
        assert!(mail.banner(&ctx).is_none() && mail.next_preview.is_none());
        assert_eq!(mail.unread(), 2);
    }

    #[test]
    fn account_failures_are_isolated_and_delivery_loss_keeps_the_draft() {
        let mut mail = Mail::default();
        mail.clients = vec![client(10), client(20)];
        let now = Instant::now();
        mail.clients[0].inbox.unread = 26;
        mail.clients[1].inbox.unread = 12;
        mail.clients[0].sending = true;
        mail.clients[0].draft.subject = "synthetic".to_owned();
        mail.clients[0].failed(Fault::TimedOut, now);
        assert_eq!(mail.clients[0].delivery, Some(Fault::Uncertain));
        assert_eq!(mail.clients[0].draft.subject, "synthetic");
        assert_eq!(mail.clients[0].retry, Some(now + Duration::from_secs(5)));
        assert!(mail.clients[1].failure.is_none());
        assert_eq!(mail.unread(), 38);
        mail.clients[0].failed(Fault::Authentication, now);
        assert!(mail.clients[0].retry.is_none());
        mail.clients[0].account.paused = true;
        assert_eq!(mail.unread(), 12);
    }

    #[test]
    fn offline_management_removes_only_a_confirmed_mailbox_without_connecting() {
        use actions::{key, AUTHORIZE, COMPOSE, DISCONNECT, MANAGE_SAVED, REFRESH};
        let preferences = serde_json::json!({});
        let ctx = Context {
            host: 0,
            window: 0,
            page: Some(Page::Mail),
            settings: &preferences,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        };
        let mut mail = Mail::default();
        assert!(mail.poll(&ctx).is_empty() && !mail.vault.ready);
        // No store worker. A queued save below remains entirely in memory.
        mail.vault.ready = true;
        mail.initialized = true;
        mail.clients = vec![client(1), client(2)];
        mail.selected = Some(1);
        let remove = key(1, DISCONNECT);
        assert!(mail.handle(&ctx, Action::Click(remove)).unwrap().is_empty());
        assert!(matches!(
            mail.handle(&ctx, Action::Click(key(0, MANAGE_SAVED)))
                .unwrap()
                .as_slice(),
            [Effect::PushScroll]
        ));
        for op in [AUTHORIZE, COMPOSE, REFRESH] {
            assert!(mail.handle(&ctx, Action::Click(key(1, op))).unwrap().is_empty());
        }
        let response = mail.handle(&ctx, Action::Click(remove)).unwrap();
        let [Effect::Confirm(token, _)] = response.as_slice() else {
            panic!()
        };
        assert!(mail.back(&ctx, Page::Mail).is_some());
        mail.handle(&ctx, Action::Confirmed(*token)).unwrap();
        assert_eq!(mail.clients.len(), 2);
        mail.handle(&ctx, Action::Click(key(0, MANAGE_SAVED))).unwrap();
        let response = mail.handle(&ctx, Action::Click(remove)).unwrap();
        let [Effect::Confirm(token, _)] = response.as_slice() else {
            panic!()
        };
        mail.handle(&ctx, Action::Confirmed(*token)).unwrap();
        assert_eq!(mail.vault.data.accounts.len(), 1);
        assert_eq!(mail.vault.data.accounts[0].id, 2);
        assert!(mail.vault.saving() && !mail.enabled && mail.enroll.is_none());
        assert!(mail.clients.iter().all(|c| c.worker.is_none()));
    }

    #[test]
    fn short_bursts_of_worker_failures_stop_only_that_account() {
        let mut c = client(3);
        let now = Instant::now();
        for seconds in [0, 5, 20] {
            c.failed(Fault::WorkerStopped, now + Duration::from_secs(seconds));
            assert!(c.retry.is_some());
        }
        c.failed(Fault::WorkerStopped, now + Duration::from_secs(50));
        assert_eq!(c.failure, Some(Fault::Disconnected));
        assert!(c.retry.is_none());
        c.failed(Fault::WorkerStopped, now + Duration::from_secs(660));
        assert!(c.retry.is_some());
    }

    #[test]
    fn sending_needs_full_review_a_fresh_confirmation_and_an_unchanged_draft() {
        use actions::{key, REVIEW, SEND};
        let preferences = serde_json::json!({"mail": true});
        let ctx = Context {
            host: 0,
            window: 0,
            page: Some(Page::Mail),
            settings: &preferences,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        };
        let mut mail = Mail::default();
        mail.vault.ready = true;
        mail.clients.push(client(1));
        mail.selected = Some(1);
        mail.view = View::Compose;
        let client = &mut mail.clients[0];
        // This mock is deliberately never attached to a network worker.
        client.ready = true;
        client.draft.to = "receiver@example.org".into();
        client.draft.body = format!("one\r\ntwo\r\n{}tail", "🙂".repeat(1200));
        mail.act(&ctx, Page::Mail, Action::Click(key(1, SEND)));
        assert!(mail.pending.is_none() && !mail.clients[0].sending);
        mail.act(&ctx, Page::Mail, Action::Click(key(1, REVIEW)));
        assert!(mail.view == View::Review && mail.pending.is_none());
        let result = mail.act(&ctx, Page::Mail, Action::Click(key(1, SEND)));
        let [Effect::Confirm(token, body)] = result.as_slice() else {
            panic!()
        };
        assert!(body.contains("one\r\ntwo") && body.ends_with('…'));
        mail.clients[0].draft.body.push('!');
        assert!(matches!(
            mail.handle(&ctx, Action::Confirmed(*token)),
            Err(Fault::Changed)
        ));
        assert!(mail.handle(&ctx, Action::Confirmed(*token)).unwrap().is_empty());
        assert!(!mail.clients[0].sending && mail.clients[0].draft.body.ends_with("tail!"));
    }
}
