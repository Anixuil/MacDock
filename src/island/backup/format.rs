//! Data-only compatibility with the released v3.7.1 format. The source app
//! stores serialized JSON strings inside localStorage. No data-file name,
//! resource, plug-in, URL, hook or command is treated as an instruction.
//! Schema: https://github.com/flyl1u/fly-island/tree/v3.7.1/src-tauri/src/config_transfer
use super::{shortcuts, Transfer, HOTKEYS};
use crate::island::{
    state::{tool_name, TOOLS},
    tools::Day,
};
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    path::{Component, Path, Prefix},
};

pub(super) const FIELDS: &[&str] = &[
    "look",
    "order",
    "custom_order",
    "popout_top",
    "popout_width",
    "idle",
    "width",
    "tint",
    "glass",
    "panel_material",
    "motion_off",
    "quiet",
    "music_cover",
    "always_show",
    "wheel_tools",
    "home_first",
    "close_on_leave",
    "system_focus_minutes",
    "system_focus_seconds",
    "system_focus_all",
    "system_battery_limit",
];
const MAX_ITEMS: usize = 10_000;
const MAX_NOTE: usize = 256 * 1024;
const MAX_TITLE: usize = 2048;
const MAX_SHELF: usize = 100;

#[derive(Default)]
pub(super) struct Parsed {
    pub fly: bool,
    pub settings: Value,
    pub reset: Vec<String>,
    pub transfer: Transfer,
    pub skipped: usize,
}

impl Parsed {
    pub fn has_tools(&self) -> bool {
        !self.transfer.tasks.is_empty() || !self.transfer.notes.is_empty() || !self.transfer.shelf.is_empty()
    }
}

fn hotkey(s: &str) -> bool {
    s.len() <= 48 && s.is_ascii() && !s.chars().any(char::is_control) && shortcuts::valid(s)
}

pub(super) fn keys() -> impl Iterator<Item = &'static str> {
    FIELDS.iter().copied().chain(HOTKEYS.iter().map(|(k, _)| *k))
}

/// A partial order is useful when tools are added in a later version. An
/// empty array deliberately restores the selected built-in layout.
pub(super) fn valid_order(value: &Value) -> bool {
    let Some(names) = value.as_array().filter(|entries| entries.len() <= TOOLS.len()) else {
        return false;
    };
    let mut seen = HashSet::with_capacity(names.len());
    names.iter().all(|value| {
        value.as_str().is_some_and(|key| {
            !key.is_empty() && TOOLS.iter().any(|&tool| tool_name(tool) == key) && seen.insert(key)
        })
    })
}

/// Only presentation and bounded non-sensitive parameters. Presence of a
/// preference must never switch on its parent feature.
pub(super) fn public_settings(v: &Value) -> Value {
    let mut out = json!({});
    for key in keys() {
        let value = &v[key];
        let ok = match key {
            "look" => matches!(value.as_str(), Some("dark" | "light" | "auto")),
            "order" => matches!(value.as_str(), Some("smart" | "work" | "media")),
            "custom_order" => valid_order(value),
            "popout_top" => value.is_boolean(),
            "popout_width" => value.as_u64().is_some_and(|width| (420..=760).contains(&width)),
            "idle" => value.as_u64().is_some_and(|x| x <= 2),
            "panel_material" => value.as_u64().is_some_and(|x| x <= super::theme::FOLLOW_WINDOCK),
            "width" => value.as_u64().is_some_and(|x| (144..=480).contains(&x)),
            "tint" => value.as_u64().is_some_and(|x| x <= 3),
            "system_focus_minutes" => value.as_u64().is_some_and(|x| (1..=180).contains(&x)),
            "system_focus_seconds" => value.as_u64().is_some_and(|x| (5..=600).contains(&x)),
            "system_battery_limit" => value.as_u64().is_some_and(|x| (5..=50).contains(&x)),
            name if name.starts_with("key_") => value.as_str().is_some_and(hotkey),
            _ => value.is_boolean(),
        };
        if ok {
            out[key] = value.clone();
        }
    }
    out
}

fn exact(value: &Value, required: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.len() == required.len() && required.iter().all(|k| o.contains_key(*k)))
}

