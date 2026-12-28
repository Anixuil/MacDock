//! Data contract only, independently implemented from the released schema:
//! https://github.com/flyl1u/fly-island/blob/v3.7.1/docs/architecture/contracts.md
//! In v1 an HDROP list is also a text item. We must screen files and image
//! metadata before deserializing *any* text, note or preview of that item.
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Component, Path, Prefix};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use windows::Win32::Security::Cryptography::{
    CryptStringToBinaryA, CRYPT_STRING, CRYPT_STRING_BASE64, CRYPT_STRING_STRICT,
};

use super::super::history::{Body, Clip, History, MAX_TEXT};
use super::super::transfer;
use super::{Batch, Failure, Outcome};

const MAX_PNG: usize = 10 * 1024 * 1024;
const MAX_ITEMS: usize = 500;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Archive<'a> {
    app: &'a str,
    format_version: u32,
    app_version: &'a str,
    exported_at: &'a str,
    #[serde(borrow)]
    local_storage: &'a RawValue,
    #[serde(borrow)]
    files: Files<'a>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Files<'a> {
    #[serde(rename = "launchAtStartup")]
    _launch: bool,
    #[serde(borrow)]
    agents: &'a RawValue,
    #[serde(borrow)]
    plugins: &'a RawValue,
    #[serde(borrow)]
    data: &'a RawValue,
    #[serde(borrow)]
    assets: &'a RawValue,
    #[serde(borrow)]
    clipboard: Clipboard<'a>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clipboard<'a> {
    #[serde(borrow)]
    settings: &'a RawValue,
    #[serde(borrow)]
    history: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload<'a> {
    #[serde(borrow, deserialize_with = "items")]
    items: Vec<&'a RawValue>,
    #[serde(borrow)]
    images: &'a RawValue,
}

fn items<'de, D: Deserializer<'de>>(decoder: D) -> Result<Vec<&'de RawValue>, D::Error> {
    struct Items;
    impl<'de> Visitor<'de> for Items {
        type Value = Vec<&'de RawValue>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a clipboard list")
        }
        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
            let mut list = Vec::new();
            while let Some(row) = seq.next_element()? {
                if list.len() == MAX_ITEMS {
                    return Err(de::Error::custom("limit"));
                }
                list.push(row);
            }
            Ok(list)
        }
    }
    decoder.deserialize_seq(Items)
}

struct Images<'a>(HashMap<&'a str, &'a RawValue>);
impl<'de> Deserialize<'de> for Images<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Map;
        impl<'de> Visitor<'de> for Map {
            type Value = Images<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("embedded PNG data")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut images = HashMap::new();
                while let Some((name, raw)) = map.next_entry::<&'de str, &'de RawValue>()? {
                    if images.len() >= MAX_ITEMS * 2
                        || !image_key(name)
                        || !raw.get().starts_with('"')
                        || images.insert(name, raw).is_some()
                    {
                        return Err(de::Error::custom("invalid image map"));
                    }
                }
                Ok(Images(images))
            }
        }
        d.deserialize_map(Map)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Entry<'a> {
    id: &'a str,
    kind: &'a str,
    hash: &'a str,
    created_at: u64,
    copied_at: u64,
    #[serde(default)]
    favorite: bool,
    #[serde(borrow)]
    note: Option<&'a RawValue>,
    #[serde(borrow)]
    preview: &'a RawValue,
    #[serde(borrow)]
    text: Option<&'a RawValue>,
    #[serde(borrow)]
    image: Option<&'a RawValue>,
    #[serde(borrow)]
    files: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Picture<'a> {
    width: u32,
    height: u32,
    byte_size: usize,
    original_path: &'a str,
    thumbnail_path: &'a str,
    #[serde(borrow, default)]
    thumbnail_data_url: Option<&'a RawValue>,
}

fn image_key(s: &str) -> bool {
    (5..100).contains(&s.len())
        && s.ends_with(".png")
        && !s.contains("..")
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
}

fn valid_export_time(s: &str) -> bool {
    let Some((date, time)) = s.split_once('T') else {
        return false;
    };
    let Some(clock) = time.strip_suffix('Z') else {
        return false;
    };
    if date.len() != 10 || super::super::Day::parse(date).is_none() {
        return false;
    }
    let clock = if let Some((main, fraction)) = clock.split_once('.') {
        if fraction.is_empty() || fraction.len() > 9 || !fraction.bytes().all(|c| c.is_ascii_digit()) {
            return false;
        }
        main
    } else {
        clock
    };
    let mut fields = clock.split(':');
    [24, 60, 60].into_iter().all(|bound| {
        fields.next().is_some_and(|v| {
            v.len() == 2 && v.bytes().all(|c| c.is_ascii_digit()) && v.parse::<u8>().is_ok_and(|n| n < bound)
        })
    }) && fields.next().is_none()
}

