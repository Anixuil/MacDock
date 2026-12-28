//! Convert untrusted HTML to native content. No DOM, styles, active content,
//! web view or network access during parsing. Links and remote images are
//! inert until the user reviews the destination and confirms the action.
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use html5ever::tokenizer::{
    states::RawKind, BufferQueue, CharacterTokens, StartTag, Tag, TagToken, Token, TokenSink,
    TokenSinkResult, Tokenizer,
};
use tiny_skia::Pixmap;
use url::Url;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

use super::model::{clean, Fault, Result};

pub(super) const IMAGE_LIMIT: usize = 4 * 1024 * 1024;
const MAX_BLOCKS: usize = 2_048;

pub(super) enum Block {
    Title(String),
    Text(String),
    Link(String, Url),
    Remote(Url),
    Embedded(String),
    Image(Arc<Pixmap>),
}

fn url(raw: &str) -> Option<Url> {
    let raw = raw.trim();
    if raw.len() > 4096 || raw.chars().any(|c| c.is_control() || c == '\\') {
        return None;
    }
    let address = if raw.starts_with("//") {
        format!("https:{raw}")
    } else {
        raw.to_owned()
    };
    let url = Url::parse(&address).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn attribute<'a>(tag: &'a Tag, name: &str) -> Option<&'a str> {
    tag.attrs
        .iter()
        .find(|attr| &*attr.name.local == name)
        .map(|attr| attr.value.as_ref())
}

#[derive(Default)]
struct Layout {
    blocks: Vec<Block>,
    text: String,
    blocked: Vec<String>,
    heading: bool,
    link: Option<Url>,
    pre: bool,
    space: bool,
    ordered: Vec<u32>,
    cell: bool,
    truncated: bool,
}

impl Layout {
    fn add(&mut self, block: Block) {
        if self.blocks.len() >= MAX_BLOCKS {
            self.truncated = true;
        } else {
            self.blocks.push(block);
        }
    }

    fn flush(&mut self) {
        let mut s = std::mem::take(&mut self.text);
        self.space = false;
        if let Some(link) = self.link.take() {
            if s.trim().is_empty() {
                s = link.host_str().unwrap_or_default().to_owned();
            }
            self.add(Block::Link(clean(&s, 150), link));
        } else if !s.trim().is_empty() {
            if self.heading {
                self.add(Block::Title(s));
            } else {
                self.add(Block::Text(s));
            }
        }
    }