fn native(doc: &Value) -> Option<Parsed> {
    if !exact(doc, &["format", "version", "preferences"]) || doc["version"].as_u64() != Some(1) {
        return None;
    }
    let original = doc["preferences"].as_object()?;
    let settings = public_settings(&doc["preferences"]);
    // A malformed layout must not fall through to a partially restored order
    // or a misleading preview. No unknown tool names pass through to the UI.
    for key in [
        "custom_order",
        "popout_top",
        "popout_width",
        "panel_material",
        "look",
    ] {
        if original.contains_key(key) && settings.get(key).is_none() {
            return None;
        }
    }
    let recovery = doc["format"] == "WinDock.Island.Recovery";
    let mut reset = Vec::new();
    if recovery {
        for key in keys() {
            if !original.contains_key(key) {
                reset.push(key.into());
            }
        }
        if settings.as_object()?.len() != original.len() {
            return None;
        }
    } else {
        if doc["format"] != "WinDock.Island" || settings.as_object()?.is_empty() {
            return None;
        }
        // 跟随材质的备份显式写入空值，不能将这个指令保存到用户配置。
        match original.get("glass") {
            Some(Value::Null) if settings.get("panel_material").is_some() => reset.push("glass".into()),
            None | Some(Value::Bool(_)) => {}
            _ => return None,
        }
    }
    Some(Parsed {
        settings,
        reset,
        ..Parsed::default()
    })
}

fn embedded(local: &Map<String, Value>, key: &str) -> Option<Value> {
    let text = local.get(key)?.as_str()?;
    if text.len() > 2 * 1024 * 1024 {
        return None;
    }
    serde_json::from_str(text).ok()
}

fn supported_version(value: &Value) -> bool {
    let Some(version) = value.as_str() else {
        return false;
    };
    let fields: Vec<_> = version.split('.').collect();
    if fields.len() != 3
        || fields[0] != "3"
        || fields
            .iter()
            .any(|part| part.is_empty() || part.len() > 5 || !part.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    // v3.7.1 is the newest schema inspected. Later releases need explicit
    // compatibility review even if a future build keeps formatVersion = 1.
    matches!((fields[1].parse::<u32>(),fields[2].parse::<u32>()),
        (Ok(minor),Ok(patch)) if (minor,patch)<=(7,1))
}

fn valid_timestamp(stamp: &str) -> bool {
    if !stamp.is_ascii()
        || !(20..=64).contains(&stamp.len())
        || Day::parse(&stamp[..10]).is_none_or(|d| d.to_string() != stamp[..10])
    {
        return false;
    }
    let time = stamp.as_bytes();
    if time[10] != b'T' || time[13] != b':' || time[16] != b':' || !stamp.ends_with('Z') {
        return false;
    }
    let digits = |lo: usize, hi: usize, limit: u8| {
        stamp[lo..hi].bytes().all(|b| b.is_ascii_digit())
            && stamp[lo..hi].parse::<u8>().is_ok_and(|v| v < limit)
    };
    digits(11, 13, 24)
        && digits(14, 16, 60)
        && digits(17, 19, 60)
        && (stamp.len() == 20
            || stamp.len() >= 22
                && time[19] == b'.'
                && time[20..time.len() - 1].iter().all(u8::is_ascii_digit))
}

fn safe_asset(key: &str) -> bool {
    let mut parts = key.split('/');
    let (Some("sound-packs"), Some(id), Some(file), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if id.is_empty()
        || id.len() > 110
        || id == "."
        || id == ".."
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-. ".contains(&b))
    {
        return false;
    }
    if file.len() > 128 || file.contains("..") || file.contains(['\\', ':', '\0']) {
        return false;
    }
    file == "pack.json"
        || file.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext,
                "mp3" | "wav" | "ogg" | "flac" | "m4a" | "webm" | "aac" | "opus"
            )
        })
}