fn png_bytes(encoded: &str, expected: usize) -> Outcome<Vec<u8>> {
    if expected == 0 || expected > MAX_PNG {
        return Err(Failure::Limit);
    }
    let raw = encoded.as_bytes();
    let unpadded = encoded.trim_end_matches('=');
    if raw.len() != expected.div_ceil(3) * 4
        || raw.len() - unpadded.len() != (3 - expected % 3) % 3
        || !unpadded
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'+' | b'/'))
    {
        return Err(Failure::Invalid);
    }
    let mut bytes = vec![0; expected];
    let mut actual = expected as u32;
    unsafe {
        CryptStringToBinaryA(
            raw,
            CRYPT_STRING(CRYPT_STRING_BASE64.0 | CRYPT_STRING_STRICT.0),
            Some(bytes.as_mut_ptr()),
            &mut actual,
            None,
            None,
        )
        .map_err(|_| Failure::Invalid)?;
    }
    if actual as usize != expected {
        return Err(Failure::Invalid);
    }
    Ok(bytes)
}

fn crc(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut r = i as u32;
            let mut n = 0;
            while n < 8 {
                r = (r >> 1) ^ if r & 1 == 1 { 0xedb88320 } else { 0 };
                n += 1;
            }
            t[i] = r;
            i += 1;
        }
        t
    };
    !data.iter().fold(u32::MAX, |prior, b| {
        TABLE[((prior as u8) ^ b) as usize] ^ (prior >> 8)
    })
}

/// Check the actual bytes before asking WIC for a bounded preview. Do not
/// fall back to a thumbnail, a data URL or any file mentioned by a record.
fn static_png(data: &[u8], w: u32, h: u32) -> Outcome<bool> {
    if w == 0 || h == 0 || w > 16_384 || h > 16_384 || w * h > 32 * 1024 * 1024 {
        return Err(Failure::Limit);
    }
    let mut rest = data.strip_prefix(b"\x89PNG\r\n\x1a\n").ok_or(Failure::Invalid)?;
    let mut pixels = false;
    for i in 0..4096 {
        if rest.len() < 12 {
            return Err(Failure::Invalid);
        }
        let size = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        if size > rest.len() - 12 {
            return Err(Failure::Invalid);
        }
        let end = 8 + size;
        let check = u32::from_be_bytes(rest[end..end + 4].try_into().unwrap());
        if crc(&rest[4..end]) != check {
            return Err(Failure::Invalid);
        }
        match &rest[4..8] {
            b"IHDR"
                if i == 0
                    && size == 13
                    && rest[8..12] == w.to_be_bytes()
                    && rest[12..16] == h.to_be_bytes() => {}
            b"IHDR" => return Err(Failure::Invalid),
            _ if i == 0 => return Err(Failure::Invalid),
            b"acTL" | b"fcTL" | b"fdAT" => return Ok(false),
            b"IDAT" => pixels |= size > 0,
            b"IEND" if pixels && size == 0 && end + 4 == rest.len() => return Ok(true),
            b"IEND" => return Err(Failure::Invalid),
            _ => {}
        }
        rest = &rest[end + 4..];
    }
    Err(Failure::Limit)
}

fn image(raw: &RawValue, images: &Images<'_>, used: &mut HashSet<String>) -> Outcome<Option<Body>> {
    let info: Picture<'_> = serde_json::from_str(raw.get()).map_err(|_| Failure::Invalid)?;
    if !image_key(info.original_path) || !image_key(info.thumbnail_path) || info.thumbnail_data_url.is_some()
    {
        return Err(Failure::Invalid);
    }
    used.insert(info.original_path.to_owned());
    used.insert(info.thumbnail_path.to_owned());
    let value = images.0.get(info.original_path).ok_or(Failure::Invalid)?;
    let encoded: &str = serde_json::from_str(value.get()).map_err(|_| Failure::Invalid)?;
    let bytes = png_bytes(encoded, info.byte_size)?;
    if !static_png(&bytes, info.width, info.height)? {
        return Ok(None);
    }
    Body::image(bytes, true).map(Some).ok_or(Failure::Invalid)
}

