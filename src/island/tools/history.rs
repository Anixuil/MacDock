//! Clipboard payloads never enter settings, logs or a plaintext history file.
//! The encrypted store is account-bound and keeps the original transferable
//! bytes separately from the bounded previews used by the renderer.
use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{json, Value};
use tiny_skia::Pixmap;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};

use super::organizer::{MAX_ID, TITLE_BYTES};
use super::store::Record;
use super::transfer;

pub(super) const MAX_TEXT: usize = 1_048_576;
pub(super) const MAX_IMAGE: usize = 32 * 1024 * 1024;
const MAX_BYTES: usize = 48 * 1024 * 1024;
const MAX_RECORDS: usize = 500;
const HEADER: &[u8] = b"WDCLIP1\0";

#[derive(Clone)]
pub(super) enum Body {
    Text(Arc<String>),
    Files(Arc<Vec<String>>),
    Image {
        bytes: Arc<Vec<u8>>,
        png: bool,
        preview: Arc<Pixmap>,
        width: u32,
        height: u32,
    },
}

impl Body {
    pub fn text(text: String) -> Option<Self> {
        (!text.trim().is_empty() && text.len() <= MAX_TEXT && !text.contains('\0'))
            .then(|| Self::Text(Arc::new(text)))
    }

    pub fn image(bytes: Vec<u8>, png: bool) -> Option<Self> {
        if bytes.len() > MAX_IMAGE {
            return None;
        }
        let (preview, width, height) = if png {
            if bytes.get(..8)? != b"\x89PNG\r\n\x1a\n" || bytes.get(12..16)? != b"IHDR" {
                return None;
            }
            let w = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
            let h = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
            if w == 0 || h == 0 || w.checked_mul(h)? > 32 * 1024 * 1024 {
                return None;
            }
            (crate::gfx::image_bytes(&bytes, 400)?, w, h)
        } else {
            dib_preview(&bytes)?
        };
        Some(Self::Image {
            bytes: Arc::new(bytes),
            png,
            preview: Arc::new(preview),
            width,
            height,
        })
    }

    pub fn bytes(&self) -> usize {
        match self {
            Self::Text(t) => t.len(),
            Self::Files(files) => files.iter().map(|s| s.len() + 1).sum(),
            Self::Image { bytes, preview, .. } => bytes.len() + preview.data().len(),
        }
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Files(a), Self::Files(b)) => a == b,
            (Self::Image { bytes: a, .. }, Self::Image { bytes: b, .. }) => a == b,
            _ => false,
        }
    }

    pub fn contains(&self, needle: &str) -> bool {
        match self {
            Self::Text(t) => t.to_lowercase().contains(needle),
            Self::Files(f) => f.iter().any(|p| p.to_lowercase().contains(needle)),
            Self::Image { width, height, .. } => format!("{width}×{height}").contains(needle),
        }
    }

    pub fn payload(&self) -> Option<(u16, Vec<u8>)> {
        Some(match self {
            Self::Text(text) => (CF_UNICODETEXT.0, transfer::unicode(text)),
            Self::Files(paths) => (CF_HDROP.0, transfer::file_bytes(paths)?),
            Self::Image { bytes, png, .. } => {
                let format = if *png {
                    super::clipboard::png_format()?
                } else {
                    CF_DIB.0
                };
                (format, bytes.as_ref().clone())
            }
        })
    }
}

fn dib_preview(b: &[u8]) -> Option<(Pixmap, u32, u32)> {
    // Untrusted DIB data. Only direct-color, uncompressed BGR/BGRA layouts.
    let word = |i| b.get(i..i + 2)?.try_into().ok().map(u16::from_le_bytes);
    let dword = |i| b.get(i..i + 4)?.try_into().ok().map(u32::from_le_bytes);
    let header = dword(0)? as usize;
    let w = dword(4)?;
    let h = dword(8)? as i32;
    let bits = word(14)?;
    let compression = dword(16)?;
    if ![40, 52, 56, 108, 124].contains(&header)
        || word(12)? != 1
        || ![24, 32].contains(&bits)
        || ![0, 3].contains(&compression)
        || !(1..=32_768).contains(&w)
        || !(1..=32_768).contains(&h.unsigned_abs())
    {
        return None;
    }
    if compression == 3
        && (bits != 32 || dword(40)? != 0xff0000 || dword(44)? != 0xff00 || dword(48)? != 0xff)
    {
        return None;
    }
    let palette = dword(32)? as usize;
    if palette > 256 {
        return None;
    }
    let offset = header + if header == 40 && compression == 3 { 12 } else { 0 } + palette * 4;
    let channels = usize::from(bits / 8);
    let stride = (w as usize * channels).div_ceil(4) * 4;
    let height = h.unsigned_abs();
    if offset + stride * height as usize > b.len() {
        return None;
    }
    let edge = w.max(height).max(400);
    let (pw, ph) = ((w * 400 / edge).max(1), (height * 400 / edge).max(1));
    let mut preview = Pixmap::new(pw, ph)?;
    for y in 0..ph {
        let row = y * height / ph;
        let source_y = if h > 0 { height - row - 1 } else { row };
        let start = offset + source_y as usize * stride;
        for x in 0..pw {
            let src = start + (x * w / pw) as usize * channels;
            let dest = ((y * pw + x) * 4) as usize;
            preview.data_mut()[dest..dest + 3].copy_from_slice(&b[src..src + 3]);
            preview.data_mut()[dest + 3] = 255;
        }
    }
    Some((preview, w, height))
}

