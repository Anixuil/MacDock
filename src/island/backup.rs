//! User-selected JSON migration. Parse an allow-list into a draft, display
//! changes, then let the host confirm, check hotkeys and commit. Tool data is a
//! separate, opt-in merge. Only the host can commit the resulting settings.
mod format;
#[cfg(test)]
mod tests;
mod text;
pub(crate) use super::tools::Transfer;
use super::{settings::HOTKEYS, shortcuts, theme};
use crate::i18n::t;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    fs,
    io::{self, Read, Write},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Component, Path, PathBuf, Prefix},
    sync::atomic::{AtomicU64, Ordering},
};
pub(crate) use text::translation;
use windows::{
    core::{w, PCWSTR, PWSTR},
    Win32::{
        Foundation::HWND,
        Storage::FileSystem::{
            GetDriveTypeW, MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        },
        System::WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
        UI::{
            Controls::Dialogs::*,
            WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK, MB_TOPMOST},
        },
    },
};

// The original may bundle images and sound assets. Neither is imported, and
// loading a full hundreds-of-MiB archive in the settings UI would be unsafe.
const LIMIT: u64 = 4 * 1024 * 1024;
const RECOVERY_FILE: &str = "WinDock-Island-before-import.json";
thread_local! {
    static STAGED:RefCell<Option<Transfer>>=const{RefCell::new(None)};
}

pub(crate) fn take_transfer() -> Option<Transfer> {
    STAGED.with(|v| v.borrow_mut().take())
}

fn path_for(owner: isize, export: bool) -> Option<PathBuf> {
    let mut path = vec![0u16; 32768];
    if export {
        let name = crate::shell::wide("WinDock-Island.json");
        path[..name.len()].copy_from_slice(&name);
    }
    let flags = OFN_EXPLORER
        | OFN_NOCHANGEDIR
        | OFN_PATHMUSTEXIST
        | OFN_DONTADDTORECENT
        | OFN_NODEREFERENCELINKS
        | if export {
            OFN_OVERWRITEPROMPT
        } else {
            OFN_FILEMUSTEXIST
        };
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: HWND(owner as _),
        lpstrFile: PWSTR(path.as_mut_ptr()),
        nMaxFile: path.len() as u32,
        lpstrFilter: w!("JSON\0*.json\0"),
        lpstrDefExt: w!("json"),
        Flags: flags,
        ..Default::default()
    };
    let picked = unsafe {
        if export {
            GetSaveFileNameW(&mut dialog)
        } else {
            GetOpenFileNameW(&mut dialog)
        }
    };
    if !picked.as_bool() {
        return None;
    }
    let len = path.iter().position(|&c| c == 0)?;
    Some(PathBuf::from(std::ffi::OsString::from_wide(&path[..len])))
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Permit a regular, local JSON file, not a URL, device, network share, ADS,
/// or a reparse point. Imported shelf references never pass into this loader.
fn local_file(path: &Path, write: bool) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        || !path.is_absolute()
    {
        return false;
    }
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return false;
    };
    let mut parent = PathBuf::from(format!("{}:\\", letter as char));
    let drive = unsafe { GetDriveTypeW(PCWSTR(wide_path(&parent).as_ptr())) };
    if !matches!(drive, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK) {
        return false;
    }
    if !matches!(components.next(), Some(Component::RootDir)) {
        return false;
    }
    let mut components = components.peekable();
    while let Some(part) = components.next() {
        let Component::Normal(name) = part else {
            return false;
        };
        if name.encode_wide().any(|c| c == b':' as u16 || c == 0) {
            return false;
        }
        parent.push(name);
        let last = components.peek().is_none();
        match fs::symlink_metadata(&parent) {
            Ok(m)
                if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
                    && (if last { m.is_file() } else { m.is_dir() }) => {}
            Err(e) if write && last && e.kind() == io::ErrorKind::NotFound => {}
            _ => return false,
        }
    }
    true
}

