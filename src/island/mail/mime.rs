//! Choose text and downloadable parts from BODYSTRUCTURE before requesting
//! any payload. Nested forwarded mail is a separate file, never body text.
use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use imap_proto::{BodyContentCommon, BodyContentSinglePart, BodyParams, BodyStructure, ContentEncoding};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath, KNOWN_FOLDER_FLAG};

use super::model::{clean, Fault, Result};
use super::rich::{self, Block};

pub(super) const TEXT_LIMIT: usize = 512 * 1024;
pub(super) const FILE_LIMIT: usize = 25 * 1024 * 1024;
pub(super) const WIRE_LIMIT: usize = 40 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Part {
    pub path: Vec<u32>,
    pub name: String,
    pub mime: String,
    pub cid: Option<String>,
    pub size: usize,
    pub encoding: &'static str,
    pub charset: String,
}

pub(super) struct Document {
    pub blocks: Vec<Block>,
    pub files: Vec<Part>,
    pub warning: Option<Fault>,
}

#[derive(Default)]
pub(super) struct Parts {
    pub body: Option<Part>,
    pub inline: Vec<Part>,
    pub files: Vec<Part>,
}

fn param<'a>(parameters: &'a BodyParams<'_>, key: &str) -> Option<&'a str> {
    parameters
        .as_ref()?
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.as_ref())
}

fn name_param(parameters: &BodyParams<'_>, key: &str) -> Option<String> {
    let raw = param(parameters, key).or_else(|| param(parameters, &format!("{key}*")))?;
    if raw.len() > 2048 || raw.chars().any(char::is_control) {
        return None;
    }
    if let Some((enc, value)) = raw.split_once("''") {
        if enc.eq_ignore_ascii_case("utf-8") {
            let mut bytes = Vec::new();
            let mut iter = value.bytes();
            while let Some(b) = iter.next() {
                if b == b'%' {
                    let (a, b) = (
                        (iter.next()? as char).to_digit(16)?,
                        (iter.next()? as char).to_digit(16)?,
                    );
                    bytes.push((a * 16 + b) as u8);
                } else {
                    bytes.push(b);
                }
            }
            return String::from_utf8(bytes).ok();
        }
    }
    let line = format!("X-Name: {raw}\r\n");
    Some(mailparse::parse_header(line.as_bytes()).ok()?.0.get_value())
}