#[derive(Clone)]
pub(super) struct Clip {
    pub id: u32,
    pub at: u64,
    pub body: Body,
    pub note: String,
    pub star: bool,
}

#[derive(Default, Clone)]
pub(super) struct History {
    pub entries: Vec<Clip>,
    next: u32,
}

impl History {
    pub fn size(&self) -> usize {
        self.entries.iter().map(|e| e.body.bytes()).sum()
    }

    /// Restore is append-only. Unlike a live copy it may not change an
    /// existing item's position, timestamp, note or favorite flag.
    pub(super) fn append_restored(&mut self, mut clip: Clip, capacity: usize) -> Result<bool, ()> {
        if self.entries.iter().any(|old| old.body.same(&clip.body)) {
            return Ok(false);
        }
        if self.entries.len() >= capacity.min(MAX_RECORDS)
            || self.size().saturating_add(clip.body.bytes()) > MAX_BYTES
        {
            return Err(());
        }
        loop {
            self.next = self.next % MAX_ID + 1;
            if self.entries.iter().all(|existing| existing.id != self.next) {
                break;
            }
        }
        clip.id = self.next;
        self.entries.push(clip);
        Ok(true)
    }

    /// Never silently evict a starred entry. If the store is full of them,
    /// decline the new entry and let the user change the limit or clean up.
    pub fn insert(&mut self, body: Body, at: u64, capacity: usize) -> bool {
        if let Some(i) = self.entries.iter().position(|e| e.body.same(&body)) {
            let mut c = self.entries.remove(i);
            c.at = at;
            self.entries.insert(0, c);
            return true;
        }
        let mut pinned = self.entries.iter().filter(|e| e.star);
        if pinned.clone().count() >= capacity.min(MAX_RECORDS)
            || pinned.by_ref().map(|e| e.body.bytes()).sum::<usize>() + body.bytes() > MAX_BYTES
        {
            return false;
        }
        loop {
            self.next = self.next % MAX_ID + 1;
            if self.entries.iter().all(|e| e.id != self.next) {
                break;
            }
        }
        self.entries.insert(
            0,
            Clip {
                id: self.next,
                body,
                note: String::new(),
                star: false,
                at,
            },
        );
        self.trim(capacity);
        true
    }

    pub fn trim(&mut self, capacity: usize) {
        let mut bytes = self.size();
        while self.entries.len() > capacity.min(MAX_RECORDS) || bytes > MAX_BYTES {
            let Some(i) = self.entries.iter().rposition(|e| !e.star) else {
                break;
            };
            bytes -= self.entries.remove(i).body.bytes();
        }
    }

    fn plain(&self) -> Option<Vec<u8>> {
        // Size the record before copying image payloads. Growing a partially
        // filled Vec can otherwise copy tens of MiB just to append a note.
        let mut records = Vec::with_capacity(self.entries.len());
        let mut len = HEADER.len() + 4;
        for e in &self.entries {
            let (kind, data): (_, &[u8]) = match &e.body {
                Body::Text(text) => ("text", text.as_bytes()),
                Body::Files(_) => ("files", &[]),
                Body::Image { bytes, png, .. } => (if *png { "png" } else { "dib" }, bytes),
            };
            let mut meta = json!({"id":e.id,"at":e.at,"star":e.star,"note":e.note,"kind":kind});
            if let Body::Files(files) = &e.body {
                meta["paths"] = json!(files.as_ref());
            }
            let metadata = serde_json::to_vec(&meta).ok()?;
            len = len.checked_add(8 + metadata.len() + data.len())?;
            if len > Self::LIMIT {
                return None;
            }
            records.push((metadata, data));
        }
        let mut out = Vec::with_capacity(len);
        out.extend_from_slice(HEADER);
        out.extend(self.next.to_le_bytes());
        for (metadata, data) in records {
            out.extend(u32::try_from(metadata.len()).ok()?.to_le_bytes());
            out.extend(u32::try_from(data.len()).ok()?.to_le_bytes());
            out.extend(metadata);
            out.extend_from_slice(data);
        }
        Some(out)
    }