fn document(settings: &Value, restore: bool) -> Value {
    let mut preferences = format::public_settings(settings);
    if !restore {
        // 完整导出要在另一台有旧偏好的电脑上也能还原“跟随”。null 只表示清除独立的
        // 胶囊覆盖值，旧版未包含此键的局部备份依旧不动本机设置。恢复点保留原始缺键。
        if preferences.get("look").is_none() {
            preferences["look"] = json!("auto");
        }
        preferences["panel_material"] = json!(theme::material_choice(settings));
        if preferences.get("glass").is_none() {
            preferences["glass"] = Value::Null;
        }
    }
    // The in-memory UI uses null when the user switches back to a preset.
    // Persist that intent explicitly when exporting a new WinDock backup.
    if !restore && settings.get("custom_order").is_some_and(Value::is_null) {
        preferences["custom_order"] = json!([]);
    }
    json!({
        "format":if restore{"WinDock.Island.Recovery"}else{"WinDock.Island"},
        "version":1,
        "preferences":preferences
    })
}

pub fn export(owner: isize, settings: &Value) -> Option<bool> {
    let path = path_for(owner, true)?;
    if !local_file(&path, true)
        || [PathBuf::from(crate::config::path()), recovery_path()]
            .iter()
            .any(|reserved| reserved.as_os_str().eq_ignore_ascii_case(path.as_os_str()))
    {
        return Some(false);
    }
    let data = document(settings, false);
    if !data["preferences"].as_object().is_some_and(|p| !p.is_empty()) {
        return Some(false);
    }
    let Ok(bytes) = serde_json::to_vec_pretty(&data) else {
        return Some(false);
    };
    Some(save_to(&path, &bytes).is_ok())
}

