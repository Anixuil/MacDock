use super::actions::*;
use super::*;

fn buttons<const N: usize>(id: u32, items: [(u8, &str); N]) -> Row {
    Row::buttons(items.map(|(cmd, label)| (key(id, cmd), t(label))))
}

fn subject(h: &Header) -> &str {
    if h.subject.is_empty() {
        t("(No subject)")
    } else {
        &h.subject
    }
}

fn status(c: &Client) -> String {
    if c.account.paused {
        return t("Mail paused").into();
    }
    if c.worker.is_some() && !c.ready {
        return t("Connecting securely…").into();
    }
    if let Some(error) = c.failure {
        let mut message = t(error.message()).to_string();
        if let Some(deadline) = c.retry {
            message.push_str(&format!(
                " · {} {} s",
                t("Retry in"),
                deadline.saturating_duration_since(Instant::now()).as_secs() + 1
            ));
        }
        return message;
    }
    if c.refreshing {
        return t("Refreshing inbox…").into();
    }
    let Some(last) = c.last else {
        return t("Connecting securely…").into();
    };
    let minutes = last.elapsed().as_secs() / 60;
    let label = if minutes == 0 {
        t("Just synced").into()
    } else {
        format!("{minutes} {}", t("min since sync"))
    };
    format!("{} {} · {label}", c.inbox.unread, t("unread"))
}

impl Mail {
    pub(super) fn view_rows(&self, ctx: &Context<'_>) -> Vec<Row> {
        let mut rows = Vec::new();
        let offline = !ctx.on("mail");
        if offline && !self.managing_saved {
            rows.push(Row::text(t(
                "Enable email accounts before connecting a mailbox. Mail stays on this PC.",
            )));
            rows.push(buttons(0, [(ACCESS, "Features and access")]));
            rows.push(buttons(0, [(MANAGE_SAVED, "Manage saved mailboxes offline")]));
            return rows;
        }
        if offline {
            rows.push(buttons(0, [(CANCEL, "Back")]));
            rows.push(Row::text(t(
                "Mail is off. You can remove saved access without connecting to a server.",
            )));
        }
        if let Some(rows) = self.vault.conflict_rows(key(0, VAULT_RETRY), key(0, RECOVERY)) {
            return rows;
        }
        if self.vault.saving() {
            rows.push(Row::text(t("Saving account changes…")));
        }
        if self.vault.failed {
            rows.push(Row::text(t(if self.vault.ready {
                "Account changes not saved. Check write access and retry before quitting."
            } else {
                "Cannot open protected mail settings for this user. No accounts were overwritten."
            })));
            rows.push(buttons(0, [(VAULT_RETRY, "Retry")]));
        }
        if !self.vault.ready {
            if !self.vault.failed {
                rows.push(Row::text(t("Loading…")));
            }
            return rows;
        }
        if offline {
            for c in &self.clients {
                rows.push(Row::item(
                    key(c.account.id, DISCONNECT),
                    &c.account.endpoint.email,
                    t("Disconnect"),
                ));
            }
            if self.clients.is_empty() && !self.vault.saving() && !self.vault.failed {
                rows.push(Row::text(t("No mailboxes saved.")));
            }
            return rows;
        }
        match self.view {
            View::Enroll => self.setup_rows(&mut rows),
            View::Accounts => self.accounts_rows(ctx, &mut rows),
            View::Compose => {
                if let Some(c) = self.current() {
                    compose_rows(c, &mut rows);
                }
            }
            View::Review => {
                if let Some(c) = self.current() {
                    review_rows(c, self.review_page, &mut rows);
                }
            }
            View::Read => {
                if let (Some(c), Some(reader)) = (self.current(), &self.reader) {
                    reader_rows(c, reader, &mut rows);
                }
            }
            View::Inbox if self.clients.is_empty() => {
                rows.push(Row::heading(t("Connect a mailbox")));
                rows.push(Row::text(t("Enable IMAP with your provider and create an app authorization code. Connect up to five accounts.")));
                rows.push(buttons(0, [(ADD, "Add account")]));
            }
            View::Inbox => self.inbox_rows(&mut rows),
        }
        rows
    }

