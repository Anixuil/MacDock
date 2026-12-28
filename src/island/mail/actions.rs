//! An editor response is scoped to its account. Confirmation IDs are
//! single-use, and sending also checks that the approved draft is unchanged.
use super::*;
use model::Secret;
use serde_json::json;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub(super) const ACCESS: u8 = 1;
pub(super) const VAULT_RETRY: u8 = 2;
pub(super) const ADD: u8 = 3;
pub(super) const ACCOUNTS: u8 = 4;
pub(super) const INBOX: u8 = 5;
pub(super) const SELECT: u8 = 6;
pub(super) const PAUSE: u8 = 7;
pub(super) const AUTHORIZE: u8 = 8;
pub(super) const DISCONNECT: u8 = 9;
pub(super) const ADDRESS: u8 = 10;
pub(super) const HOST: u8 = 11;
pub(super) const CONNECT: u8 = 12;
pub(super) const CANCEL: u8 = 13;
pub(super) const REFRESH: u8 = 14;
pub(super) const READ: u8 = 15;
pub(super) const READ_RETRY: u8 = 16;
pub(super) const SEEN: u8 = 17;
pub(super) const REPLY: u8 = 18;
pub(super) const SAVE: u8 = 19;
pub(super) const SHOW: u8 = 20;
pub(super) const WEBMAIL: u8 = 21;
pub(super) const VISIT: u8 = 22;
pub(super) const IMAGE: u8 = 23;
pub(super) const PREV: u8 = 24;
pub(super) const NEXT: u8 = 25;
pub(super) const COMPOSE: u8 = 26;
pub(super) const TO: u8 = 27;
pub(super) const CC: u8 = 28;
pub(super) const SUBJECT: u8 = 29;
pub(super) const BODY: u8 = 30;
pub(super) const DISCARD: u8 = 31;
pub(super) const SEND: u8 = 32;
pub(super) const PREVIEWS: u8 = 33;
pub(super) const UNREAD: u8 = 34;
pub(super) const REVIEW: u8 = 35;
pub(super) const RECOVERY: u8 = 36;
pub(super) const MANAGE_SAVED: u8 = 37;
const AUTH_CODE: u8 = 200;
const CONFIRM: u8 = 201;

pub(super) fn key(id: u32, op: u8) -> u32 {
    (id << 8) | u32::from(op)
}