/// Pure lexical check. No metadata query, canonicalization, shell extraction
/// or network lookup is ever performed for a referenced file.
fn file_reference(path: &str) -> bool {
    if !transfer::valid_path(path) || path.len() < 4 {
        return false;
    }
    let p = Path::new(path);
    if !matches!(p.components().next(), Some(Component::Prefix(c)) if matches!(c.kind(), Prefix::Disk(_))) {
        return false;
    }
    if path[3..].split(['\\', '/']).any(|part| {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        part.is_empty()
            || part.ends_with([' ', '.'])
            || matches!(
                stem.as_str(),
                "AUX" | "NUL" | "CON" | "PRN" | "CONIN$" | "CONOUT$"
            )
            || stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|n| n.chars().count() == 1 && n.chars().all(char::is_numeric))
    }) {
        return false;
    }
    let ext = p
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    !matches!(
        ext.as_str(),
        "exe"
            | "com"
            | "bat"
            | "cmd"
            | "url"
            | "lnk"
            | "ps1"
            | "psm1"
            | "psd1"
            | "vbs"
            | "vbe"
            | "wsf"
            | "wsh"
            | "js"
            | "jse"
            | "hta"
            | "reg"
            | "msi"
            | "msp"
            | "mst"
            | "pif"
            | "scr"
            | "cpl"
            | "dll"
            | "ocx"
            | "sys"
            | "drv"
            | "jar"
            | "scf"
            | "appref-ms"
            | "application"
            | "msix"
            | "appx"
            | "msixbundle"
            | "appxbundle"
            | "desktop"
            | "search-ms"
            | "library-ms"
            | "inf"
            | "sct"
            | "gadget"
            | "msc"
            | "chm"
            | "lnk2"
            | "sh"
            | "py"
            | "ws"
            | "msh"
    )
}

fn entry(
    item: Entry<'_>,
    rich: bool,
    images: &Images<'_>,
    used: &mut HashSet<String>,
) -> Outcome<Option<Clip>> {
    if !matches!(item.kind, "text" | "image") {
        return Err(Failure::Invalid);
    }
    if !rich && (item.kind != "text" || item.files.is_some() || item.image.is_some()) {
        return Ok(None);
    }
    if item.id.is_empty()
        || item.id.len() > 512
        || item.hash.is_empty()
        || item.hash.len() > 256
        || item.created_at > 253_402_300_799_999
        || item.copied_at > 253_402_300_799_999
        || !item.preview.get().starts_with('"')
    {
        return Err(Failure::Invalid);
    }
    let note: String = match item.note {
        Some(n) if n.get().len() <= 2048 => serde_json::from_str(n.get()).map_err(|_| Failure::Invalid)?,
        None => String::new(),
        _ => return Err(Failure::Limit),
    };
    if note.chars().count() > 80 || note.contains('\0') {
        return Err(Failure::Invalid);
    }
    let body = match (item.kind, item.image, item.files) {
        ("image", Some(img), _) => {
            let Some(body) = image(img, images, used)? else {
                return Ok(None);
            };
            body
        }
        ("text", None, Some(files)) => {
            if files.get().len() > 1024 * 1024 {
                return Err(Failure::Limit);
            }
            let paths: Vec<String> = serde_json::from_str(files.get()).map_err(|_| Failure::Invalid)?;
            if paths.is_empty() || paths.len() > transfer::MAX_FILES {
                return Err(Failure::Limit);
            }
            if !paths.iter().all(|p| file_reference(p)) {
                return Ok(None);
            }
            Body::Files(Arc::new(paths))
        }
        ("text", None, None) => {
            let text = item.text.ok_or(Failure::Invalid)?.get();
            if text.len() > MAX_TEXT * 6 + 2 {
                return Err(Failure::Limit);
            }
            let text: String = serde_json::from_str(text).map_err(|_| Failure::Invalid)?;
            if text.len() > MAX_TEXT {
                return Err(Failure::Limit);
            }
            Body::text(text).ok_or(Failure::Invalid)?
        }
        _ => return Err(Failure::Invalid),
    };
    Ok(Some(Clip {
        id: 0,
        at: item.copied_at,
        body,
        note,
        star: item.favorite,
    }))
}