    fn chars(&mut self, s: &str) {
        for ch in s.chars() {
            if matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                continue;
            }
            if ch.is_whitespace() && !self.pre {
                self.space = !self.text.is_empty();
                continue;
            }
            if ch.is_control() && !matches!(ch, '\t' | '\n') {
                continue;
            }
            if self.space {
                self.text.push(' ');
                self.space = false;
            }
            self.text.push(ch);
            if self.text.len() >= 1800 {
                self.flush();
            }
        }
    }

    fn tag(&mut self, tag: Tag) -> TokenSinkResult<()> {
        let opening = tag.kind == StartTag;
        let name = tag.name.as_ref();
        let excluded = matches!(
            name,
            "script"
                | "style"
                | "head"
                | "title"
                | "form"
                | "iframe"
                | "button"
                | "textarea"
                | "select"
                | "object"
                | "svg"
                | "math"
                | "template"
                | "noscript"
                | "audio"
                | "video"
                | "canvas"
        );
        if excluded {
            if opening && !tag.self_closing {
                if self.blocked.len() >= 64 {
                    self.truncated = true;
                } else {
                    self.blocked.push(name.to_owned());
                }
                if name == "script" {
                    return TokenSinkResult::RawData(RawKind::ScriptData);
                }
                if name == "style" {
                    return TokenSinkResult::RawData(RawKind::Rawtext);
                }
            } else if !opening && self.blocked.last().is_some_and(|s| s == name) {
                self.blocked.pop();
            }
            return TokenSinkResult::Continue;
        }
        if !self.blocked.is_empty() {
            return TokenSinkResult::Continue;
        }
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                self.heading = opening;
            }
            "br" | "p" | "div" | "blockquote" | "section" | "hr" | "article" => self.flush(),
            "ol" | "ul" => {
                self.flush();
                if opening {
                    self.ordered.push(if name == "ol" { 1 } else { 0 });
                } else {
                    self.ordered.pop();
                }
            }
            "li" => {
                self.flush();
                if opening {
                    if let Some(n) = self.ordered.last_mut().filter(|n| **n > 0) {
                        self.text.push_str(&format!("{n}. "));
                        *n += 1;
                    } else {
                        self.text.push_str("• ");
                    }
                }
            }
            "tr" => {
                self.flush();
                self.cell = false;
            }
            "td" | "th" if opening => {
                if self.cell {
                    self.text.push_str("  │  ");
                }
                self.cell = true;
            }
            "pre" => {
                self.flush();
                self.pre = opening;
            }
            "a" => {
                self.flush();
                if opening && !tag.had_duplicate_attributes {
                    self.link = attribute(&tag, "href").and_then(url);
                }
            }
            "img" if opening && !tag.had_duplicate_attributes => {
                self.flush();
                let source = attribute(&tag, "src").unwrap_or_default().trim();
                if let Some(cid) = source
                    .strip_prefix("cid:")
                    .filter(|s| !s.is_empty() && s.len() <= 512)
                {
                    self.add(Block::Embedded(cid.trim_matches(['<', '>']).to_owned()));
                } else if let Some(link) = url(source) {
                    self.add(Block::Remote(link));
                } else if let Some(alt) = attribute(&tag, "alt") {
                    self.chars(alt);
                }
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

#[derive(Default)]
struct Sink(RefCell<Layout>);

impl TokenSink for Sink {
    type Handle = ();
    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        let mut state = self.0.borrow_mut();
        if state.truncated {
            return TokenSinkResult::Continue;
        }
        match token {
            CharacterTokens(text) if state.blocked.is_empty() => state.chars(&text),
            TagToken(tag) => return state.tag(tag),
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

pub(super) fn parse(text: &str, html: bool) -> Result<Vec<Block>> {
    let mut layout = if html {
        let input = BufferQueue::default();
        input.push_back(text.into());
        let parser = Tokenizer::new(Sink::default(), Default::default());
        let _ = parser.feed(&input);
        parser.end();
        parser.sink.0.into_inner()
    } else {
        let mut plain = Layout {
            pre: true,
            ..Default::default()
        };
        plain.chars(text);
        plain
    };
    layout.flush();
    if layout.truncated {
        return Err(Fault::BodyLimit);
    }
    Ok(layout.blocks)
}

pub(super) fn decode_image(bytes: &[u8]) -> Result<Arc<Pixmap>> {
    if bytes.len() > IMAGE_LIMIT
        || !(bytes.starts_with(b"\x89PNG\r\n\x1a\n")
            || bytes.starts_with(b"\xff\xd8\xff")
            || bytes.starts_with(b"GIF89a")
            || bytes.starts_with(b"GIF87a"))
    {
        return Err(Fault::Image);
    }
    crate::gfx::image_bytes(bytes, 720)
        .map(Arc::new)
        .ok_or(Fault::Image)
}

struct Web(*mut c_void);
impl Web {
    fn new(raw: *mut c_void) -> Result<Self> {
        if raw.is_null() {
            Err(Fault::Image)
        } else {
            Ok(Self(raw))
        }
    }
}
impl Drop for Web {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// Explicit user action only. No credentials, cookies, redirects, Referer,
/// automatic loading or execution of downloaded content.
pub(super) fn load_remote(url: &Url, cancelled: &AtomicBool) -> Result<Arc<Pixmap>> {
    let name = match url.host() {
        Some(url::Host::Domain(name))
            if name.contains('.') && !name.ends_with(".local") && !name.ends_with(".localhost") =>
        {
            name
        }
        _ => return Err(Fault::Image),
    };
    let (flags, port) = match url.scheme() {
        "https" => (WINHTTP_FLAG_SECURE, 443),
        "http" => (WINHTTP_OPEN_REQUEST_FLAGS(0), 80),
        _ => return Err(Fault::Image),
    };
    if url.port().is_some() || cancelled.load(Ordering::Acquire) {
        return Err(Fault::Image);
    }
    let path = HSTRING::from(&url[url::Position::BeforePath..url::Position::AfterQuery]);
    let host = HSTRING::from(name);
    let started = Instant::now();
    let mut bytes = Vec::new();
    unsafe {
        let session = Web::new(WinHttpOpen(
            w!("WinDock-Mail"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 5000, 5000, 5000, 8000).map_err(|_| Fault::Image)?;
        let connection = Web::new(WinHttpConnect(session.0, &host, port, 0))?;
        let request = Web::new(WinHttpOpenRequest(
            connection.0,
            w!("GET"),
            &path,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        ))?;
        let disabled = WINHTTP_DISABLE_AUTHENTICATION | WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS;
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&disabled.to_ne_bytes()),
        )
        .map_err(|_| Fault::Image)?;
        if cancelled.load(Ordering::Acquire) {
            return Err(Fault::Cancelled);
        }
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|_| Fault::Image)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| Fault::Image)?;
        let (mut code, mut size) = (0u32, 4u32);
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut code as *mut u32).cast()),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|_| Fault::Image)?;
        if code != 200 {
            return Err(Fault::Image);
        }
        let mut buf = [0u8; 8192];
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(Fault::Cancelled);
            }
            if started.elapsed() > Duration::from_secs(20) {
                return Err(Fault::TimedOut);
            }
            let mut count = 0;
            WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut count)
                .map_err(|_| Fault::Image)?;
            if count == 0 {
                break;
            }
            if bytes.len() + count as usize > IMAGE_LIMIT {
                return Err(Fault::Image);
            }
            bytes.extend_from_slice(&buf[..count as usize]);
        }
    }
    decode_image(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_only_produces_passive_native_content() {
        let blocks = parse(
            r#"<head><style>hidden</style></head><h1>A &amp; B</h1>
            <script>hidden</script><form><a href="https://wrong.example">hidden</a></form>
            <ol><li>one<li>two</ol><table><tr><td>first</td><td>second</td></tr></table>
            <a href="javascript:alert(1)">test</a><a href="https://example.org">safe</a>
            <img src="//example.org/remote.png"><img src="cid:id@example.org">
            <img src="file:///C:/private.png">"#,
            true,
        )
        .unwrap();
        assert!(matches!(&blocks[0], Block::Title(t) if t == "A & B"));
        assert_eq!(blocks.iter().filter(|b| matches!(b, Block::Link(..))).count(), 1);
        assert_eq!(
            blocks.iter().filter(|b| matches!(b, Block::Remote(..))).count(),
            1
        );
        assert!(blocks
            .iter()
            .any(|b| matches!(b, Block::Embedded(s) if s == "id@example.org")));
        assert!(blocks
            .iter()
            .any(|b| matches!(b, Block::Text(s) if s.contains("1. one"))));
        assert!(blocks
            .iter()
            .any(|b| matches!(b, Block::Text(s) if s.contains("first") && s.contains("second"))));
        assert!(!blocks
            .iter()
            .any(|b| matches!(b, Block::Text(s) if s.contains("hidden"))));
    }
}
