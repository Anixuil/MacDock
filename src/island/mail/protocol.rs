//! One TLS stream per active inbox. The bounded reader separates IMAP
//! literals from command lines, verifies response tags and never logs them.
//! imap-proto owns grammar parsing. No application callback sees raw traffic.
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use imap_proto::{
    AttributeValue as Attr, Capability, MailboxDatum, MessageSection, Response, ResponseCode, SectionPath,
    Status, StatusAttribute,
};
use native_tls::{Protocol, TlsConnector, TlsStream};

use super::mime::{Document, Part, Parts, FILE_LIMIT, TEXT_LIMIT, WIRE_LIMIT};
use super::model::{Draft, Endpoint, Fault, Header, Identity, Result, Secret, Snapshot, INBOX_LIMIT};
use super::rich::{self, IMAGE_LIMIT};

const TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_INTERVAL: Duration = Duration::from_secs(60);
const HEADER_LIMIT: usize = 64 * 1024;
const COMMAND_LIMIT: usize = 2 * 1024 * 1024;
const FRAME_LIMIT: usize = 1_024;

#[derive(Default)]
pub(super) struct Control {
    pub cancelled: AtomicBool,
    pub interrupt: AtomicBool,
    socket: Mutex<Option<TcpStream>>,
}

impl Control {
    pub fn stop(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Ok(mut socket) = self.socket.lock() {
            if let Some(s) = socket.take() {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
    }

    pub fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(Fault::Cancelled)
        } else {
            Ok(())
        }
    }
}

pub(super) struct Session<S> {
    stream: BufReader<S>,
    control: Arc<Control>,
    serial: u32,
    pub idle: bool,
}

pub(super) type Connection = Session<TlsStream<TcpStream>>;

/// Maximal payload per response is decided by the command before any
/// server-supplied literal length is used to reserve memory.
fn frame<R: BufRead>(reader: &mut R, budget: &mut usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut depth = 0usize;
    for _ in 0..FRAME_LIMIT {
        let start = data.len();
        let len = reader
            .by_ref()
            .take((*budget).min(512 * 1024) as u64)
            .read_until(b'\n', &mut data)?;
        if len == 0 {
            return Err(Fault::Connection);
        }
        *budget -= len;
        let line = data[start..]
            .strip_suffix(b"\r\n")
            .ok_or(Fault::InvalidResponse)?;
        // Bound parser nesting without inspecting literal payloads as grammar.
        let (mut quote, mut escape) = (false, false);
        for &c in line {
            if escape {
                escape = false;
                continue;
            }
            match c {
                b'\\' if quote => escape = true,
                b'"' => quote = !quote,
                b'(' if !quote => {
                    depth += 1;
                    if depth > 36 {
                        return Err(Fault::InvalidResponse);
                    }
                }
                b')' if !quote => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        let Some(prefix) = line.strip_suffix(b"}") else {
            return Ok(data);
        };
        let Some(offset) = prefix.iter().rposition(|&c| c == b'{') else {
            return Ok(data);
        };
        if quote || !data.starts_with(b"* ") {
            return Ok(data);
        }
        let number = &prefix[offset + 1..];
        if number.is_empty() || !number.iter().all(u8::is_ascii_digit) {
            return Ok(data);
        }
        let count = std::str::from_utf8(number)
            .ok()
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|n| *n <= *budget)
            .ok_or(Fault::InvalidResponse)?;
        *budget -= count;
        let at = data.len();
        data.resize(at + count, 0);
        reader.read_exact(&mut data[at..])?;
    }
    Err(Fault::InvalidResponse)
}

fn parse(bytes: &[u8]) -> Result<Response<'static>> {
    let (tail, r) = Response::parse(bytes).map_err(|_| Fault::InvalidResponse)?;
    if !tail.is_empty() {
        return Err(Fault::InvalidResponse);
    }
    Ok(r.into_owned())
}

fn quote(text: &str) -> Result<String> {
    if text.chars().any(char::is_control) {
        return Err(Fault::InvalidAccount);
    }
    Ok(format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"")))
}

