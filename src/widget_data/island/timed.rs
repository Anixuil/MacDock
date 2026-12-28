//! Local TTML uses the same millisecond timeline as LRC. No URL/file APIs
//! are used here. The media worker owns both the input text and its COM apartment.
use std::{collections::HashSet, sync::Arc};
use windows::{
    core::{Interface, HSTRING},
    Data::Xml::Dom::{IXmlNode, NodeType, XmlDocument, XmlLoadSettings},
};

const MAX_BYTES: usize = 512 * 1024;
const MAX_DEPTH: u32 = 24;
const MAX_NODES: usize = 48_000;
const MAX_LINES: usize = 2_000;
const MAX_CHARS: usize = 128;
const DAY: u64 = 86_400_000;

/// Use integer arithmetic so timestamps expressed in different units line up.
fn integer(text: &str) -> Option<u64> {
    if text.is_empty() || text.len() > 12 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn decimal(text: &str, scale: u64, clock: bool) -> Option<u64> {
    let (whole, fraction) = match text.split_once('.') {
        Some((left, right)) => {
            if right.len() > 9 {
                return None;
            }
            let divisor = 10u64.pow(right.len() as u32);
            (left, (integer(right)? * scale + divisor / 2) / divisor)
        }
        None => (text, 0),
    };
    let value = integer(whole)?;
    if clock && (whole.len() > 2 || value >= 60) {
        return None;
    }
    value.checked_mul(scale)?.checked_add(fraction)
}

fn timecode(input: &str) -> Option<u64> {
    let s = input.trim();
    if s.len() > 32 {
        return None;
    }
    let millis = if let Some(value) = s.strip_suffix("ms") {
        decimal(value, 1, false)?
    } else if let Some(value) = s.strip_suffix('s') {
        decimal(value, 1000, false)?
    } else {
        let (minutes, seconds) = s.rsplit_once(':')?;
        let offset = if let Some((hh, mm)) = minutes.split_once(':') {
            let h = integer(hh)?;
            let m = integer(mm)?;
            if h >= 24 || m >= 60 || mm.len() > 2 {
                return None;
            }
            h * 60 + m
        } else {
            integer(minutes)?
        };
        if offset >= 1440 {
            return None;
        }
        offset * 60_000 + decimal(seconds, 1000, true)?
    };
    (millis < DAY).then_some(millis)
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

#[derive(Default)]
struct Attributes {
    begin: Option<String>,
    translation: bool,
}

fn attributes(node: &IXmlNode) -> Option<Attributes> {
    let mut data = Attributes::default();
    let list = node.Attributes().ok()?;
    let count = list.Length().ok()?;
    if count > 64 {
        return None;
    }
    for i in 0..count {
        let attr = list.Item(i).ok()?;
        let name = attr.NodeName().ok()?.to_string();
        if name == "xmlns" || name.starts_with("xmlns:") {
            continue;
        }
        match local(&name) {
            "src" | "href" | "base" | "schemaLocation" | "noNamespaceSchemaLocation" => return None,
            "begin" if name == "begin" => data.begin = Some(attr.InnerText().ok()?.to_string()),
            "role" => {
                data.translation = attr
                    .InnerText()
                    .ok()?
                    .to_string()
                    .split_whitespace()
                    .any(|s| matches!(s, "x-translation" | "translation"))
            }
            _ => {}
        }
    }
    Some(data)
}

#[derive(Default)]
struct Paragraph {
    begin: Option<u64>,
    split: [String; 2],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Body,
    Words(usize),
    Ignored,
}

#[derive(Default)]
struct Parser {
    nodes: usize,
    paragraph: Option<Paragraph>,
    lines: Vec<(u64, String)>,
    seen: HashSet<(u64, String)>,
}

impl Parser {
    fn finish(&mut self) -> Option<()> {
        let p = self.paragraph.take()?;
        let Some(stamp) = p.begin else { return Some(()) };
        for group in p.split {
            // U+0000 is not legal XML, and is only inserted internally for <br/>.
            for part in group.split('\0') {
                if self.lines.len() >= MAX_LINES {
                    return Some(());
                }
                let mut value = String::new();
                let mut space = false;
                for ch in part.chars() {
                    if ch.is_whitespace() {
                        space = !value.is_empty();
                        continue;
                    }
                    if ch.is_control() {
                        continue;
                    }
                    if space {
                        value.push(' ');
                        space = false;
                    }
                    value.push(ch);
                    if value.len() >= MAX_CHARS * 4 {
                        break;
                    }
                }
                let value: String = value.chars().take(MAX_CHARS).collect();
                let value = value.trim_end();
                if !value.is_empty() && self.seen.insert((stamp, value.to_owned())) {
                    self.lines.push((stamp, value.to_owned()));
                }
            }
        }
        Some(())
    }

    fn walk(&mut self, node: &IXmlNode, depth: u32, scope: Scope) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let list = node.ChildNodes().ok()?;
        let count = list.Length().ok()? as usize;
        self.nodes = self.nodes.checked_add(count)?;
        if self.nodes > MAX_NODES {
            return None;
        }
        for i in 0..count {
            let child = list.Item(i as u32).ok()?;
            match child.NodeType().ok()? {
                NodeType::TextNode | NodeType::DataSectionNode => {
                    if let Scope::Words(index) = scope {
                        let paragraph = self.paragraph.as_mut()?;
                        paragraph.split[index].push_str(&child.InnerText().ok()?.to_string());
                    }
                }
                NodeType::CommentNode => {}
                NodeType::ElementNode => {
                    let full_name = child.NodeName().ok()?.to_string();
                    let tag = local(&full_name);
                    let attr = attributes(&child)?;
                    let next = match (scope, tag) {
                        (_, "include") => return None,
                        (Scope::Body, "body" | "div") => Scope::Body,
                        (Scope::Body, "p") => {
                            let stamp = attr.begin.as_deref().and_then(timecode);
                            // An explicitly malformed time must not put a line at zero.
                            if attr.begin.is_some() && stamp.is_none() {
                                Scope::Ignored
                            } else {
                                self.paragraph = Some(Paragraph {
                                    begin: stamp,
                                    ..Paragraph::default()
                                });
                                Scope::Words(0)
                            }
                        }
                        (Scope::Words(index), "span") => {
                            let p = self.paragraph.as_mut()?;
                            if p.begin.is_none() {
                                p.begin = attr.begin.as_deref().and_then(timecode);
                            }
                            Scope::Words(if attr.translation { 1 } else { index })
                        }
                        (Scope::Words(index), "br") => {
                            self.paragraph.as_mut()?.split[index].push('\0');
                            Scope::Ignored
                        }
                        _ => Scope::Ignored,
                    };
                    self.walk(&child, depth + 1, next)?;
                    if scope == Scope::Body && tag == "p" && matches!(next, Scope::Words(_)) {
                        self.finish()?;
                    }
                }
                // No entity references, processing instructions or document types.
                _ => return None,
            }
        }
        Some(())
    }
}

fn load(text: &str) -> Option<Vec<(u64, String)>> {
    if text.is_empty()
        || text.len() > MAX_BYTES
        || text.contains('\0')
        || text.bytes().filter(|&b| b == b'<').count() > MAX_NODES / 2
        || text.contains("<!DOCTYPE")
        || text.contains("<!ENTITY")
    {
        return None;
    }
    let text = text.trim_start_matches('\u{feff}').trim();
    let body = if text.starts_with("<?xml") && text.as_bytes().get(5).is_some_and(u8::is_ascii_whitespace) {
        text.split_once("?>")?.1
    } else {
        text
    };
    if body.contains("<?") {
        return None;
    }
    let limits = XmlLoadSettings::new().ok()?;
    limits.SetProhibitDtd(true).ok()?;
    limits.SetResolveExternals(false).ok()?;
    limits.SetValidateOnParse(false).ok()?;
    limits.SetMaxElementDepth(MAX_DEPTH).ok()?;
    limits.SetElementContentWhiteSpace(true).ok()?;
    let doc = XmlDocument::new().ok()?;
    doc.LoadXmlWithSettings(&HSTRING::from(text), &limits).ok()?;
    let root: IXmlNode = doc.DocumentElement().ok()?.cast().ok()?;
    if local(&root.NodeName().ok()?.to_string()) != "tt" {
        return None;
    }
    attributes(&root)?;
    let mut parser = Parser::default();
    parser.walk(&root, 1, Scope::Body)?;
    // Stable ordering preserves source order for two languages sharing a stamp.
    parser.lines.sort_by_key(|(ms, _)| *ms);
    Some(parser.lines)
}

pub(super) fn parse(text: &str) -> super::Lines {
    Arc::new(load(text).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

    fn sample(text: &str) -> super::super::Lines {
        // Synthetic XML only; no media reader, file picker or network access.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();
        let lines = parse(text);
        unsafe {
            RoUninitialize();
        }
        lines
    }

    #[test]
    fn time_expressions_have_the_same_millisecond_clock() {
        for value in ["01:02.250", "00:01:02.25", "62.25s", "62250ms"] {
            assert_eq!(timecode(value), Some(62_250), "{value}");
        }
        assert_eq!(timecode("01:02:03.004"), Some(3_723_004));
        assert_eq!(timecode("0s"), Some(0));
        assert_eq!(timecode("0.0006s"), Some(1));
        for value in [
            "0",
            "-1s",
            "1:60.0",
            "03:60:00",
            "1:01:00:00",
            "24:00:00",
            "1e5s",
            "1.s",
            "1.2.3s",
            "9999999999999s",
        ] {
            assert_eq!(timecode(value), None, "{value}");
        }
    }

    #[test]
    fn namespace_and_word_timing_produce_stable_separate_rows() {
        let doc = r#"<tt xmlns="http://www.w3.org/ns/ttml"><body><div>
            <p begin="2s">Test</p>
            <p begin="00:01.500"><span>A</span> <span>B</span></p>
            <p begin="1500ms">B</p><p begin="1.5s">B</p>
            <p><span begin="00:00:00.125">A</span><span begin="0.8s">B</span></p>
        </div></body></tt>"#;
        let values = sample(doc);
        assert_eq!(
            &*values,
            &[
                (125, "AB".into()),
                (1500, "A B".into()),
                (1500, "B".into()),
                (2000, "Test".into())
            ]
        );
    }

    #[test]
    fn prefixed_ttml_and_escaped_text_preserve_translation_boundaries() {
        let raw = r#"<?xml version="1.0" encoding="utf-8"?>
            <tt:tt xmlns:tt="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata">
            <tt:head><tt:p begin="0s">Test</tt:p></tt:head>
            <tt:body><tt:p begin="01:00.1">A &amp; B<tt:span ttm:role="x-translation">Test</tt:span></tt:p>
            <tt:p begin="62s"><![CDATA[A]]><tt:br/>B</tt:p></tt:body></tt:tt>"#;
        assert_eq!(
            &*sample(raw),
            &[
                (60_100, "A & B".into()),
                (60_100, "Test".into()),
                (62_000, "A".into()),
                (62_000, "B".into())
            ]
        );
    }

    #[test]
    fn untimed_invalid_external_and_oversized_documents_fail_closed() {
        for input in [
            "<tt><body><p>A</p></body></tt>",
            "<tt><body><p begin='bad'>Test</p></body></tt>",
            "<tt><body><p begin='1s'>A</body></tt>",
            "<title><p begin='1s'>Test</p></title>",
            "<!DOCTYPE tt><tt><p begin='0s'>A</p></tt>",
            "<tt><body src='blocked'><p begin='1s'>A</p></body></tt>",
            "<?xml-stylesheet href='blocked'?><tt><p begin='1s'>A</p></tt>",
        ] {
            assert!(sample(input).is_empty());
        }
        assert!(parse(&"A".repeat(MAX_BYTES + 1)).is_empty());
        let nested = format!(
            "<tt>{}<p begin='1s'>A</p>{}</tt>",
            "<div>".repeat(30),
            "</div>".repeat(30)
        );
        assert!(sample(&nested).is_empty());
    }

    #[test]
    fn line_length_and_count_are_bounded() {
        let mut document = format!("<tt><body><p begin='0s'>{}</p>", "A".repeat(300));
        for n in 1..=MAX_LINES + 2 {
            document.push_str(&format!("<p begin='{n}ms'>B</p>"));
        }
        document.push_str("</body></tt>");
        let rows = sample(&document);
        assert_eq!(rows.len(), MAX_LINES);
        assert_eq!(rows[0].1.chars().count(), MAX_CHARS);
    }
}
