//! Mail settings never go through the general preference/export machinery.
//! The account list is sealed for this Windows user. Authorization codes
//! remain individually protected even in the UI thread's in-memory copy.
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use lettre::message::{header::ContentType, Mailbox};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{Address, Message, SmtpTransport, Transport};
use mailparse::MailHeaderMap;
use serde_json::{json, Value};

use crate::island::tools::{protect, Record};

pub(super) const MAX_ACCOUNTS: usize = 5;
pub(super) const INBOX_LIMIT: usize = 20;
pub(super) type Result<T> = std::result::Result<T, Fault>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fault {
    InvalidAccount,
    Secret,
    Authentication,
    Connection,
    Tls,
    TimedOut,
    InvalidResponse,
    Changed,
    Missing,
    BodyLimit,
    AttachmentLimit,
    SaveFailed,
    Unsupported,
    InvalidRecipient,
    InvalidDraft,
    Rejected,
    Uncertain,
    Busy,
    Cancelled,
    Image,
    WorkerStopped,
    Disconnected,
}

impl Fault {
    pub fn message(self) -> &'static str {
        use Fault::*;
        match self {
            InvalidAccount => "Check the email address and TLS server name.",
            Secret => "Enter a valid app authorization code.",
            Authentication => "Check the authorization code and enable IMAP with your provider.",
            Connection => "Cannot reach this mail server.",
            Tls => "A secure connection could not be verified.",
            TimedOut => "The mail server did not respond in time.",
            InvalidResponse => "Unexpected mail server response. Try webmail.",
            Changed => "The inbox changed. Refresh before opening this message.",
            Missing => "Message or attachment no longer available.",
            BodyLimit => "Message text exceeds 512 KiB. Open webmail.",
            AttachmentLimit => "Attachments over 25 MiB must be saved from webmail.",
            SaveFailed => "Could not save the attachment. Check your Downloads folder.",
            Unsupported => "This message format requires webmail.",
            InvalidRecipient => "Check the addresses. Use up to 20 recipients including CC.",
            InvalidDraft => "Use a single-line subject up to 500 characters and a text body up to 200 KiB.",
            Rejected => "The server rejected the message. Your draft has been kept.",
            Uncertain => "Delivery is uncertain. Check webmail before sending again. No automatic retry.",
            Busy => "A mail operation is already in progress.",
            Cancelled => "Mail operation cancelled.",
            Image => "Cannot display this image. Open webmail.",
            WorkerStopped => "The inbox worker stopped unexpectedly.",
            Disconnected => "Too many interruptions. Pause and resume this account to reconnect.",
        }
    }
}

impl From<std::io::Error> for Fault {
    fn from(e: std::io::Error) -> Self {
        use std::io::ErrorKind;
        if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
            Self::TimedOut
        } else {
            Self::Connection
        }
    }
}

pub(super) struct Secret(Vec<u8>);