fn visit(address: &url::Url) -> Result<()> {
    if !matches!(address.scheme(), "http" | "https")
        || !address.username().is_empty()
        || address.password().is_some()
        || !address.has_host()
    {
        return Err(Fault::InvalidResponse);
    }
    let result = unsafe {
        ShellExecuteW(
            HWND::default(),
            w!("open"),
            &HSTRING::from(address.as_str()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err(Fault::Unsupported)
    }
}

fn refresh() -> Vec<Effect> {
    vec![Effect::Refresh]
}

fn edit(id: u32, label: &str, value: &str, kind: InputKind) -> Vec<Effect> {
    vec![Effect::Edit(id, t(label).to_string(), value.to_string(), kind)]
}

impl Mail {
    fn confirm(&mut self, msg: String, what: Confirm) -> Vec<Effect> {
        let id = key(next_id(&mut self.sequence), CONFIRM);
        self.pending = Some((id, what));
        vec![Effect::Confirm(id, msg)]
    }

    fn safe_account(&self, id: u32) -> Result<usize> {
        self.clients
            .iter()
            .position(|c| c.account.id == id)
            .ok_or(Fault::Missing)
    }

    fn setup(&mut self, account_id: Option<u32>) -> Result<()> {
        if self.enroll.as_ref().is_some_and(|s| s.worker.is_some()) {
            return Err(Fault::Busy);
        }
        let (id, email, server) = if let Some(id) = account_id {
            let client = &self.clients[self.safe_account(id)?];
            if client.sending {
                return Err(Fault::Busy);
            }
            let e = &client.account.endpoint;
            (id, e.email.clone(), format!("{}:{}", e.imap, e.port))
        } else {
            if self.clients.len() >= MAX_ACCOUNTS {
                return Err(Fault::InvalidAccount);
            }
            (next_id(&mut self.sequence), String::new(), String::new())
        };
        self.reader = None;
        self.enroll = Some(Enrollment {
            id,
            email,
            server,
            editing: account_id.is_some(),
            worker: None,
            approved: None,
            error: None,
        });
        self.view = View::Enroll;
        Ok(())
    }

    fn request_read(&mut self, ticket: &Ticket, action: worker::Action) -> Result<Vec<Effect>> {
        let r = self
            .reader
            .as_ref()
            .filter(|r| r.ticket.matches(ticket))
            .ok_or(Fault::Changed)?;
        if r.busy {
            return Err(Fault::Busy);
        }
        self.current()
            .ok_or(Fault::Missing)?
            .request(Request::Reader(ticket.clone(), action))?;
        if let Some(r) = &mut self.reader {
            r.busy = true;
            r.error = None;
        }
        Ok(refresh())
    }

    fn open_message(&mut self, id: u32) -> Result<Vec<Effect>> {
        let client = self.current().ok_or(Fault::Missing)?;
        let header = client
            .inbox
            .latest
            .iter()
            .find(|h| client.rows.get(&h.identity) == Some(&id))
            .ok_or(Fault::Changed)?
            .clone();
        let ticket = Ticket::new(header.identity);
        let request = client.request(Request::Reader(ticket.clone(), worker::Action::Read));
        self.reader = Some(Reader {
            ticket,
            header,
            content: None,
            busy: request.is_ok(),
            error: request.err(),
            saved: None,
            page: 0,
        });
        self.view = View::Read;
        self.preview = None;
        Ok(vec![Effect::PushScroll])
    }

    fn edited(&mut self, ctx: &Context<'_>, key: u32, value: String) -> Result<Vec<Effect>> {
        let (id, op) = (key >> 8, key as u8);
        match op {
            ADDRESS | HOST | AUTH_CODE if self.view == View::Enroll => {
                let enrollment = self.enroll.as_mut().ok_or(Fault::Cancelled)?;
                if enrollment.worker.is_some() {
                    return Err(Fault::Busy);
                }
                match op {
                    ADDRESS if id == enrollment.id && !enrollment.editing => {
                        enrollment.approved = None;
                        enrollment.email = value.trim().to_string();
                    }
                    HOST if id == enrollment.id => {
                        enrollment.approved = None;
                        enrollment.server = value.trim().to_string();
                    }
                    AUTH_CODE => {
                        let code = Secret::enter(value)?;
                        let (_, endpoint) = enrollment
                            .approved
                            .take()
                            .filter(|(token, _)| *token == key)
                            .ok_or(Fault::Cancelled)?;
                        if endpoint != Endpoint::parse(&enrollment.email, &enrollment.server)? {
                            return Err(Fault::InvalidAccount);
                        }
                        let account = Account {
                            id: enrollment.id,
                            endpoint,
                            paused: false,
                            sealed: Arc::default(),
                        };
                        enrollment.worker = Some(Worker::start(ctx.host, account, Some(code))?);
                    }
                    _ => return Err(Fault::Cancelled),
                }
                enrollment.error = None;
            }
            TO | CC | SUBJECT | BODY if self.view == View::Compose => {
                let client = self
                    .current_mut()
                    .filter(|c| c.account.id == id)
                    .ok_or(Fault::Changed)?;
                if client.sending {
                    return Err(Fault::Busy);
                }
                match op {
                    TO => client.draft.to = value,
                    CC => client.draft.cc = value,
                    SUBJECT => client.draft.subject = value,
                    BODY => client.draft.body = value,
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(refresh())
    }

    fn confirmed(&mut self, id: u32) -> Result<Vec<Effect>> {
        let Some((_, request)) = self.pending.take().filter(|(token, _)| *token == id) else {
            return Ok(vec![]);
        };
        match request {
            Confirm::Connect(endpoint) if self.view == View::Enroll => {
                let e = self.enroll.as_mut().ok_or(Fault::Cancelled)?;
                if e.worker.is_some() || Endpoint::parse(&e.email, &e.server)? != endpoint {
                    return Err(Fault::Changed);
                }
                let token = key(next_id(&mut self.sequence), AUTH_CODE);
                e.approved = Some((token, endpoint));
                return Ok(edit(token, "App authorization code", "", InputKind::Secret));
            }
            Confirm::DeleteAccount(id) => {
                let index = self.safe_account(id)?;
                if self.clients[index].sending {
                    return Err(Fault::Busy);
                }
                self.clients.remove(index);
                if self.selected == Some(id) {
                    self.selected = self.clients.first().map(|c| c.account.id);
                    self.reader = None;
                }
                self.persist();
                self.view = if self.managing_saved {
                    View::Inbox
                } else {
                    View::Accounts
                };
            }
            Confirm::Discard(id) => {
                let c = self
                    .current_mut()
                    .filter(|c| c.account.id == id)
                    .ok_or(Fault::Changed)?;
                if c.sending {
                    return Err(Fault::Busy);
                }
                c.draft = Draft::default();
                c.delivery = None;
                self.view = View::Inbox;
                return Ok(vec![Effect::PopScroll]);
            }
            Confirm::Send(id, draft) if self.view == View::Review => {
                let c = self
                    .current_mut()
                    .filter(|c| c.account.id == id)
                    .ok_or(Fault::Changed)?;
                if c.sending || c.draft != draft {
                    return Err(Fault::Changed);
                }
                c.request(Request::Send(draft))?;
                c.sending = true;
                c.delivery = None;
                self.view = View::Compose;
                return Ok(vec![Effect::PopScroll]);
            }
            Confirm::Reader(ticket, action) => return self.request_read(&ticket, action),
            Confirm::Visit(link) => visit(&link)?,
            Confirm::Preview => return Ok(vec![Effect::Set("mail_preview".into(), json!(true))]),
            _ => return Ok(vec![]),
        }
        Ok(refresh())
    }

    fn reading(&mut self, op: u8, index: usize) -> Result<Vec<Effect>> {
        use worker::Action as Do;
        let r = self.reader.as_mut().ok_or(Fault::Changed)?;
        let ticket = r.ticket.clone();
        let action = match op {
            READ_RETRY => Do::Read,
            SEEN if r.header.unread => Do::MarkRead,
            REPLY => {
                if self.current().is_some_and(|c| c.draft != Draft::default()) {
                    return Ok(self.confirm(
                        t("Replace the unsent draft with a reply?").into(),
                        Confirm::Reader(ticket, Do::Reply),
                    ));
                }
                Do::Reply
            }
            SAVE => {
                let file = r
                    .content
                    .as_ref()
                    .and_then(|d| d.files.get(index))
                    .ok_or(Fault::Missing)?
                    .clone();
                if file.oversized(mime::FILE_LIMIT) {
                    return Err(Fault::AttachmentLimit);
                }
                let msg = format!(
                    "{}\n\n{}\n{}",
                    t("Save this attachment to Downloads?"),
                    file.name,
                    file.estimate()
                );
                return Ok(self.confirm(msg, Confirm::Reader(ticket, Do::Attachment(file))));
            }
            SHOW => {
                let file = r
                    .saved
                    .as_ref()
                    .and_then(|p| p.to_str())
                    .ok_or(Fault::Missing)?
                    .to_owned();
                let _ = std::thread::Builder::new()
                    .name("mail-reveal".into())
                    .spawn(move || {
                        crate::shell::show_in_explorer(&file);
                    });
                return Ok(refresh());
            }
            VISIT | IMAGE => {
                let block = r
                    .content
                    .as_ref()
                    .and_then(|d| d.blocks.get(index))
                    .ok_or(Fault::Missing)?;
                match block {
                    rich::Block::Link(_, link) if op == VISIT => {
                        let link = link.clone();
                        return Ok(self.confirm(
                            format!("{}\n\n{}", t("Open this link in the default browser?"), link),
                            Confirm::Visit(link),
                        ));
                    }
                    rich::Block::Remote(url) if op == IMAGE => {
                        let url = url.clone();
                        let message = format!(
                            "{}\n\n{}",
                            t("Loading this image contacts the sender or their image host. Continue?"),
                            url
                        );
                        return Ok(self.confirm(message, Confirm::Reader(ticket, Do::Remote(index, url))));
                    }
                    rich::Block::Embedded(cid) if op == IMAGE => Do::Inline(index, cid.clone()),
                    _ => return Err(Fault::Changed),
                }
            }
            PREV | NEXT => {
                let max = r
                    .content
                    .as_ref()
                    .map_or(0, |d| d.blocks.len().saturating_sub(1) / BODY_PAGE);
                r.page = if op == PREV {
                    r.page.saturating_sub(1)
                } else {
                    (r.page + 1).min(max)
                };
                return Ok(refresh());
            }
            _ => return Ok(vec![]),
        };
        self.request_read(&ticket, action)
    }

    fn clicked(&mut self, ctx: &Context<'_>, code: u32) -> Result<Vec<Effect>> {
        let (id, op) = (code >> 8, code as u8);
        self.pending = None;
        match op {
            ADD => self.setup(None)?,
            AUTHORIZE => self.setup(Some(id))?,
            ACCOUNTS => {
                self.reader = None;
                self.view = View::Accounts;
            }
            CANCEL => {
                self.enroll = None;
                self.view = View::Accounts;
            }
            INBOX => {
                let pop = matches!(self.view, View::Read | View::Compose);
                self.reader = None;
                self.view = View::Inbox;
                if pop {
                    return Ok(vec![Effect::PopScroll]);
                }
            }
            SELECT => {
                self.safe_account(id)?;
                self.select(id);
            }
            PREVIEWS if !ctx.on("mail_preview") => {
                return Ok(self.confirm(
                    t("Show the sender and subject of new messages in the island?").into(),
                    Confirm::Preview,
                ))
            }
            PREVIEWS => return Ok(vec![Effect::Set("mail_preview".into(), json!(false))]),
            PAUSE => {
                let n = self.safe_account(id)?;
                let c = &mut self.clients[n];
                if c.sending {
                    return Err(Fault::Busy);
                }
                c.stop();
                c.account.paused = !c.account.paused;
                c.failure = None;
                c.attempts = 0;
                c.interruptions.clear();
                self.preview = None;
                self.persist();
            }
            REFRESH => {
                let n = self.safe_account(id)?;
                let c = &mut self.clients[n];
                if c.account.paused {
                    return Err(Fault::Cancelled);
                }
                if c.ready {
                    if !c.refreshing {
                        c.request(Request::Refresh)?;
                        c.refreshing = true;
                    }
                } else if matches!(c.failure, Some(Fault::Authentication | Fault::Secret)) {
                    self.setup(Some(id))?;
                } else {
                    c.retry = None;
                    c.try_start(ctx.host, Instant::now());
                }
            }
            DISCONNECT => {
                let c = &self.clients[self.safe_account(id)?];
                if c.sending {
                    return Err(Fault::Busy);
                }
                let msg = format!(
                    "{}\n\n{}",
                    t("Disconnect this account? Remove its local authorization and unsent draft."),
                    c.account.endpoint.email
                );
                return Ok(self.confirm(msg, Confirm::DeleteAccount(id)));
            }
            ADDRESS | HOST | CONNECT if self.view == View::Enroll => {
                let e = self
                    .enroll
                    .as_ref()
                    .filter(|e| e.id == id)
                    .ok_or(Fault::Cancelled)?;
                if e.worker.is_some() {
                    return Err(Fault::Busy);
                }
                if op == ADDRESS && !e.editing {
                    return Ok(edit(code, "Email address", &e.email, InputKind::Line));
                }
                if op == HOST {
                    return Ok(edit(
                        code,
                        "IMAP host and optional port (TLS only)",
                        &e.server,
                        InputKind::Line,
                    ));
                }
                if op != CONNECT {
                    return Ok(vec![]);
                }
                let endpoint = Endpoint::parse(&e.email, &e.server)?;
                if self.clients.iter().any(|c| {
                    c.account.id != id && c.account.endpoint.email.eq_ignore_ascii_case(&endpoint.email)
                }) {
                    return Ok(vec![Effect::Toast(
                        t("This mailbox is already connected.").into(),
                    )]);
                }
                let msg = format!("{}\n\n{}\nIMAP · {}:{}\nSMTP · {}:465\n\n{}",
                    t("Connect this mailbox over TLS?"), endpoint.email, endpoint.imap, endpoint.port, endpoint.smtp,
                    t("Only enter an app authorization code from your provider. It will be encrypted for this Windows account after sign-in."));
                return Ok(self.confirm(msg, Confirm::Connect(endpoint)));
            }
            READ => return self.open_message(id),
            UNREAD => {
                let Some(p) = self.preview.take() else {
                    return Ok(vec![]);
                };
                self.select(p.account);
                let row = self
                    .current()
                    .and_then(|c| c.rows.get(&p.message))
                    .copied()
                    .ok_or(Fault::Changed)?;
                return self.open_message(row);
            }
            WEBMAIL => {
                let email = &self.clients[self.safe_account(id)?].account.endpoint;
                visit(&url::Url::parse(&email.webmail).map_err(|_| Fault::InvalidAccount)?)?;
            }
            COMPOSE => {
                if self.selected != Some(id) {
                    return Err(Fault::Changed);
                }
                let reviewing = self.view == View::Review;
                self.reader = None;
                self.view = View::Compose;
                return Ok(vec![if reviewing {
                    Effect::PopScroll
                } else {
                    Effect::PushScroll
                }]);
            }
            PREV | NEXT if self.view == View::Review => {
                let c = self
                    .current()
                    .filter(|c| c.account.id == id)
                    .ok_or(Fault::Missing)?;
                let last = c.draft.pages().len() - 1;
                self.review_page = if op == NEXT {
                    (self.review_page + 1).min(last)
                } else {
                    self.review_page.saturating_sub(1)
                };
                return Ok(vec![Effect::PopScroll, Effect::PushScroll]);
            }
            SEND if self.view == View::Review => {
                let c = self
                    .current()
                    .filter(|c| c.account.id == id)
                    .ok_or(Fault::Missing)?;
                if c.sending {
                    return Err(Fault::Busy);
                }
                if !c.ready || c.account.paused {
                    return Err(Fault::Connection);
                }
                let d = &c.draft;
                d.message(&c.account.endpoint)?;
                let message = format!(
                    "{}\n\n{}  {}\n{}  {}\n{}  {}\n{}  {}\n\n{}  {}\n{}",
                    t(if c.delivery == Some(Fault::Uncertain) {
                        "Delivery was uncertain. Send another copy?"
                    } else {
                        "Send this email now?"
                    }),
                    t("From"),
                    c.account.endpoint.email,
                    t("To"),
                    d.to,
                    t("CC"),
                    d.cc,
                    t("Subject"),
                    d.subject,
                    t("Message preview"),
                    d.length(),
                    d.preview(140)
                );
                return Ok(self.confirm(message, Confirm::Send(id, d.clone())));
            }
            TO | CC | SUBJECT | BODY | DISCARD | REVIEW if self.view == View::Compose => {
                let c = self
                    .current()
                    .filter(|c| c.account.id == id)
                    .ok_or(Fault::Missing)?;
                if c.sending {
                    return Err(Fault::Busy);
                }
                let d = &c.draft;
                match op {
                    TO => return Ok(edit(code, "To", &d.to, InputKind::Line)),
                    CC => return Ok(edit(code, "CC", &d.cc, InputKind::Line)),
                    SUBJECT => return Ok(edit(code, "Subject", &d.subject, InputKind::Line)),
                    BODY => return Ok(edit(code, "Plain text message", &d.body, InputKind::Multiline)),
                    DISCARD => {
                        return Ok(self.confirm(t("Discard this unsent draft?").into(), Confirm::Discard(id)))
                    }
                    REVIEW => {
                        d.message(&c.account.endpoint)?;
                        self.review_page = 0;
                        self.view = View::Review;
                        return Ok(vec![Effect::PushScroll]);
                    }
                    _ => {}
                }
            }
            _ if self.view == View::Read => return self.reading(op, id as usize),
            _ => {}
        }
        Ok(refresh())
    }

    pub(super) fn handle(&mut self, ctx: &Context<'_>, action: Action) -> Result<Vec<Effect>> {
        if matches!(action, Action::Click(id) if id == u32::from(ACCESS)) {
            return Ok(vec![Effect::Open(Page::Permissions)]);
        }
        let offline = !ctx.on("mail");
        if offline {
            if !ctx.enabled || ctx.page != Some(Page::Mail) {
                return Ok(vec![]);
            }
            if matches!(action, Action::Click(id) if id == u32::from(MANAGE_SAVED)) {
                self.stop();
                self.managing_saved = true;
                return Ok(vec![Effect::PushScroll]);
            }
            if !self.managing_saved {
                return Ok(vec![]);
            }
            if matches!(action, Action::Click(id) if id == u32::from(CANCEL)) {
                return Ok(self.back(ctx, Page::Mail).unwrap_or_default());
            }
        }
        if self.vault.conflicted() {
            return Ok(match action {
                Action::Click(id) if id == u32::from(RECOVERY) => self.vault.locate(),
                Action::Click(id) if id == u32::from(VAULT_RETRY) && offline => vec![Effect::Confirm(id,
                    t("Load saved mailbox settings without connecting? Drafts without a matching mailbox will be discarded.").into())],
                Action::Click(id) if id == u32::from(VAULT_RETRY) => vec![Effect::Confirm(id,
                    t("Load and reconnect external accounts? The recovery copy stays encrypted. Drafts without a matching mailbox will be discarded.").into())],
                Action::Confirmed(id) if id == u32::from(VAULT_RETRY) => {
                    self.stop();
                    self.managing_saved = offline;
                    self.initialized = false;
                    self.vault.retry(ctx.host);
                    refresh()
                }
                _ => Vec::new(),
            });
        }
        if matches!(action, Action::Click(id) if id == u32::from(VAULT_RETRY)) {
            self.vault.retry(ctx.host);
            return Ok(refresh());
        }
        if !self.vault.ready {
            return Ok(vec![]);
        }
        if offline {
            return match action {
                Action::Click(id) if id as u8 == DISCONNECT => self.clicked(ctx, id),
                Action::Confirmed(id)
                    if matches!(&self.pending,
                    Some((token, Confirm::DeleteAccount(_))) if *token == id) =>
                {
                    self.confirmed(id)
                }
                _ => Ok(vec![]),
            };
        }
        match action {
            Action::Edited(id, text) => self.edited(ctx, id, text),
            Action::Confirmed(id) => self.confirmed(id),
            Action::Click(id) => self.clicked(ctx, id),
            _ => Ok(Vec::new()),
        }
    }
}