fn safe_name(raw: &str) -> String {
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut name = clean(leaf, 160)
        .replace([':', '*', '?', '"', '<', '>', '|'], "_")
        .trim_matches([' ', '.'])
        .to_string();
    if name.is_empty() {
        name = "attachment".into();
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let port = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || port.is_some_and(|n| n.chars().count() == 1 && n.chars().all(char::is_numeric))
    {
        name.insert(0, '_');
    }
    while name.encode_utf16().count() > 190 {
        name.pop();
    }
    name
}

impl Part {
    fn from(path: &[u32], common: &BodyContentCommon<'_>, data: &BodyContentSinglePart<'_>) -> Self {
        let encoding = match &data.transfer_encoding {
            ContentEncoding::Base64 => "base64",
            ContentEncoding::QuotedPrintable => "quoted-printable",
            ContentEncoding::SevenBit => "7bit",
            ContentEncoding::EightBit => "8bit",
            ContentEncoding::Binary => "binary",
            _ => "",
        };
        let name = common
            .disposition
            .as_ref()
            .and_then(|d| name_param(&d.params, "filename"))
            .or_else(|| name_param(&common.ty.params, "name"));
        let mime = format!("{}/{}", common.ty.ty, common.ty.subtype).to_ascii_lowercase();
        let charset = param(&common.ty.params, "charset")
            .filter(|s| {
                s.len() <= 64
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
            })
            .unwrap_or("utf-8");
        Self {
            path: if path.is_empty() { vec![1] } else { path.to_vec() },
            name: name.as_deref().map(safe_name).unwrap_or_default(),
            cid: data.id.as_deref().map(|v| clean(v.trim_matches(['<', '>']), 512)),
            encoding,
            mime,
            size: data.octets as usize,
            charset: charset.to_owned(),
        }
    }

    pub fn section(&self) -> String {
        self.path.iter().map(u32::to_string).collect::<Vec<_>>().join(".")
    }

    fn envelope(&self, bytes: &[u8]) -> Result<Vec<u8>> {
        if bytes.len() != self.size {
            return Err(Fault::InvalidResponse);
        }
        if self.encoding.is_empty() {
            return Err(Fault::Unsupported);
        }
        // Only the validated charset and one of five known encodings enter the
        // synthetic envelope. Never interpolate a server-supplied MIME boundary.
        let mut raw = format!(
            "Content-Type: text/plain; charset=\"{}\"\r\nContent-Transfer-Encoding: {}\r\n\r\n",
            self.charset, self.encoding
        )
        .into_bytes();
        raw.extend_from_slice(bytes);
        Ok(raw)
    }

    pub fn blocks(&self, bytes: &[u8]) -> Result<Vec<Block>> {
        if self.size > TEXT_LIMIT {
            return Err(Fault::BodyLimit);
        }
        let raw = self.envelope(bytes)?;
        let parsed = mailparse::parse_mail(&raw).map_err(|_| Fault::InvalidResponse)?;
        let text = parsed.get_body().map_err(|_| Fault::Unsupported)?;
        rich::parse(&text, self.mime == "text/html")
    }

    pub fn decode(&self, bytes: &[u8], max: usize) -> Result<Vec<u8>> {
        if self.oversized(max) {
            return Err(Fault::AttachmentLimit);
        }
        let raw = self.envelope(bytes)?;
        let decoded = mailparse::parse_mail(&raw)
            .map_err(|_| Fault::InvalidResponse)?
            .get_body_raw()
            .map_err(|_| Fault::InvalidResponse)?;
        if decoded.len() > max {
            return Err(Fault::AttachmentLimit);
        }
        Ok(decoded)
    }

    pub fn oversized(&self, max: usize) -> bool {
        self.size > WIRE_LIMIT || (self.size > max && !matches!(self.encoding, "base64" | "quoted-printable"))
    }

    pub fn estimate(&self) -> String {
        let (prefix, size) = match self.encoding {
            "base64" => ("≈", self.size * 3 / 4),
            "quoted-printable" => ("≤", self.size),
            _ => ("", self.size),
        };
        if size >= 1024 * 1024 {
            format!("{prefix}{:.1} MiB", size as f64 / 1_048_576.)
        } else if size >= 1024 {
            format!("{prefix}{:.1} KiB", size as f64 / 1024.)
        } else {
            format!("{prefix}{size} B")
        }
    }
}

impl Parts {
    pub fn select(body: &BodyStructure<'_>) -> Result<Self> {
        let mut parts = Self::default();
        let mut todo = vec![(Vec::new(), body)];
        let mut count = 0;
        while let Some((path, node)) = todo.pop() {
            count += 1;
            if count > 512 || path.len() > 20 {
                return Err(Fault::Unsupported);
            }
            let (common, data) = match node {
                BodyStructure::Multipart { bodies, common, .. } => {
                    if !common
                        .disposition
                        .as_ref()
                        .is_some_and(|d| d.ty.eq_ignore_ascii_case("attachment"))
                    {
                        for (index, part) in bodies.iter().enumerate().rev() {
                            let mut p = path.clone();
                            p.push(index as u32 + 1);
                            todo.push((p, part));
                        }
                    }
                    continue;
                }
                BodyStructure::Basic { common, other, .. }
                | BodyStructure::Text { common, other, .. }
                | BodyStructure::Message { common, other, .. } => (common, other),
            };
            let mut part = Part::from(&path, common, data);
            let attachment = common
                .disposition
                .as_ref()
                .is_some_and(|d| d.ty.eq_ignore_ascii_case("attachment"));
            let image = matches!(part.mime.as_str(), "image/png" | "image/jpeg" | "image/gif");
            if !attachment && image && part.cid.as_ref().is_some_and(|s| !s.is_empty()) {
                if parts.inline.len() < 20 {
                    parts.inline.push(part);
                }
            } else if attachment || !part.name.is_empty() || matches!(node, BodyStructure::Message { .. }) {
                if part.name.is_empty() {
                    let ext = if matches!(node, BodyStructure::Message { .. }) {
                        "eml"
                    } else {
                        "bin"
                    };
                    part.name = format!("attachment-{}.{ext}", part.section());
                }
                if parts.files.len() < 50 {
                    parts.files.push(part);
                }
            } else if matches!(part.mime.as_str(), "text/plain" | "text/html") {
                let rank = |p: &Part| (p.size > TEXT_LIMIT, p.mime != "text/plain", p.size == 0);
                if parts.body.as_ref().is_none_or(|prior| rank(&part) < rank(prior)) {
                    parts.body = Some(part);
                }
            }
        }
        Ok(parts)
    }
}

pub(super) fn save(name: &str, bytes: &[u8]) -> Result<PathBuf> {
    let dir = unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Downloads, KNOWN_FOLDER_FLAG(0), None)
            .map_err(|_| Fault::SaveFailed)?;
        let path = p.to_string();
        CoTaskMemFree(Some(p.0.cast()));
        PathBuf::from(path.map_err(|_| Fault::SaveFailed)?)
    };
    save_under(&dir, name, bytes)
}