    fn setup_rows(&self, rows: &mut Vec<Row>) {
        let Some(e) = &self.enroll else { return };
        rows.push(Row::heading(t(if e.editing {
            "Reauthorize mailbox"
        } else {
            "Add account"
        })));
        if e.worker.is_some() {
            rows.push(Row::text(format!("{}\n{}", e.email, t("Connecting securely…"))));
            rows.push(buttons(0, [(CANCEL, "Cancel")]));
            return;
        }
        if e.editing {
            rows.push(Row::text(&e.email));
        } else {
            rows.push(Row::item(
                key(e.id, ADDRESS),
                t("Email address"),
                if e.email.is_empty() {
                    "name@example.org"
                } else {
                    &e.email
                },
            ));
        }
        rows.push(Row::item(
            key(e.id, HOST),
            t("IMAP server"),
            if e.server.is_empty() {
                t("Automatic · TLS port 993")
            } else {
                &e.server
            },
        ));
        rows.push(Row::text(t(
            "Enter a host or host:port only when required. Incoming and outgoing connections always use TLS.",
        )));
        if let Some(error) = e.error {
            rows.push(Row::text(t(error.message())));
        }
        rows.push(buttons(e.id, [(CONNECT, "Connect"), (CANCEL, "Cancel")]));
    }

    fn accounts_rows(&self, ctx: &Context<'_>, rows: &mut Vec<Row>) {
        rows.push(Row::heading(format!(
            "{} · {}/{MAX_ACCOUNTS}",
            t("Email accounts"),
            self.clients.len()
        )));
        if self.clients.len() < MAX_ACCOUNTS {
            rows.push(buttons(0, [(INBOX, "Inbox"), (ADD, "Add account")]));
        } else {
            rows.push(buttons(0, [(INBOX, "Inbox")]));
        }
        rows.push(Row::toggle(
            key(0, PREVIEWS),
            t("Preview sender and subject"),
            ctx.on("mail_preview"),
        ));
        for c in &self.clients {
            let e = &c.account.endpoint;
            rows.push(Row::item(
                key(c.account.id, SELECT),
                &e.email,
                format!("{}:{} · {}", e.imap, e.port, status(c)),
            ));
            if let Some(error) = c.failure {
                rows.push(Row::text(t(error.message())));
            }
            rows.push(buttons(
                c.account.id,
                [
                    (PAUSE, if c.account.paused { "Resume" } else { "Pause" }),
                    (AUTHORIZE, "Reauthorize"),
                    (DISCONNECT, "Disconnect"),
                ],
            ));
        }
        rows.push(Row::text(t(
            "Pause keeps this session's list. Disconnect removes the protected authorization from this PC.",
        )));
    }