impl Secret {
    pub fn enter(text: String) -> Result<Self> {
        let code = Self(text.into_bytes());
        code.get()?;
        Ok(code)
    }
    pub fn get(&self) -> Result<&str> {
        let text = std::str::from_utf8(&self.0).map_err(|_| Fault::Secret)?;
        if text.trim().is_empty() || text.len() > 2048 || text.chars().any(char::is_control) {
            return Err(Fault::Secret);
        }
        Ok(text)
    }
    pub fn seal(&self) -> Result<Arc<Vec<u8>>> {
        protect(&self.0, true).map(Arc::new).ok_or(Fault::Secret)
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // The original, short-lived authorization buffer is never logged.
            unsafe {
                std::ptr::write_volatile(byte, 0);
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Endpoint {
    pub email: String,
    pub imap: String,
    pub port: u16,
    pub smtp: String,
    pub webmail: String,
}

fn valid_domain(host: &str) -> bool {
    host.len() <= 253
        && host.contains('.')
        && host.parse::<std::net::IpAddr>().is_err()
        && host.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

impl Endpoint {
    pub fn parse(email: &str, server: &str) -> Result<Self> {
        let email = email.trim();
        let parsed: Address = email.parse().map_err(|_| Fault::InvalidAccount)?;
        if !email.is_ascii()
            || email.len() > 254
            || !valid_domain(parsed.domain())
            || email
                .chars()
                .any(|c| c.is_control() || matches!(c, '"' | '\\' | ' '))
        {
            return Err(Fault::InvalidAccount);
        }
        let domain = match parsed.domain().to_ascii_lowercase().as_str() {
            "qq.com" | "foxmail.com" => "qq.com".to_owned(),
            other => other.to_owned(),
        };
        let (imap, port) = if server.trim().is_empty() {
            (format!("imap.{domain}"), 993)
        } else if let Some((host, port)) = server.trim().split_once(':') {
            let port = port
                .parse::<u16>()
                .ok()
                .filter(|&n| n != 0)
                .ok_or(Fault::InvalidAccount)?;
            (host.to_ascii_lowercase(), port)
        } else {
            (server.trim().to_ascii_lowercase(), 993)
        };
        if !valid_domain(&imap) {
            return Err(Fault::InvalidAccount);
        }
        let smtp = format!("smtp.{}", imap.strip_prefix("imap.").unwrap_or(&domain));
        if !valid_domain(&smtp) {
            return Err(Fault::InvalidAccount);
        }
        Ok(Self {
            email: email.to_string(),
            imap,
            port,
            smtp,
            webmail: format!("https://mail.{domain}/"),
        })
    }
}

#[derive(Clone)]
pub(super) struct Account {
    pub id: u32,
    pub endpoint: Endpoint,
    pub paused: bool,
    pub sealed: Arc<Vec<u8>>,
}

impl Account {
    pub fn secret(&self) -> Result<Secret> {
        let secret = Secret(protect(&self.sealed, false).ok_or(Fault::Authentication)?);
        secret.get().map_err(|_| Fault::Authentication)?;
        Ok(secret)
    }
}

#[derive(Clone, Default)]
pub(super) struct Vault {
    pub accounts: Vec<Account>,
}

impl Record for Vault {
    const NAME: &'static str = "mail-accounts.dpapi";
    const LIMIT: usize = 512 * 1024;

    fn encode(&self) -> Option<Vec<u8>> {
        let saved = self.accounts.iter().map(|a| json!({
            "id":a.id,"email":a.endpoint.email,"server":format!("{}:{}",a.endpoint.imap,a.endpoint.port),
            "paused":a.paused,"token":a.sealed.as_ref()
        })).collect::<Vec<_>>();
        let bytes = serde_json::to_vec(&json!({"version":1,"accounts":saved})).ok()?;
        protect(&bytes, true)
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let v: Value = serde_json::from_slice(&protect(bytes, false)?).ok()?;
        if v["version"].as_u64()? != 1 {
            return None;
        }
        let mut vault = Vault::default();
        let mut ids = HashSet::new();
        let mut emails = HashSet::new();
        for row in v["accounts"].as_array()? {
            let id = u32::try_from(row["id"].as_u64()?).ok()?;
            let endpoint = Endpoint::parse(row["email"].as_str()?, row["server"].as_str()?).ok()?;
            let token: Vec<u8> = serde_json::from_value(row["token"].clone()).ok()?;
            if id == 0
                || id > 0x00ff_ffff
                || !ids.insert(id)
                || vault.accounts.len() >= MAX_ACCOUNTS
                || !emails.insert(endpoint.email.to_ascii_lowercase())
                || token.is_empty()
                || token.len() > 8192
            {
                return None;
            }
            vault.accounts.push(Account {
                id,
                endpoint,
                paused: row["paused"].as_bool()?,
                sealed: Arc::new(token),
            });
        }
        Some(vault)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Identity {
    pub validity: u32,
    pub uid: u32,
}

#[derive(Clone, Debug)]
pub(super) struct Header {
    pub identity: Identity,
    pub unread: bool,
    pub subject: String,
    pub sender: String,
    pub date: String,
    pub reply_to: String,
    pub message_id: Option<String>,
    pub references: Vec<String>,
}

pub(super) fn clean(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .take(limit)
        .collect::<String>()
        .trim()
        .to_string()
}

fn message_id(s: &str) -> Option<String> {
    let s = s.trim();
    let address = s.strip_prefix('<')?.strip_suffix('>')?;
    (address.contains('@')
        && s.len() <= 255
        && address
            .bytes()
            .all(|c| c.is_ascii_graphic() && !matches!(c, b'<' | b'>')))
    .then(|| s.to_owned())
}

impl Header {
    pub fn parse(raw: &[u8], identity: Identity, unread: bool) -> Result<Self> {
        let (headers, _) = mailparse::parse_headers(raw).map_err(|_| Fault::InvalidResponse)?;
        let field = |name| headers.get_first_value(name).unwrap_or_default();
        let reply_to = ["Reply-To", "From"]
            .iter()
            .find_map(|name| {
                let h = headers.get_first_header(name)?;
                let addr = mailparse::addrparse_header(h).ok()?.extract_single_info()?.addr;
                addr.parse::<Address>().ok().map(|_| addr)
            })
            .unwrap_or_default();
        let message_id = message_id(&field("Message-ID"));
        let references = field("References")
            .split_whitespace()
            .filter_map(self::message_id)
            .take(32)
            .collect();
        Ok(Self {
            identity,
            unread,
            subject: clean(&field("Subject"), 500),
            sender: clean(&field("From"), 400),
            date: clean(&field("Date"), 128),
            reply_to,
            message_id,
            references,
        })
    }
}

#[derive(Clone, Default)]
pub(super) struct Snapshot {
    pub validity: u32,
    pub unread: u32,
    pub latest: Vec<Header>,
    pub uid_next: Option<u32>,
}

impl Snapshot {
    pub fn arrived_since(&self, previous: &Self) -> Option<&Header> {
        if self.validity == 0 || self.validity != previous.validity {
            return None;
        }
        let floor = previous
            .latest
            .iter()
            .map(|h| h.identity.uid)
            .max()
            .or_else(|| previous.uid_next.map(|n| n.saturating_sub(1)))
            .unwrap_or(0);
        self.latest.iter().find(|h| h.unread && h.identity.uid > floor)
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Draft {
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub body: String,
    reply: Option<String>,
    references: Vec<String>,
}

fn addresses(input: &str) -> Result<Vec<Address>> {
    if input.len() > 8192 || input.contains(['\r', '\n', '\0']) {
        return Err(Fault::InvalidRecipient);
    }
    input
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '，' | '；'))
        .filter(|s| !s.is_empty())
        .map(|s| s.parse().map_err(|_| Fault::InvalidRecipient))
        .collect()
}

impl Draft {
    pub fn length(&self) -> String {
        format!(
            "{} {} · {} B",
            self.body.chars().count(),
            crate::i18n::t("characters"),
            self.body.len()
        )
    }

    /// A confirmation preview is deliberately short. Retain line breaks,
    /// explicitly mark omissions, and pair it with the full size.
    pub fn preview(&self, limit: usize) -> String {
        let mut text = self.body.chars();
        let mut preview: String = text.by_ref().take(limit).collect();
        if text.next().is_some() {
            preview.push('…');
        }
        preview
    }

    /// Small enough for the native text renderer's line cap. The slices
    /// concatenate to the exact submitted text, including blank lines.
    pub fn pages(&self) -> Vec<&str> {
        let mut pages = Vec::new();
        let (mut from, mut count, mut lines) = (0, 0, 0);
        let mut after_cr = false;
        for (offset, ch) in self.body.char_indices() {
            if (count >= 800 || lines >= 80) && !(after_cr && ch == '\n') {
                pages.push(&self.body[from..offset]);
                from = offset;
                count = 0;
                lines = 0;
            }
            count += 1;
            if ch == '\n' {
                lines += 1;
            }
            after_cr = ch == '\r';
        }
        pages.push(&self.body[from..]);
        pages
    }

    pub fn reply(h: &Header) -> Result<Self> {
        if h.reply_to.is_empty() {
            return Err(Fault::InvalidRecipient);
        }
        let mut subject = h.subject.clone();
        if !subject.to_ascii_lowercase().starts_with("re:") {
            subject.insert_str(0, "Re: ");
        }
        let mut references = h.references.clone();
        if let Some(msg) = &h.message_id {
            if references.last() != Some(msg) {
                references.push(msg.clone());
            }
        }
        Ok(Self {
            to: h.reply_to.clone(),
            subject,
            reply: h.message_id.clone(),
            references,
            ..Self::default()
        })
    }

    pub fn message(&self, account: &Endpoint) -> Result<Message> {
        let (to, cc) = (addresses(&self.to)?, addresses(&self.cc)?);
        if to.is_empty() || to.len() + cc.len() > 20 {
            return Err(Fault::InvalidRecipient);
        }
        if self.subject.chars().count() > 500
            || self.subject.chars().any(char::is_control)
            || self.body.trim().is_empty()
            || self.body.len() > 200 * 1024
            || self.body.contains('\0')
        {
            return Err(Fault::InvalidDraft);
        }
        let from = account.email.parse().map_err(|_| Fault::InvalidAccount)?;
        let mut builder = Message::builder()
            .from(Mailbox::new(None, from))
            .subject(&self.subject)
            .header(ContentType::TEXT_PLAIN);
        for addr in to {
            builder = builder.to(Mailbox::new(None, addr));
        }
        for addr in cc {
            builder = builder.cc(Mailbox::new(None, addr));
        }
        if let Some(parent) = &self.reply {
            builder = builder
                .in_reply_to(parent.to_owned())
                .references(self.references.join(" "));
        }
        builder.body(self.body.clone()).map_err(|_| Fault::InvalidDraft)
    }
}

/// Invoked exactly once per confirmed user action. An ambiguous connection
/// loss after DATA must never enqueue a second delivery.
pub(super) fn submit(account: &Account, draft: &Draft) -> Result<()> {
    let message = draft.message(&account.endpoint)?;
    let secret = account.secret()?;
    let credentials = Credentials::new(account.endpoint.email.clone(), secret.get()?.to_owned());
    let transport = SmtpTransport::relay(&account.endpoint.smtp)
        .map_err(|_| Fault::Tls)?
        .port(465)
        .timeout(Some(Duration::from_secs(18)))
        .credentials(credentials)
        .build();
    match transport.send(&message) {
        Ok(response) if response.is_positive() => Ok(()),
        Err(e) if e.is_permanent() || e.is_transient() => Err(Fault::Rejected),
        Err(e) if e.is_tls() => Err(Fault::Tls),
        _ => Err(Fault::Uncertain),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ADDRESS: &str = "sender@example.org";

    #[test]
    fn only_domain_endpoints_can_receive_credentials() {
        let qq = Endpoint::parse("me@foxmail.com", "imap.qq.com:9993").unwrap();
        assert_eq!(qq.port, 9993);
        assert_eq!(qq.smtp, "smtp.qq.com");
        assert_eq!(qq.webmail, "https://mail.qq.com/");
        for invalid in [
            "http://example.org",
            "x@sample.org",
            "imap.example.org:0",
            "host\n.domain",
            "imap.example.org/path",
            "127.0.0.1",
        ] {
            assert!(Endpoint::parse(ADDRESS, invalid).is_err());
        }
        assert!(Secret::enter("not-a-code\r\n".into()).is_err());
    }

    #[test]
    fn short_previews_mark_truncation_and_full_review_preserves_every_character() {
        let mut d = Draft::default();
        d.body = format!("第一行\r\n下一行🙂\n{}end", "abc🙂\r\n".repeat(1200));
        let preview = d.preview(140);
        assert!(preview.starts_with("第一行\r\n下一行🙂\n") && preview.ends_with('…'));
        let pages = d.pages();
        assert!(pages.len() > 1);
        assert!(pages.iter().all(|p| p.lines().count() <= 81));
        assert_eq!(pages.concat(), d.body);
        d.body = format!("{}\r\n{}end", "a".repeat(799), "\n".repeat(200));
        assert!(d
            .pages()
            .iter()
            .all(|p| p.lines().count() <= 81 && !p.ends_with('\r')));
        assert_eq!(d.pages().concat(), d.body);
        d.body = "exactly".into();
        assert_eq!(d.preview(7), "exactly");
    }

    #[test]
    fn reply_and_recipient_limits_use_only_synthetic_headers() {
        let raw = b"Subject: =?UTF-8?B?5L2g5aW9?=\r\nFrom: Old <from@example.org>\r\nReply-To: test@example.org\r\nMessage-ID: <id@example.org>\r\nReferences: <first@example.org>\r\n\r\n";
        let h = Header::parse(raw, Identity { validity: 1, uid: 7 }, true).unwrap();
        let mut d = Draft::reply(&h).unwrap();
        assert_eq!(d.to, "test@example.org");
        assert_eq!(d.subject, "Re: 你好");
        d.body = "A synthetic reply".into();
        d.cc = "other@example.org；second@example.org".into();
        let endpoint = Endpoint::parse(ADDRESS, "").unwrap();
        let bytes = d.message(&endpoint).unwrap().formatted();
        let raw = String::from_utf8_lossy(&bytes);
        assert!(raw.contains("In-Reply-To: <id@example.org>"));
        assert!(raw.contains("References: <first@example.org> <id@example.org>"));
        d.cc = "a@example.org ".repeat(20);
        assert!(matches!(d.message(&endpoint), Err(Fault::InvalidRecipient)));
        d.cc.clear();
        d.subject = "bad\r\nCc: test@example.org".into();
        assert!(matches!(d.message(&endpoint), Err(Fault::InvalidDraft)));
    }
}