fn save_under(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
    if bytes.len() > FILE_LIMIT {
        return Err(Fault::AttachmentLimit);
    }
    let name = safe_name(name);
    let (stem, ext) = name
        .rsplit_once('.')
        .map_or((name.as_str(), String::new()), |(s, ext)| (s, format!(".{ext}")));
    for n in 1..=999 {
        let path = if n == 1 {
            dir.join(&name)
        } else {
            dir.join(format!("{stem} ({n}){ext}"))
        };
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(3)
            .open(&path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(Fault::SaveFailed),
        };
        // Keep Windows' normal Internet-zone protection on downloaded files.
        // This separate stream is also bound to the newly created file.
        let mut zone = path.as_os_str().to_owned();
        zone.push(":Zone.Identifier");
        let result = std::fs::write(zone, b"[ZoneTransfer]\r\nZoneId=3\r\n")
            .and_then(|_| file.write_all(bytes))
            .and_then(|_| file.sync_all());
        drop(file);
        if result.is_err() {
            let _ = std::fs::remove_file(&path);
            return Err(Fault::SaveFailed);
        }
        return Ok(path);
    }
    Err(Fault::SaveFailed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_prefers_plain_skips_attachments_and_decodes_chinese() {
        let raw = concat!(
            "* 1 FETCH (UID 80 BODYSTRUCTURE (",
            "(\"TEXT\" \"HTML\" NIL NIL NIL \"7BIT\" 8 1)",
            "(\"TEXT\" \"PLAIN\" (\"CHARSET\" \"GB18030\") NIL NIL \"QUOTED-PRINTABLE\" 12 1)",
            "(\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 5 1 NIL (\"ATTACHMENT\" (\"FILENAME\" \"a.txt\")))",
            " \"MIXED\"))\r\n"
        );
        let (_, imap_proto::Response::Fetch(_, args)) = imap_proto::Response::parse(raw.as_bytes()).unwrap()
        else {
            panic!()
        };
        let imap_proto::AttributeValue::BodyStructure(structure) = &args[1] else {
            panic!()
        };
        let plan = Parts::select(structure).unwrap();
        assert_eq!(plan.files[0].name, "a.txt");
        let body = plan.body.unwrap();
        assert_eq!(body.section(), "2");
        let text = body.blocks(b"=C4=E3=BA=C3").unwrap();
        assert!(matches!(&text[0], Block::Text(s) if s == "你好"));
        assert!(body.blocks(b"short").is_err());
    }

    #[test]
    fn attachment_names_stay_in_the_selected_folder_and_never_replace_files() {
        assert_eq!(safe_name(r"..\archive\NUL.txt"), "_NUL.txt");
        assert_eq!(safe_name("../folder/name.txt:stream"), "name.txt_stream");
        let dir = std::env::temp_dir().join(format!("windock-mail-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let first = dir.join("test.txt");
        std::fs::write(&first, b"existing").unwrap();
        let second = save_under(&dir, r"..\test.txt", b"new").unwrap();
        assert_eq!(second, dir.join("test (2).txt"));
        assert_eq!(std::fs::read(&first).unwrap(), b"existing");
        std::fs::remove_file(first).unwrap();
        std::fs::remove_file(second).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