    fn inbox_rows(&self, rows: &mut Vec<Row>) {
        let Some(c) = self.current() else { return };
        let id = c.account.id;
        if let Some(p) = &self.preview {
            if let Some(h) = self
                .clients
                .iter()
                .find(|v| v.account.id == p.account)
                .and_then(|v| {
                    v.inbox
                        .latest
                        .iter()
                        .find(|h| h.identity == p.message && h.unread)
                })
            {
                rows.push(Row::item(key(0, UNREAD), t("New email"), subject(h)));
            }
        }
        if self.clients.len() > 1 {
            for chunk in self.clients.chunks(3) {
                rows.push(Row::buttons(chunk.iter().map(|item| {
                    let name = item.account.endpoint.email.split('@').next().unwrap_or_default();
                    let mark = if id == item.account.id { "✓ " } else { "" };
                    let n = if item.account.paused {
                        "Ⅱ".into()
                    } else {
                        item.inbox.unread.to_string()
                    };
                    (
                        key(item.account.id, SELECT),
                        format!("{mark}{} · {n}", model::clean(name, 12)),
                    )
                })));
            }
        }
        rows.push(Row::heading(&c.account.endpoint.email));
        rows.push(Row::text(status(c)));
        rows.push(buttons(
            id,
            [
                (
                    COMPOSE,
                    if c.draft == Draft::default() {
                        "Write"
                    } else {
                        "Draft"
                    },
                ),
                (ACCOUNTS, "Accounts"),
                (WEBMAIL, "Webmail"),
            ],
        ));
        if c.account.paused {
            rows.push(buttons(id, [(PAUSE, "Resume receiving")]));
        } else if matches!(
            c.failure,
            Some(Fault::Authentication | Fault::Secret | Fault::Disconnected)
        ) {
            rows.push(buttons(id, [(AUTHORIZE, "Reauthorize"), (PAUSE, "Pause")]));
        } else {
            rows.push(buttons(id, [(REFRESH, "Refresh"), (PAUSE, "Pause")]));
        }
        if c.last.is_some() {
            if c.inbox.latest.is_empty() {
                rows.push(Row::text(t("Inbox is empty.")));
            } else {
                rows.push(Row::heading(format!(
                    "{} · {}",
                    t("Recent messages"),
                    c.inbox.latest.len()
                )));
                for h in &c.inbox.latest {
                    let Some(row) = c.rows.get(&h.identity) else {
                        continue;
                    };
                    let mark = if h.unread { "● " } else { "" };
                    rows.push(Row::item(
                        key(*row, READ),
                        format!("{mark}{}", subject(h)),
                        format!("{} · {}", h.sender, h.date),
                    ));
                }
            }
        }
    }
}

fn compose_rows(client: &Client, rows: &mut Vec<Row>) {
    let d = &client.draft;
    let id = client.account.id;
    rows.push(Row::heading(format!(
        "{}  {}",
        t("From"),
        client.account.endpoint.email
    )));
    if let Some(error) = client.delivery {
        rows.push(Row::text(t(error.message())));
    }
    if client.sending {
        rows.push(Row::text(t("Sending…")));
        rows.push(buttons(id, [(INBOX, "Inbox")]));
        return;
    }
    rows.push(Row::item(
        key(id, TO),
        t("To"),
        if d.to.is_empty() {
            t("Add recipients")
        } else {
            &d.to
        },
    ));
    rows.push(Row::item(
        key(id, CC),
        t("CC"),
        if d.cc.is_empty() { t("Optional") } else { &d.cc },
    ));
    rows.push(Row::item(key(id, SUBJECT), t("Subject"), &d.subject));
    rows.push(Row::item(key(id, BODY), t("Plain text message"), d.length()));
    if !d.body.is_empty() {
        rows.push(Row::text(d.preview(100)));
    }
    rows.push(buttons(
        id,
        [
            (REVIEW, "Review and send"),
            (INBOX, "Keep draft"),
            (DISCARD, "Discard"),
        ],
    ));
    rows.push(Row::text(t(
        "Drafts stay in memory until you quit. Use webmail to forward or send attachments.",
    )));
    rows.push(buttons(id, [(WEBMAIL, "Webmail")]));
}

fn review_rows(client: &Client, index: usize, rows: &mut Vec<Row>) {
    let d = &client.draft;
    let id = client.account.id;
    let pages = d.pages();
    let page = index.min(pages.len() - 1);
    rows.push(Row::heading(t("Review full email")));
    rows.push(buttons(id, [(COMPOSE, "Back to editing")]));
    rows.push(Row::text(format!(
        "{}  {}\n{}  {}",
        t("From"),
        client.account.endpoint.email,
        t("To"),
        d.to
    )));
    if !d.cc.is_empty() {
        rows.push(Row::text(format!("{}  {}", t("CC"), d.cc)));
    }
    rows.push(Row::text(format!("{}  {}", t("Subject"), d.subject)));
    rows.push(Row::heading(format!(
        "{} · {} / {}",
        d.length(),
        page + 1,
        pages.len()
    )));
    rows.push(Row::text(pages[page]));
    if pages.len() > 1 {
        let mut nav = Vec::new();
        if page > 0 {
            nav.push((key(id, PREV), t("Previous")));
        }
        if page + 1 < pages.len() {
            nav.push((key(id, NEXT), t("Next")));
        }
        rows.push(Row::buttons(nav));
    }
    if let Some(error) = client.delivery {
        rows.push(Row::text(t(error.message())));
    }
    if !client.ready {
        rows.push(Row::text(status(client)));
    } else {
        rows.push(buttons(id, [(SEND, "Send entire message")]));
    }
}