fn validate_files(files: &Value) -> bool {
    if !exact(
        files,
        &[
            "launchAtStartup",
            "agents",
            "plugins",
            "clipboard",
            "data",
            "assets",
        ],
    ) || !files["launchAtStartup"].is_boolean()
    {
        return false;
    }
    let agents = &files["agents"];
    if !exact(agents, &["codex", "claudeCode", "replyMarker"])
        || !["codex", "claudeCode", "replyMarker"]
            .iter()
            .all(|k| agents[*k].is_boolean())
    {
        return false;
    }
    let plugins = &files["plugins"];
    if !exact(plugins, &["developerMode", "indexUrl", "installed"])
        || !plugins["developerMode"].is_boolean()
        || !plugins["indexUrl"].is_string()
        || !plugins["installed"].as_array().is_some_and(|items| {
            items.len() <= 2048
                && items.iter().all(|item| {
                    exact(item, &["id", "version", "enabled", "settings"])
                        && item["id"].is_string()
                        && item["version"].is_string()
                        && item["enabled"].is_boolean()
                        && item["settings"].is_object()
                })
        })
    {
        return false;
    }
    let clip = &files["clipboard"];
    if !exact(clip, &["settings", "history"]) || !clip["settings"].is_object() {
        return false;
    }
    let history = &clip["history"];
    if !history.is_null()
        && (!exact(history, &["items", "images"])
            || !history["items"].is_array()
            || !history["images"].is_object())
    {
        return false;
    }
    let Some(data) = files["data"].as_object() else {
        return false;
    };
    if !data.iter().all(|(name, body)| {
        body.is_object()
            && match name.as_str() {
                "file-shelf.json" => body["items"].is_array(),
                "app-log.json" => body["enabled"].is_boolean(),
                "agent-remote-hosts.json" => true,
                "media-plugins-auto.json" => {
                    body["version"] == 1
                        && body["optedOut"].is_boolean()
                        && body["attempted"].as_array().is_some_and(Vec::is_empty)
                }
                _ => false,
            }
    }) {
        return false;
    }
    files["assets"].as_object().is_some_and(|assets| {
        assets
            .iter()
            .all(|(key, data)| safe_asset(key) && data.is_string())
    })
}

fn fly_preferences(local: &Map<String, Value>, files: &Value) -> Option<Value> {
    let mut v = json!({});
    if local.contains_key("fly-island-settings") {
        let source = embedded(local, "fly-island-settings")?;
        source.as_object()?;
        if let Some(mode) = source["colorScheme"].as_str() {
            v["look"] = json!(match mode {
                "dark" | "light" => mode,
                "system" => "auto",
                _ => return None,
            });
        }
        let key = if source["collapsedAutoWidth"] == false {
            "collapsedWidth"
        } else {
            "collapsedAutoWidthMax"
        };
        if let Some(width) = source[key].as_f64().filter(|w| (1.0..=8192.0).contains(w)) {
            v["width"] = json!(width.round().clamp(144., 480.) as u32);
        }
        if let Some(material) = source["material"].as_str() {
            v["panel_material"] = json!(match material {
                "classic" => 0,
                "frostedGlass" => 1,
                "liquidGlass" => 2,
                _ => return None,
            });
            v["glass"] = json!(match material {
                "classic" => false,
                "liquidGlass" | "frostedGlass" => true,
                _ => return None,
            });
        }
        if source["neverAutoTuck"] == true || source["autoTuck"] == false {
            v["idle"] = json!(1);
        } else if let Some(style) = source["tuckStyle"].as_str() {
            v["idle"] = json!(match style {
                "line" | "edge" => 0,
                "hidden" => 2,
                _ => return None,
            });
        }
        for (from, to) in [
            ("gameDoNotDisturb", "quiet"),
            ("collapsedShowCover", "music_cover"),
        ] {
            if let Some(on) = source[from].as_bool() {
                v[to] = json!(on);
            }
        }
    }
    let mut bind = |key: &str, raw: &Value| {
        if let Some(text) = raw.as_str().filter(|s| !s.trim().is_empty() && hotkey(s)) {
            v[key] = json!(text.trim());
        }
    };
    let clip = &files["clipboard"]["settings"];
    if clip["shortcutEnabled"] == true && clip["enabled"] == true {
        bind("key_clipboard", &clip["shortcut"]);
    }
    for (storage, to) in [
        ("fly-island-translation-settings", "key_translate"),
        ("fly-island-screenshot-settings", "key_capture"),
        ("fly-island-window-topmost", "key_topmost"),
    ] {
        if let Some(source) = embedded(local, storage) {
            if source["shortcutEnabled"] != false {
                bind(to, &source["shortcut"]);
            }
            if to == "key_capture" && source["recordingEnabled"] == true {
                bind("key_record", &source["recordingShortcut"]);
            }
        }
    }
    if let Some(music) = embedded(local, "fly-island-music-shortcuts") {
        for (field, key) in [
            ("playPause", "key_play"),
            ("previous", "key_previous"),
            ("next", "key_next"),
        ] {
            bind(key, &music[field]);
        }
    }
    Some(public_settings(&v))
}