pub(super) fn scan(
    data: &[u8],
    rich: bool,
    history: &History,
    limit: usize,
    stop: &AtomicBool,
) -> Outcome<Batch> {
    let data = data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(data);
    let archive: Archive<'_> = serde_json::from_slice(data).map_err(|_| Failure::Invalid)?;
    let files = archive.files;
    if archive.app != "fly-island"
        || archive.format_version != 1
        || archive.app_version != "3.7.1"
        || !valid_export_time(archive.exported_at)
        || [
            archive.local_storage,
            files.agents,
            files.plugins,
            files.data,
            files.assets,
            files.clipboard.settings,
        ]
        .iter()
        .any(|v| !v.get().starts_with('{'))
    {
        return Err(Failure::Invalid);
    }
    let raw = files.clipboard.history.get();
    if raw == "null" {
        return Err(Failure::NoHistory);
    }
    let payload: Payload<'_> = serde_json::from_str(raw).map_err(|_| Failure::Invalid)?;
    if payload.items.is_empty() {
        return Err(Failure::NoHistory);
    }
    if !payload.images.get().starts_with('{') {
        return Err(Failure::Invalid);
    }
    let images = if rich {
        serde_json::from_str(payload.images.get()).map_err(|_| Failure::Invalid)?
    } else {
        Images(HashMap::new())
    };
    let mut batch = Batch {
        merged: history.clone(),
        ..Default::default()
    };
    let mut ids = HashSet::new();
    let mut used = HashSet::new();
    for raw in payload.items {
        if stop.load(Ordering::Acquire) {
            return Err(Failure::Cancelled);
        }
        let item: Entry<'_> = serde_json::from_str(raw.get()).map_err(|_| Failure::Invalid)?;
        let id = item.id;
        let Some(clip) = entry(item, rich, &images, &mut used)? else {
            batch.skipped += 1;
            continue;
        };
        if !ids.insert(id) {
            return Err(Failure::Invalid);
        }
        let which = match clip.body {
            Body::Text(_) => 0,
            Body::Files(_) => 1,
            Body::Image { .. } => 2,
        };
        if batch
            .merged
            .append_restored(clip, limit)
            .map_err(|_| Failure::Limit)?
        {
            batch.counts[which] += 1;
        } else {
            batch.duplicates += 1;
        }
    }
    if images.0.keys().any(|name| !used.contains(*name)) {
        return Err(Failure::Invalid);
    }
    batch.merged.entries[history.entries.len()..].sort_by_key(|c| std::cmp::Reverse(c.at));
    Ok(batch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    // A synthetic opaque 1×1 RGBA pixel. No file or system clipboard input.
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAEElEQVR4AQEFAPr/AP8AAP8FAAH/+lyI0QAAAABJRU5ErkJggg==";

    fn archive() -> Value {
        json!({
            "app":"fly-island", "formatVersion":1, "appVersion":"3.7.1", "exportedAt":"2026-12-01T09:07:03.120Z",
            "localStorage":{"fly-island-sample":"deliberately ignored"},
            "files":{
                "launchAtStartup":true, "agents":{}, "plugins":{}, "data":{}, "assets":{},
                "clipboard":{"settings":{"enabled":true,"captureImages":true}, "history":{
                    "items":[
                        {"id":"first", "kind":"text", "hash":"a", "createdAt":20, "copiedAt":23, "preview":"synthetic",
                            "note":"样例", "favorite":true, "text":"hello 🙂", "image":null},
                        {"id":"paths", "kind":"text", "hash":"b", "createdAt":24, "copiedAt":25, "preview":"paths",
                            "text":"C:\\Fixtures\\missing.pdf", "image":null, "files":["C:\\Fixtures\\missing.pdf"]},
                        {"id":"pixel", "kind":"image", "hash":"c", "createdAt":30, "copiedAt":32, "preview":"pixel",
                            "image":{"width":1,"height":1,"byteSize":73,"originalPath":"a.png","thumbnailPath":"a-thumb.png"},
                            "text":null}
                    ],
                    "images":{"a.png":PNG,"a-thumb.png":PNG}
                }}
            }
        })
    }

    fn synthetic_scan(doc: &Value, rich: bool, current: &History, limit: usize) -> Outcome<Batch> {
        scan(
            &serde_json::to_vec(doc).unwrap(),
            rich,
            current,
            limit,
            &AtomicBool::new(false),
        )
    }

    #[test]
    fn text_only_never_decodes_hdrop_text_or_unapproved_image_blobs() {
        let mut data = archive();
        let h = &mut data["files"]["clipboard"]["history"];
        h["images"] = json!({"../unsafe.png": 9});
        h["items"][1]["files"] = json!({"not":"a file list"});
        h["items"][2]["image"] = json!({"not":"an image"});
        let batch = synthetic_scan(&data, false, &History::default(), 75).unwrap();
        assert_eq!(batch.counts, [1, 0, 0]);
        assert_eq!(batch.skipped, 2);
        let saved = &batch.merged.entries[0];
        assert!(matches!(&saved.body, Body::Text(s) if s.as_str() == "hello 🙂"));
        assert!(saved.star && saved.note == "样例" && saved.at == 23);
        assert!(matches!(
            synthetic_scan(&data, true, &History::default(), 75),
            Err(Failure::Invalid)
        ));
    }

    #[test]
    fn eligible_static_png_and_lexical_references_restore_without_opening_paths() {
        let com = unsafe {
            windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            )
            .is_ok()
        };
        let result = synthetic_scan(&archive(), true, &History::default(), 75);
        if com {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
        let batch = result.unwrap();
        assert_eq!(batch.counts, [1, 1, 1]);
        assert!(matches!(
            batch.merged.entries[0].body,
            Body::Image {
                width: 1,
                height: 1,
                ..
            }
        ));
        assert!(
            matches!(&batch.merged.entries[1].body, Body::Files(v) if v[0] == r"C:\Fixtures\missing.pdf")
        );
        for bad in [
            r"\\server\share\doc.txt",
            r"C:\x\..\file",
            r"C:\folder\a.lnk",
            r"C:\A.txt:stream",
            r"\\?\C:\fake.png",
            "https://example.invalid/x",
            r"C:\NUL.txt",
        ] {
            assert!(!file_reference(bad), "{bad}");
        }
    }

    #[test]
    fn duplicates_and_full_histories_leave_original_ids_and_remarks_untouched() {
        let mut history = History::default();
        history.insert(Body::text("hello 🙂".into()).unwrap(), 300, 5);
        history.entries[0].note = "existing".into();
        history.entries[0].star = true;
        let original_id = history.entries[0].id;
        let data = archive();
        let batch = synthetic_scan(&data, false, &history, 5).unwrap();
        assert_eq!(batch.added(), 0);
        assert_eq!(batch.duplicates, 1);
        let c = &batch.merged.entries[0];
        assert!(c.id == original_id && c.note == "existing" && c.at == 300 && c.star);
        for n in 0..4 {
            history.insert(Body::text(format!("saved {n}")).unwrap(), n, 5);
        }
        let mut more = data.clone();
        more["files"]["clipboard"]["history"]["items"][0]["text"] = json!("other");
        assert!(matches!(
            synthetic_scan(&more, false, &history, 5),
            Err(Failure::Limit)
        ));
        assert_eq!(history.entries.len(), 5);
        assert!(history.entries.iter().any(|c| c.id == original_id && c.star));
    }

    #[test]
    fn format_versions_invalid_content_cancel_and_image_bounds_fail_before_commit() {
        let current = History::default();
        for (key, value) in [
            ("app", json!("other")),
            ("formatVersion", json!(2)),
            ("appVersion", json!("3.7.2")),
            ("exportedAt", json!("2026-02-31T10:00:00Z")),
        ] {
            let mut data = archive();
            data[key] = value;
            assert!(matches!(
                synthetic_scan(&data, false, &current, 75),
                Err(Failure::Invalid)
            ));
        }
        let mut data = archive();
        data["files"]["clipboard"]["history"] = Value::Null;
        assert!(matches!(
            synthetic_scan(&data, true, &current, 75),
            Err(Failure::NoHistory)
        ));
        let raw = serde_json::to_vec(&archive()).unwrap();
        assert!(matches!(
            scan(&raw, true, &current, 75, &AtomicBool::new(true)),
            Err(Failure::Cancelled)
        ));
        let mut image = png_bytes(PNG, 73).unwrap();
        assert_eq!(static_png(&image, 1, 1), Ok(true));
        assert!(static_png(&image, 65_000, 65_000).is_err());
        image[42] ^= 1;
        assert!(static_png(&image, 1, 1).is_err());
        assert!(png_bytes("!!!", 2).is_err());
        assert!(image_key("a-thumb.png") && !image_key("../unsafe.png") && !image_key("X:foo.png"));
        assert!(current.entries.is_empty());
    }
}