fn reader_rows(client: &Client, reader: &Reader, rows: &mut Vec<Row>) {
    let header = &reader.header;
    let id = client.account.id;
    rows.push(buttons(id, [(INBOX, "Back to inbox"), (WEBMAIL, "Webmail")]));
    rows.push(Row::heading(subject(header)));
    rows.push(Row::text(format!("{}\n{}", header.sender, header.date)));
    if reader.busy {
        rows.push(Row::text(t("Loading…")));
    } else if header.unread {
        rows.push(buttons(id, [(REPLY, "Reply"), (SEEN, "Mark as read")]));
    } else {
        rows.push(buttons(id, [(REPLY, "Reply")]));
    }
    if let Some(error) = reader.error {
        rows.push(Row::text(t(error.message())));
        if !reader.busy {
            rows.push(buttons(id, [(READ_RETRY, "Retry")]));
        }
    }
    if let Some(file) = &reader.saved {
        rows.push(Row::item(
            key(0, SHOW),
            t("Show saved attachment"),
            file.to_string_lossy().into_owned(),
        ));
    }
    let Some(content) = reader.content.as_ref() else {
        return;
    };
    if let Some(warning) = content.warning {
        rows.push(Row::text(t(warning.message())));
    } else if content.blocks.is_empty() {
        rows.push(Row::text(t("No readable message text.")));
    }
    for (index, block) in content
        .blocks
        .iter()
        .enumerate()
        .skip(reader.page * BODY_PAGE)
        .take(BODY_PAGE)
    {
        use rich::Block::*;
        rows.push(match block {
            Text(value) => Row::text(value),
            Title(value) => Row::heading(value),
            Link(label, url) => Row::item(key(index as u32, VISIT), format!("↗  {label}"), url.as_str()),
            Remote(url) => Row::item(
                key(index as u32, IMAGE),
                t("Load remote image"),
                url.host_str().unwrap_or_default(),
            ),
            Embedded(_) => Row::item(
                key(index as u32, IMAGE),
                t("Show embedded image"),
                t("Load from this message"),
            ),
            Image(image) => Row::Image {
                id: 0,
                image: image.clone(),
                height: (image.height() as f32 * 360. / image.width() as f32).clamp(36., 220.),
            },
        });
    }
    if content.blocks.len() > BODY_PAGE {
        rows.push(Row::heading(format!(
            "{} / {}",
            reader.page + 1,
            content.blocks.len().div_ceil(BODY_PAGE)
        )));
        rows.push(buttons(id, [(PREV, "Previous"), (NEXT, "Next")]));
    }
    if !content.files.is_empty() {
        rows.push(Row::heading(format!(
            "{} · {}",
            t("Attachments"),
            content.files.len()
        )));
        for (i, part) in content.files.iter().enumerate() {
            let large = part.oversized(mime::FILE_LIMIT);
            let action = if large {
                key(id, WEBMAIL)
            } else {
                key(i as u32, SAVE)
            };
            rows.push(Row::item(
                action,
                &part.name,
                format!(
                    "{} · {}",
                    part.estimate(),
                    t(if large {
                        "Save in webmail"
                    } else {
                        "Save to Downloads"
                    })
                ),
            ));
        }
    }
    rows.push(buttons(id, [(INBOX, "Back to inbox")]));
}