/// Only local document references. Do not call metadata(), canonicalize(),
/// ShellExecute or the network while inspecting the backup.
pub(super) fn shelf_path(input: &str) -> bool {
    if input.len() > 4096
        || input
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '<' | '>' | '|' | '*' | '?'))
    {
        return false;
    }
    let path = Path::new(input);
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    if !matches!(prefix.kind(), Prefix::Disk(_)) || !path.is_absolute() || path.file_name().is_none() {
        return false;
    }
    if input[2..].contains(':')
        || input[3..].split(['\\', '/']).any(|part| {
            let base = part.split('.').next().unwrap_or_default().to_ascii_uppercase();
            part.is_empty()
                || part.ends_with(['.', ' '])
                || matches!(base.as_str(), "CON" | "AUX" | "NUL" | "PRN")
                || base
                    .strip_prefix("LPT")
                    .or_else(|| base.strip_prefix("COM"))
                    .is_some_and(|s| s.len() == 1 && s.bytes().all(|b| b.is_ascii_digit()))
        })
    {
        return false;
    }
    let ext = path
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
            | "lnk"
            | "url"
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
            | "sh"
            | "shb"
    )
}

fn transfer(local: &Map<String, Value>, files: &Value, parsed: &mut Parsed, exported_at: &str) {
    let origin = local
        .get("fly-island-current-date")
        .and_then(Value::as_str)
        .and_then(Day::parse)
        .or_else(|| exported_at.get(..10).and_then(Day::parse));
    for (name, scheduled) in [("fly-island-todos", false), ("fly-island-scheduled-todos", true)] {
        if !local.contains_key(name) {
            continue;
        }
        let Some(data) = embedded(local, name) else {
            parsed.skipped += 1;
            continue;
        };
        let Some(items) = data.as_array() else {
            parsed.skipped += 1;
            continue;
        };
        for row in items {
            let date = if scheduled {
                row["date"].as_str().and_then(Day::parse)
            } else {
                origin
            };
            let title = row["title"].as_str().unwrap_or_default().trim();
            let completed = if scheduled {
                Some(false)
            } else {
                row["completed"].as_bool()
            };
            if date.is_none()
                || completed.is_none()
                || title.is_empty()
                || title.len() > MAX_TITLE
                || title.chars().any(char::is_control)
                || parsed.transfer.tasks.len() >= MAX_ITEMS
            {
                parsed.skipped += 1;
                continue;
            }
            parsed
                .transfer
                .tasks
                .push((date, title.to_owned(), completed.unwrap_or(false)));
        }
    }
    if let Some(note) = local
        .get("fly-island-daily-note")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        if let Some(date) = origin.filter(|_| note.len() <= MAX_NOTE && !note.contains('\0')) {
            parsed.transfer.notes.push((date, note.to_owned()));
        } else {
            parsed.skipped += 1;
        }
    }
    let mut seen = HashSet::new();
    if let Some(paths) = files["data"]["file-shelf.json"]["items"].as_array() {
        for entry in paths {
            let Some(path) = entry["path"].as_str().filter(|path| shelf_path(path)) else {
                parsed.skipped += 1;
                continue;
            };
            if parsed.transfer.shelf.len() >= MAX_SHELF {
                parsed.skipped += 1;
                continue;
            }
            if seen.insert(path.to_lowercase()) {
                parsed.transfer.shelf.push(path.to_owned());
            }
        }
    }
}

pub(super) fn parse(doc: &Value) -> Option<Parsed> {
    if doc.get("format").is_some() {
        return native(doc);
    }
    if !exact(
        doc,
        &[
            "app",
            "formatVersion",
            "exportedAt",
            "appVersion",
            "localStorage",
            "files",
        ],
    ) || doc["app"] != "fly-island"
        || doc["formatVersion"].as_u64() != Some(1)
        || !supported_version(&doc["appVersion"])
    {
        return None;
    }
    let stamp = doc["exportedAt"].as_str()?;
    if !valid_timestamp(stamp) {
        return None;
    }
    let local = doc["localStorage"].as_object()?;
    if local.len() > 10_000
        || local
            .iter()
            .any(|(key, val)| !key.starts_with("fly-island-") || key.len() > 512 || !val.is_string())
        || !validate_files(&doc["files"])
    {
        return None;
    }
    let settings = fly_preferences(local, &doc["files"])?;
    let mut parsed = Parsed {
        fly: true,
        settings,
        ..Parsed::default()
    };
    transfer(local, &doc["files"], &mut parsed, stamp);
    (parsed.has_tools() || !parsed.settings.as_object()?.is_empty()).then_some(parsed)
}