fn uid(args: &[Attr<'_>]) -> Option<u32> {
    args.iter().find_map(|a| {
        if let Attr::Uid(n) = a {
            (*n > 0).then_some(*n)
        } else {
            None
        }
    })
}

fn section(args: &[Attr<'_>], expected: &SectionPath) -> Option<Vec<u8>> {
    args.iter().find_map(|a| match a {
        Attr::BodySection {
            section: Some(path),
            index: Some(0) | None,
            data: Some(raw),
        } if path == expected => Some(raw.to_vec()),
        _ => None,
    })
}

impl Connection {
    pub fn connect(endpoint: &Endpoint, secret: &Secret, control: Arc<Control>) -> Result<Self> {
        control.check()?;
        let addr = (endpoint.imap.as_str(), endpoint.port);
        let mut socket = None;
        for ip in addr.to_socket_addrs()?.take(4) {
            control.check()?;
            if let Ok(s) = TcpStream::connect_timeout(&ip, Duration::from_secs(6)) {
                socket = Some(s);
                break;
            }
        }
        let socket = socket.ok_or(Fault::Connection)?;
        socket.set_read_timeout(Some(TIMEOUT))?;
        socket.set_write_timeout(Some(TIMEOUT))?;
        *control.socket.lock().map_err(|_| Fault::Connection)? = Some(socket.try_clone()?);
        control.check()?;
        let connector = TlsConnector::builder()
            .min_protocol_version(Some(Protocol::Tlsv12))
            .build()
            .map_err(|_| Fault::Tls)?;
        let tls = connector
            .connect(&endpoint.imap, socket)
            .map_err(|_| Fault::Tls)?;
        let mut s = Session {
            stream: BufReader::new(tls),
            serial: 0,
            control,
            idle: false,
        };
        let mut budget = HEADER_LIMIT;
        let greeting = frame(&mut s.stream, &mut budget)?;
        if !matches!(
            parse(&greeting)?,
            Response::Data {
                status: Status::Ok,
                ..
            }
        ) {
            return Err(Fault::InvalidResponse);
        }
        s.control.check()?;
        let login = format!("LOGIN {} {}", quote(&endpoint.email)?, quote(secret.get()?)?);
        let result = s.command(&login);
        let mut bytes = login.into_bytes();
        bytes.fill(0);
        result.map_err(|e| {
            if e == Fault::Unsupported {
                Fault::Authentication
            } else {
                e
            }
        })?;
        let caps = s.command("CAPABILITY")?;
        let supported = |name: &str| {
            caps.iter().any(|r| match r {
                Response::Capabilities(items) => items
                    .iter()
                    .any(|item| matches!(item, Capability::Atom(value) if value.eq_ignore_ascii_case(name))),
                _ => false,
            })
        };
        if supported("ID") {
            match s.command("ID (\"name\" \"WinDock\")") {
                Ok(_) | Err(Fault::Unsupported) => {}
                Err(e) => return Err(e),
            }
        }
        s.idle = supported("IDLE");
        Ok(s)
    }

    /// IDLE waits are interruptible without turning every short socket timeout
    /// into a new login. A refusal switches only this account to polling.
    pub fn wait_idle(&mut self) -> Result<()> {
        self.begin("IDLE")?;
        let mut budget = COMMAND_LIMIT;
        let mut changed = false;
        for _ in 0..64 {
            let raw = frame(&mut self.stream, &mut budget)?;
            if raw.starts_with(b"+") {
                let start = Instant::now();
                self.stream
                    .get_ref()
                    .get_ref()
                    .set_read_timeout(Some(Duration::from_millis(350)))?;
                while !changed
                    && start.elapsed() < IDLE_INTERVAL
                    && !self.control.interrupt.load(Ordering::Acquire)
                {
                    self.control.check()?;
                    match self.stream.fill_buf() {
                        Ok([]) => return Err(Fault::Connection),
                        Ok(_) => break,
                        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                self.stream.get_ref().get_ref().set_read_timeout(Some(TIMEOUT))?;
                self.control.check()?;
                self.stream.get_mut().write_all(b"DONE\r\n")?;
                self.stream.get_mut().flush()?;
                self.collect(COMMAND_LIMIT)?;
                return Ok(());
            }
            if !raw.starts_with(b"* ") {
                self.idle = false;
                return Ok(());
            }
            changed = true;
        }
        Err(Fault::InvalidResponse)
    }
}

impl<S: Read + Write> Session<S> {
    fn begin(&mut self, command: &str) -> Result<()> {
        self.control.check()?;
        if command.contains(['\n', '\r', '\0']) {
            return Err(Fault::InvalidResponse);
        }
        self.serial = self.serial.wrapping_add(1);
        let out = self.stream.get_mut();
        write!(out, "W{} {command}\r\n", self.serial)?;
        out.flush()?;
        Ok(())
    }

    fn collect(&mut self, mut budget: usize) -> Result<Vec<Response<'static>>> {
        let mut replies = Vec::new();
        let start = Instant::now();
        for _ in 0..FRAME_LIMIT {
            self.control.check()?;
            if start.elapsed() > Duration::from_secs(60) {
                return Err(Fault::TimedOut);
            }
            let raw = frame(&mut self.stream, &mut budget)?;
            let parsed = parse(&raw)?;
            match parsed {
                Response::Done { tag, status, .. } => {
                    if tag.0 != format!("W{}", self.serial) {
                        return Err(Fault::InvalidResponse);
                    }
                    return if status == Status::Ok {
                        Ok(replies)
                    } else {
                        Err(Fault::Unsupported)
                    };
                }
                Response::Data {
                    status: Status::Bye, ..
                } => return Err(Fault::Connection),
                Response::Continue(_) => return Err(Fault::InvalidResponse),
                other => replies.push(other),
            }
        }
        Err(Fault::InvalidResponse)
    }

    fn command(&mut self, text: &str) -> Result<Vec<Response<'static>>> {
        self.begin(text)?;
        self.collect(COMMAND_LIMIT)
    }

    fn examine(&mut self, expected: Option<Identity>, write: bool) -> Result<(u32, u32, Option<u32>)> {
        let replies = self.command(if write { "SELECT INBOX" } else { "EXAMINE INBOX" })?;
        let (mut validity, mut count, mut next) = (None, None, None);
        for r in replies {
            match r {
                Response::MailboxData(MailboxDatum::Exists(n)) => count = Some(n),
                Response::Data { outcome, .. } => match outcome.code {
                    Some(ResponseCode::UidValidity(n)) => validity = Some(n),
                    Some(ResponseCode::UidNext(n)) => next = Some(n),
                    _ => {}
                },
                _ => {}
            }
        }
        let epoch = validity.filter(|v| *v != 0).ok_or(Fault::Changed)?;
        if expected.is_some_and(|key| key.validity != epoch || key.uid == 0) {
            return Err(Fault::Changed);
        }
        Ok((epoch, count.ok_or(Fault::InvalidResponse)?, next))
    }

    fn headers(&mut self, validity: u32, requested: &[u32]) -> Result<HashMap<u32, Header>> {
        let mut headers = HashMap::new();
        if requested.is_empty() {
            return Ok(headers);
        }
        let set = requested.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        let query = format!("UID FETCH {set} (UID BODY.PEEK[HEADER]<0.{HEADER_LIMIT}>)");
        for response in self.command(&query)? {
            if let Response::Fetch(_, args) = response {
                let Some(n) = uid(&args).filter(|uid| requested.contains(uid)) else {
                    continue;
                };
                let Some(raw) = section(&args, &SectionPath::Full(MessageSection::Header)) else {
                    continue;
                };
                if let Ok(h) = Header::parse(&raw, Identity { validity, uid: n }, false) {
                    headers.insert(n, h);
                }
            }
        }
        Ok(headers)
    }

    pub fn refresh(&mut self, previous: &Snapshot) -> Result<Snapshot> {
        for pass in 0..2 {
            let (validity, count, next) = self.examine(None, false)?;
            let mut uids = Vec::new();
            let mut seen = HashSet::new();
            if count > 0 {
                let low = count.saturating_sub(INBOX_LIMIT as u32) + 1;
                for response in self.command(&format!("FETCH {low}:{count} (UID FLAGS)"))? {
                    let Response::Fetch(number, args) = response else {
                        continue;
                    };
                    if !(low..=count).contains(&number) {
                        continue;
                    }
                    let Some(id) = uid(&args) else { continue };
                    let Some(flags) =
                        args.iter()
                            .find_map(|a| if let Attr::Flags(v) = a { Some(v) } else { None })
                    else {
                        continue;
                    };
                    if seen.insert(id) {
                        uids.push((id, !flags.iter().any(|v| v.eq_ignore_ascii_case("\\Seen"))));
                    }
                }
                uids.sort_by_key(|(id, _)| std::cmp::Reverse(*id));
                uids.truncate(INBOX_LIMIT);
            }
            let mut cached = previous
                .latest
                .iter()
                .filter(|h| h.identity.validity == validity)
                .map(|h| (h.identity.uid, h.clone()))
                .collect::<HashMap<_, _>>();
            let missing: Vec<_> = uids
                .iter()
                .filter_map(|(id, _)| (!cached.contains_key(id)).then_some(*id))
                .collect();
            cached.extend(self.headers(validity, &missing)?);
            let mut latest = Vec::new();
            for (id, unread) in uids {
                if let Some(mut header) = cached.remove(&id) {
                    header.unread = unread;
                    latest.push(header);
                }
            }
            let mut unread = None;
            let mut changed = false;
            for reply in self.command("STATUS INBOX (MESSAGES UNSEEN UIDNEXT UIDVALIDITY)")? {
                if let Response::MailboxData(MailboxDatum::Status { mailbox, status }) = reply {
                    if !mailbox.eq_ignore_ascii_case("INBOX") {
                        continue;
                    }
                    for item in status {
                        match item {
                            StatusAttribute::Unseen(n) => unread = Some(n),
                            StatusAttribute::Messages(n) => changed |= n != count,
                            StatusAttribute::UidNext(n) => changed |= next.is_some_and(|x| x != n),
                            StatusAttribute::UidValidity(n) if validity != n => return Err(Fault::Changed),
                            _ => {}
                        }
                    }
                }
            }
            if changed && pass == 0 {
                continue;
            }
            if count != 0 && latest.is_empty() {
                return Err(Fault::InvalidResponse);
            }
            return Ok(Snapshot {
                validity,
                latest,
                unread: unread.ok_or(Fault::InvalidResponse)?,
                uid_next: next,
            });
        }
        Err(Fault::Changed)
    }

    fn structure(&mut self, key: Identity) -> Result<Parts> {
        self.examine(Some(key), false)?;
        let responses = self.command(&format!("UID FETCH {} (UID BODYSTRUCTURE)", key.uid))?;
        for reply in responses {
            let Response::Fetch(_, args) = reply else { continue };
            if uid(&args) != Some(key.uid) {
                continue;
            }
            for arg in args {
                if let Attr::BodyStructure(body) = arg {
                    return Parts::select(&body);
                }
            }
        }
        Err(Fault::Missing)
    }

    fn payload(&mut self, key: Identity, part: &Part) -> Result<Vec<u8>> {
        if part.size == 0 {
            return Ok(Vec::new());
        }
        if part.size > WIRE_LIMIT {
            return Err(Fault::AttachmentLimit);
        }
        let query = format!(
            "UID FETCH {} (UID BODY.PEEK[{}]<0.{}>)",
            key.uid,
            part.section(),
            part.size
        );
        self.begin(&query)?;
        let path = SectionPath::Part(part.path.clone(), None);
        for reply in self.collect(part.size + HEADER_LIMIT)? {
            if let Response::Fetch(_, args) = reply {
                if uid(&args) == Some(key.uid) {
                    if let Some(raw) = section(&args, &path) {
                        if raw.len() != part.size {
                            return Err(Fault::InvalidResponse);
                        }
                        return Ok(raw);
                    }
                }
            }
        }
        Err(Fault::Missing)
    }

    pub fn read(&mut self, key: Identity) -> Result<Document> {
        let parts = self.structure(key)?;
        let mut warning = None;
        let blocks = if let Some(body) = parts.body {
            if body.size > TEXT_LIMIT {
                warning = Some(Fault::BodyLimit);
                Vec::new()
            } else {
                let data = self.payload(key, &body)?;
                match body.blocks(&data) {
                    Ok(blocks) => blocks,
                    Err(e) => {
                        warning = Some(e);
                        Vec::new()
                    }
                }
            }
        } else {
            Vec::new()
        };
        if blocks.is_empty() && parts.files.is_empty() {
            return Err(warning.unwrap_or(Fault::Unsupported));
        }
        Ok(Document {
            blocks,
            files: parts.files,
            warning,
        })
    }

    pub fn inline(&mut self, key: Identity, cid: &str) -> Result<Arc<tiny_skia::Pixmap>> {
        let part = self
            .structure(key)?
            .inline
            .into_iter()
            .find(|f| f.cid.as_deref() == Some(cid))
            .ok_or(Fault::Image)?;
        if part.oversized(IMAGE_LIMIT) || part.size > IMAGE_LIMIT * 2 {
            return Err(Fault::Image);
        }
        let data = self.payload(key, &part)?;
        rich::decode_image(&part.decode(&data, IMAGE_LIMIT)?)
    }

    pub fn save(&mut self, key: Identity, part: &Part, cancelled: &AtomicBool) -> Result<std::path::PathBuf> {
        let parts = self.structure(key)?;
        if !parts.files.contains(part) {
            return Err(Fault::Missing);
        }
        if part.oversized(FILE_LIMIT) {
            return Err(Fault::AttachmentLimit);
        }
        if cancelled.load(Ordering::Acquire) {
            return Err(Fault::Cancelled);
        }
        let data = self.payload(key, part)?;
        let bytes = part.decode(&data, FILE_LIMIT)?;
        self.control.check()?;
        if cancelled.load(Ordering::Acquire) {
            return Err(Fault::Cancelled);
        }
        super::mime::save(&part.name, &bytes)
    }

    pub fn reply(&mut self, key: Identity) -> Result<Draft> {
        self.examine(Some(key), false)?;
        let headers = self.headers(key.validity, &[key.uid])?;
        Draft::reply(headers.get(&key.uid).ok_or(Fault::Missing)?)
    }

    pub fn mark_read(&mut self, key: Identity) -> Result<()> {
        self.examine(Some(key), true)?;
        let store = self.command(&format!("UID STORE {} +FLAGS (\\Seen)", key.uid))?;
        let seen = |replies: &[Response<'_>]| {
            replies.iter().any(|r| {
            matches!(r, Response::Fetch(_, args) if uid(args) == Some(key.uid) &&
                args.iter().any(|a| matches!(a, Attr::Flags(flags) if flags.iter().any(|f| f.eq_ignore_ascii_case("\\Seen")))))
        })
        };
        if seen(&store) || seen(&self.command(&format!("UID FETCH {} (UID FLAGS)", key.uid))?) {
            Ok(())
        } else {
            Err(Fault::Unsupported)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mock {
        script: io::Cursor<Vec<u8>>,
        sent: Vec<u8>,
    }
    impl Read for Mock {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.script.read(out)
        }
    }
    impl Write for Mock {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.sent.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    fn session(script: &str) -> Session<Mock> {
        Session {
            stream: BufReader::new(Mock {
                script: io::Cursor::new(script.as_bytes().to_vec()),
                sent: vec![],
            }),
            control: Default::default(),
            serial: 0,
            idle: false,
        }
    }
    const START: &str =
        "* 1 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n* OK [UIDNEXT 11] next\r\nW1 OK ready\r\n";
    const ID: Identity = Identity { validity: 7, uid: 10 };

    #[test]
    fn mailbox_total_and_latest_are_independent_and_baseline_is_silent() {
        let header = "Subject: Mail\r\nFrom: from@example.org\r\n\r\n";
        let script = format!(
            "{START}* 1 FETCH (UID 10 FLAGS ())\r\nW2 OK fetched\r\n\
            * 1 FETCH (UID 10 BODY[HEADER]<0> {{{}}}\r\n{header})\r\nW3 OK headers\r\n\
            * STATUS INBOX (MESSAGES 1 UNSEEN 44 UIDNEXT 11 UIDVALIDITY 7)\r\nW4 OK status\r\n",
            header.len()
        );
        let mut s = session(&script);
        let snapshot = s.refresh(&Snapshot::default()).unwrap();
        assert_eq!(snapshot.latest.len(), 1);
        assert_eq!(snapshot.unread, 44);
        assert!(snapshot.arrived_since(&Snapshot::default()).is_none());
        assert!(snapshot.arrived_since(&snapshot).is_none());
        let sent = String::from_utf8_lossy(&s.stream.get_ref().sent);
        assert!(sent.contains("BODY.PEEK[HEADER]") && !sent.contains("STORE"));
    }

    #[test]
    fn reading_does_not_download_attachments_or_mark_seen() {
        let script = format!("{START}* 1 FETCH (UID 10 BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 4 1)\
            (\"APPLICATION\" \"PDF\" NIL NIL NIL \"BASE64\" 999 NIL (\"ATTACHMENT\" (\"FILENAME\" \"doc.pdf\"))) \"MIXED\"))\r\n\
            W2 OK parts\r\n* 1 FETCH (UID 10 BODY[1]<0> {{4}}\r\ntest)\r\nW3 OK text\r\n");
        let mut s = session(&script);
        let doc = s.read(ID).unwrap();
        assert_eq!(doc.files[0].name, "doc.pdf");
        let sent = String::from_utf8_lossy(&s.stream.get_ref().sent);
        assert!(sent.contains("EXAMINE") && sent.contains("BODY.PEEK[1]"));
        assert!(!sent.contains("PEEK[2]") && !sent.contains("STORE"));
    }

    #[test]
    fn changed_uidvalidity_and_malformed_replies_fail_closed() {
        let mut stale = session(START);
        assert_eq!(
            stale.mark_read(Identity { validity: 4, uid: 10 }),
            Err(Fault::Changed)
        );
        assert!(!String::from_utf8_lossy(&stale.stream.get_ref().sent).contains("STORE"));
        assert!(session("W9 OK wrong\r\n").command("NOOP").is_err());
        assert!(session("* 1 FETCH (BODY[1] {4000000000}\r\n")
            .command("NOOP")
            .is_err());
        assert!(session("* 1 FETCH (BODY[1] {24}\r\nshort")
            .command("NOOP")
            .is_err());
        assert!(quote("abc\r\nbad").is_err());
    }

    #[test]
    fn server_must_confirm_seen_on_the_matching_uid() {
        let response = format!("{START}* 1 FETCH (UID 10 FLAGS (\\Seen))\r\nW2 OK stored\r\n");
        let mut accepted = session(&response);
        assert!(accepted.mark_read(ID).is_ok());
        let sent = String::from_utf8_lossy(&accepted.stream.get_ref().sent);
        assert!(sent.contains("SELECT INBOX") && sent.contains("UID STORE 10 +FLAGS (\\Seen)"));
        let ignored = format!(
            "{START}* 1 FETCH (UID 11 FLAGS (\\Seen))\r\nW2 OK stored\r\n\
            * 1 FETCH (UID 10 FLAGS ())\r\nW3 OK checked\r\n"
        );
        assert_eq!(session(&ignored).mark_read(ID), Err(Fault::Unsupported));
    }

    #[test]
    fn a_large_text_part_does_not_hide_or_fetch_unrelated_attachments() {
        let script = format!("{START}* 1 FETCH (UID 10 BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 600000 55)\
            (\"APPLICATION\" \"PDF\" NIL NIL NIL \"BASE64\" 80 NIL (\"ATTACHMENT\" (\"FILENAME\" \"doc.pdf\"))) \"MIXED\"))\r\n\
            W2 OK parts\r\n");
        let mut s = session(&script);
        let doc = s.read(ID).unwrap();
        assert_eq!(doc.warning, Some(Fault::BodyLimit));
        assert_eq!(doc.files[0].name, "doc.pdf");
        assert!(!String::from_utf8_lossy(&s.stream.get_ref().sent).contains("BODY.PEEK"));
    }

    #[test]
    fn empty_inbox_and_reusable_header_cache_issue_no_payload_request() {
        let empty = format!(
            "{}* STATUS INBOX (MESSAGES 0 UNSEEN 0 UIDNEXT 11 UIDVALIDITY 7)\r\nW2 OK status\r\n",
            START.replace("1 EXISTS", "0 EXISTS")
        );
        let mut first = session(&empty);
        assert!(first.refresh(&Snapshot::default()).unwrap().latest.is_empty());
        assert!(!String::from_utf8_lossy(&first.stream.get_ref().sent).contains("FETCH"));
        let previous = Snapshot {
            validity: 7,
            unread: 1,
            uid_next: Some(11),
            latest: vec![Header::parse(b"Subject: cache\r\n\r\n", ID, true).unwrap()],
        };
        let mut second = session(&format!(
            "{START}* 1 FETCH (UID 10 FLAGS (\\Seen))\r\nW2 OK flags\r\n\
            * STATUS INBOX (MESSAGES 1 UNSEEN 0 UIDNEXT 11 UIDVALIDITY 7)\r\nW3 OK status\r\n"
        ));
        let snap = second.refresh(&previous).unwrap();
        assert_eq!(snap.latest[0].subject, "cache");
        assert!(!snap.latest[0].unread);
        assert!(!String::from_utf8_lossy(&second.stream.get_ref().sent).contains("BODY.PEEK"));
    }
}