fn save_to(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = path.with_file_name(format!(
        ".windock-island-{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new().create_new(true).write(true).open(&tmp)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        unsafe {
            MoveFileExW(
                PCWSTR(wide_path(&tmp).as_ptr()),
                PCWSTR(wide_path(path).as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn recovery_path() -> PathBuf {
    Path::new(&crate::config::dir()).join(RECOVERY_FILE)
}

/// Called only after confirmation. A failed backup must abort the settings
/// commit. The previous restore point remains valid until the rename succeeds.
pub(crate) fn prepare_recovery(current: &Value) -> bool {
    if !current.is_object() {
        return false;
    }
    let path = recovery_path();
    if !local_file(&path, true) {
        return false;
    }
    let Ok(data) = serde_json::to_vec_pretty(&document(current, true)) else {
        return false;
    };
    save_to(&path, &data).is_ok()
}

fn parse_bytes(bytes: &[u8], restoring: bool) -> Result<format::Parsed, ()> {
    if bytes.is_empty() || bytes.len() as u64 > LIMIT {
        return Err(());
    }
    let input = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let doc = serde_json::from_slice::<Value>(input).map_err(|_| ())?;
    if (doc["format"] == "WinDock.Island.Recovery") != restoring {
        return Err(());
    }
    format::parse(&doc).ok_or(())
}

fn read(path: &Path, restoring: bool) -> Result<format::Parsed, ()> {
    if !local_file(path, false) {
        return Err(());
    }
    let file = fs::File::open(path).map_err(|_| ())?;
    if file.metadata().map_err(|_| ())?.len() > LIMIT {
        return Err(());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes).map_err(|_| ())?;
    parse_bytes(&bytes, restoring)
}

fn display_key(key: &str) -> &'static str {
    t(match key {
        "look" => "Capsule appearance",
        "order" => "Activity order",
        "custom_order" => "Home tool order",
        "popout_top" => "Keep detached windows on top",
        "popout_width" => "Detached window width",
        "idle" => "Idle appearance",
        "width" => "Maximum width",
        "tint" => "Accent color",
        "glass" => "Translucent capsule",
        "motion_off" => "Reduce island motion",
        "quiet" => "Do not disturb in full screen",
        "always_show" => "Keep paused media visible",
        "wheel_tools" => "Switch tools with the wheel",
        "home_first" => "Open tools first when clicking an activity",
        "close_on_leave" => "Close tools and music 5 seconds after leaving",
        "music_cover" => "Show album artwork",
        "system_focus_minutes" => "Work interval (minutes)",
        "system_focus_seconds" => "Break length (seconds)",
        "system_focus_all" => "Show on every display",
        "system_battery_limit" => "Low battery threshold",
        "key_main" => "Open tools",
        "panel_material" => "Panel material",
        "key_clipboard" => "Clipboard",
        "key_translate" => "Translate",
        "key_capture" => "Take screenshot",
        "key_music" => "Music",
        "key_topmost" => "Always on top",
        "key_record" => "Record screen",
        "key_previous" => "Previous track",
        "key_play" => "Play or pause",
        "key_next" => "Next track",
        _ => "Shortcut",
    })
}

fn display_value(key: &str, value: &Value) -> String {
    let label = match key {
        "panel_material" => value
            .as_u64()
            .filter(|id| *id <= theme::FOLLOW_WINDOCK)
            .map(|id| theme::MATERIAL_LABELS[id as usize])
            .unwrap_or("Default"),
        "custom_order" => {
            use super::state::{tool_name, TOOLS};
            if format::valid_order(value) {
                let names = value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| {
                        TOOLS
                            .iter()
                            .find(|&&tool| v == tool_name(tool))
                            .map(|tool| tool.label())
                    })
                    .collect::<Vec<_>>();
                if !names.is_empty() {
                    return names
                        .chunks(5)
                        .map(|line| line.join(" · "))
                        .collect::<Vec<_>>()
                        .join("\n    ");
                }
            }
            "Use preset order"
        }
        "look" => match value.as_str() {
            Some("dark") => "Dark",
            Some("light") => "Light",
            Some("auto") => "Automatic",
            _ => "Default",
        },
        "order" => match value.as_str() {
            Some("smart") => "Pending items first",
            Some("work") => "Work tools first",
            Some("media") => "Media first",
            _ => "Default",
        },
        "idle" => match value.as_u64() {
            Some(0) => "Short line",
            Some(1) => "Capsule",
            Some(2) => "Hidden",
            _ => "Default",
        },
        "tint" => match value.as_u64() {
            Some(0) => "Mint",
            Some(1) => "Blue",
            Some(2) => "Purple",
            Some(3) => "Orange",
            _ => "Default",
        },
        _ if value.is_boolean() => {
            if value == true {
                "On"
            } else {
                "Off"
            }
        }
        _ if value.is_u64() => return value.to_string(),
        _ if key.starts_with("key_") => {
            return value
                .as_str()
                .filter(|s| !s.trim().is_empty() && shortcuts::valid(s) && s.len() <= 48)
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| t("Not assigned").into())
        }
        _ => "Default",
    };
    t(label).to_string()
}

fn merge(current: &Value, parsed: &format::Parsed, include_keys: bool) -> Result<(Value, Vec<String>), ()> {
    let mut next = current.clone();
    let mut changed = Vec::new();
    let target = next.as_object_mut().ok_or(())?;
    for key in format::keys() {
        if key.starts_with("key_") && !include_keys {
            continue;
        }
        let old = target.get(key).cloned().unwrap_or_default();
        let new = if let Some(value) = parsed.settings.get(key) {
            if value == &old {
                continue;
            }
            target.insert(key.into(), value.clone());
            value
        } else if parsed.reset.iter().any(|s| s == key) {
            if target.remove(key).is_none() {
                continue;
            }
            &Value::Null
        } else {
            continue;
        };
        // 胶囊的实际开关还取决于材质。等所有键合并后，再展示这一次变更。
        if key == "glass" {
            continue;
        }
        let label = display_key(key);
        let section = if key.starts_with("key_") {
            format!("{} · ", t("Shortcut"))
        } else {
            String::new()
        };
        changed.push(format!(
            "{section}{label}  {} → {}",
            display_value(key, &old),
            display_value(key, new)
        ));
    }
    let capsule = |settings: &Value| {
        let on = display_value("glass", &json!(theme::translucent(settings)));
        if settings["glass"].is_boolean() {
            on
        } else {
            format!("{} ({on})", t("Default"))
        }
    };
    let before = capsule(current);
    let after = capsule(&next);
    if before != after {
        changed.push(format!("{}  {before} → {after}", display_key("glass")));
    }
    Ok((next, changed))
}

fn choice(owner: isize, text: &str) -> Result<bool, ()> {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let title = crate::shell::wide(t("Import island preferences"));
    let body = crate::shell::wide(text);
    let result = unsafe {
        MessageBoxW(
            HWND(owner as _),
            PCWSTR(body.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_YESNOCANCEL | MB_DEFBUTTON2 | MB_ICONQUESTION | MB_TOPMOST,
        )
    };
    if result == IDYES {
        Ok(true)
    } else if result == IDNO {
        Ok(false)
    } else {
        Err(())
    }
}

fn transfer_summary(data: &Transfer) -> String {
    format!(
        "{} {}  ·  {} {}  ·  {} {}",
        t("Tasks"),
        data.tasks.len(),
        t("Daily notes"),
        data.notes.len(),
        t("File references"),
        data.shelf.len()
    )
}

fn preview(
    owner: isize,
    current: &Value,
    mut parsed: format::Parsed,
    restore: bool,
) -> Result<Option<(Value, String)>, ()> {
    let mut keys = true;
    if parsed.fly {
        let bindings: Vec<_> = HOTKEYS
            .iter()
            .filter_map(|&(key, _)| {
                let value = parsed.settings.get(key)?.as_str()?;
                (current[key] != value).then(|| format!("{}  →  {value}", display_key(key)))
            })
            .collect();
        if !bindings.is_empty() {
            let question = format!(
                "{}\n\n{}",
                t("Include these global shortcuts? A conflict will cancel the import."),
                bindings.join("\n")
            );
            let Ok(answer) = choice(owner, &question) else {
                return Ok(None);
            };
            keys = answer;
        }
    }
    let mut data = None;
    if parsed.has_tools() {
        let question = format!(
            "{}\n\n{}\n\n{}",
            t("Also merge these tasks, notes and local file references?"),
            transfer_summary(&parsed.transfer),
            t("Existing items are kept. Files are not copied or opened. Clipboard history is excluded.")
        );
        let Ok(answer) = choice(owner, &question) else {
            return Ok(None);
        };
        if answer {
            data = Some(std::mem::take(&mut parsed.transfer));
        }
    }
    let (next, changes) = merge(current, &parsed, keys)?;
    if changes.is_empty() && data.is_none() {
        let msg = crate::shell::wide(t("There are no compatible changes to apply."));
        unsafe {
            MessageBoxW(
                HWND(owner as _),
                PCWSTR(msg.as_ptr()),
                w!("WinDock"),
                MB_OK | MB_TOPMOST | MB_ICONINFORMATION,
            );
        }
        return Ok(None);
    }
    let title = if restore {
        "Restore the previous island preferences?"
    } else {
        "Apply the following island preferences?"
    };
    let source = if parsed.fly { "Fly Island" } else { "WinDock" };
    let mut lines = vec![format!("{}  ·  {source}", t(title))];
    lines.extend(changes);
    if let Some(items) = &data {
        lines.push(transfer_summary(items));
        lines.push(t("Undo restores preferences only. Merged items remain.").into());
    }
    if parsed.skipped > 0 {
        lines.push(format!("{}  {}", t("Skipped incompatible items"), parsed.skipped));
    }
    lines.push(
        t("Accounts, approvals, permissions, notifications and clipboard history stay unchanged.").into(),
    );
    let summary = lines.join("\n");
    STAGED.with(|cell| *cell.borrow_mut() = data);
    Ok(Some((next, summary)))
}

pub fn import(owner: isize, current: &Value) -> Result<Option<(Value, String)>, ()> {
    let _ = take_transfer();
    let Some(path) = path_for(owner, false) else {
        return Ok(None);
    };
    let data = read(&path, false)?;
    preview(owner, current, data, false)
}

pub(crate) fn recovery(current: &Value) -> Result<Option<(Value, String)>, ()> {
    let _ = take_transfer();
    let data = read(&recovery_path(), true)?;
    preview(0, current, data, true)
}