    fn restore(raw: &[u8]) -> Option<Self> {
        let mut rest = raw.strip_prefix(HEADER)?;
        let mut h = Self {
            next: number(&mut rest)?.min(MAX_ID),
            ..Default::default()
        };
        let mut seen = HashSet::new();
        let mut bytes = 0;
        while !rest.is_empty() {
            if h.entries.len() == MAX_RECORDS {
                return None;
            }
            let n = number(&mut rest)? as usize;
            let m = number(&mut rest)? as usize;
            if n > 8 * 1024 * 1024 || m > MAX_IMAGE {
                return None;
            }
            let v: Value = serde_json::from_slice(rest.get(..n)?).ok()?;
            let data = rest.get(n..n + m)?;
            rest = &rest[n + m..];
            let id = u32::try_from(v["id"].as_u64()?).ok()?;
            let note = v["note"].as_str()?;
            if id == 0 || id > MAX_ID || !seen.insert(id) || note.len() > TITLE_BYTES || note.contains('\0') {
                return None;
            }
            let body = match v["kind"].as_str()? {
                "text" => Body::text(std::str::from_utf8(data).ok()?.to_owned())?,
                "files" => {
                    let files: Vec<String> = serde_json::from_value(v["paths"].clone()).ok()?;
                    transfer::file_bytes(&files)?;
                    Body::Files(Arc::new(files))
                }
                "png" => Body::image(data.to_vec(), true)?,
                "dib" => Body::image(data.to_vec(), false)?,
                _ => return None,
            };
            bytes += body.bytes();
            if bytes > MAX_BYTES {
                return None;
            }
            h.entries.push(Clip {
                id,
                body,
                at: v["at"].as_u64()?,
                note: note.to_owned(),
                star: v["star"].as_bool()?,
            });
        }
        Some(h)
    }
}

fn number(bytes: &mut &[u8]) -> Option<u32> {
    let value = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?);
    *bytes = &bytes[4..];
    Some(value)
}

/// The native DPAPI call is scoped to the current user. No application keys,
/// account credentials, temporary cleartext or interactive prompts.
pub(in crate::island) fn protect(bytes: &[u8], encrypt: bool) -> Option<Vec<u8>> {
    use windows::core::PCWSTR;
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    if bytes.is_empty() || bytes.len() > History::LIMIT {
        return None;
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .ok()?;
        } else {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .ok()?;
        }
        if out.pbData.is_null() {
            return None;
        }
        let size = out.cbData as usize;
        let value = (size <= History::LIMIT).then(|| std::slice::from_raw_parts(out.pbData, size).to_vec());
        if !encrypt {
            std::ptr::write_bytes(out.pbData, 0, size);
        }
        LocalFree(HLOCAL(out.pbData.cast()));
        value
    }
}

impl Record for History {
    const NAME: &'static str = "clipboard.dpapi";
    const LIMIT: usize = 64 * 1024 * 1024;
    fn encode(&self) -> Option<Vec<u8>> {
        protect(&self.plain()?, true)
    }
    fn decode(bytes: &[u8]) -> Option<Self> {
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
        let plain = protect(bytes, false)?;
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        let result = Self::restore(&plain);
        if com {
            unsafe {
                CoUninitialize();
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_size_records_fit_one_output_allocation_and_round_trip() {
        let mut h = History::default();
        for text in ["尾部".to_owned(), "a".repeat(MAX_TEXT), "b".repeat(MAX_TEXT)] {
            assert!(h.insert(Body::text(text).unwrap(), 42, 3));
        }
        h.entries[2].note = "quoted \"note\"".into();
        let raw = h.plain().unwrap();
        assert_eq!(raw.capacity(), raw.len());
        let restored = History::restore(&raw).unwrap();
        assert_eq!(restored.plain().unwrap(), raw);
        assert_eq!(restored.entries[2].note, h.entries[2].note);
    }

    #[test]
    fn duplicate_copies_keep_identity_notes_and_favorites() {
        let mut h = History::default();
        let text = |t: &str| Body::text(t.into()).unwrap();
        h.insert(text("样例🙂"), 10, 2);
        let id = h.entries[0].id;
        h.entries[0].star = true;
        h.entries[0].note = "keep".into();
        h.insert(text("second"), 11, 2);
        h.insert(text("样例🙂"), 12, 2);
        h.insert(text("third"), 13, 2);
        let raw = h.plain().unwrap();
        let h = History::restore(&raw).unwrap();
        assert_eq!(h.entries.len(), 2);
        assert_eq!(h.entries[1].id, id);
        assert_eq!(h.entries[1].note, "keep");
        assert!(h.entries[1].star);
        assert!(History::restore(&raw[..raw.len() - 1]).is_none());
    }

    #[test]
    fn malformed_or_large_images_cannot_allocate_unbounded_previews() {
        let mut dib = vec![0; 44];
        dib[0] = 40;
        dib[4] = 1;
        dib[8] = 1;
        dib[12] = 1;
        dib[14] = 24;
        dib[40] = 255;
        let (img, w, h) = dib_preview(&dib).unwrap();
        assert_eq!((w, h), (1, 1));
        assert_eq!(img.data(), &[255, 0, 0, 255]);
        dib[9] = 240;
        assert!(dib_preview(&dib).is_none());
        assert!(dib_preview(&[0xff; 40]).is_none());
    }
}
