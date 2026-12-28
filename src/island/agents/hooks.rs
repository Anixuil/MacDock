//! User-requested installation only. Both clients support an independent JSON
//! hook list. We never rewrite Codex's TOML or change a tool's trust settings.
use super::model::Source;
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};

pub(super) const HOOK_FLAG: &str = "--island-agent-hook";
const MAX_CONFIG: u64 = 2 * 1024 * 1024;
const CODEX_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PermissionRequest",
    "Stop",
    "SessionEnd",
];
const CLAUDE_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PermissionRequest",
    "Stop",
    "SessionEnd",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionDenied",
    "Notification",
];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum HookStatus {
    #[default]
    Missing,
    Installed,
    Outdated,
    Unreadable,
}

pub(super) fn tool_dir(source: Source, home: &Path) -> PathBuf {
    let (var, fallback) = match source {
        Source::Codex => ("CODEX_HOME", ".codex"),
        Source::Claude => ("CLAUDE_CONFIG_DIR", ".claude"),
        Source::Kimi => ("KIMI_CODE_HOME", ".kimi-code"),
        Source::Hermes => ("HERMES_HOME", ".hermes"),
        _ => return home.join(format!(".{}", source.slug())),
    };
    std::env::var_os(var)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(fallback))
}

fn local_profile(path: &Path) -> bool {
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        && !path.components().any(|part| part == Component::ParentDir)
}

fn config_path(source: Source) -> io::Result<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(io::ErrorKind::NotFound)?;
    let name = match source {
        Source::Claude => "settings.json",
        Source::Codex => "hooks.json",
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let dir = tool_dir(source, &home);
    if !local_profile(&dir) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(dir.join(name))
}

fn events(source: Source) -> &'static [&'static str] {
    if source == Source::Codex {
        CODEX_EVENTS
    } else {
        CLAUDE_EVENTS
    }
}

pub(super) fn supported(source: Source, event: &str) -> bool {
    source.approvals() && events(source).contains(&event)
}

fn bad_data() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn handler(source: Source, event: &str, exe: &str) -> Value {
    let timeout = if matches!(event, "PermissionRequest" | "PreToolUse") {
        150
    } else {
        5
    };
    if source == Source::Codex {
        // The Windows runtime quotes the whole command line for cmd /C.
        let command = format!("\"{exe}\" {HOOK_FLAG} codex {event}");
        json!({"type":"command", "command": command, "commandWindows": command, "timeout": timeout})
    } else {
        // Exec form keeps even a path containing spaces as one argument.
        json!({"type":"command", "command": exe, "args":[HOOK_FLAG,"claude",event], "timeout": timeout})
    }
}

fn owned(entry: &Value, source: Source, event: &str) -> bool {
    if entry["type"] != "command" {
        return false;
    }
    let Some(command) = entry["command"].as_str() else {
        return false;
    };
    if source == Source::Claude {
        entry["args"] == json!([HOOK_FLAG, "claude", event]) && command.to_ascii_lowercase().ends_with(".exe")
    } else {
        let suffix = format!("\" {HOOK_FLAG} codex {event}");
        command
            .strip_suffix(&suffix)
            .and_then(|exe| exe.strip_prefix('"'))
            .is_some_and(|exe| !exe.contains('"') && exe.to_ascii_lowercase().ends_with(".exe"))
    }
}

/// Mutate a clone; a malformed host configuration never becomes an empty
/// one. Preserve other tools' handlers, group matchers and unrelated fields.
fn changed(source: Source, original: &Value, exe: &str, install: bool) -> io::Result<Value> {
    if !source.approvals() || !original.is_object() {
        return Err(bad_data());
    }
    if install
        && (exe.contains(['"', '\r', '\n', '\0'])
            || (source == Source::Codex && exe.contains(['%', '!', '^', '&', '|', '<', '>', '$', '\u{60}'])))
    {
        return Err(bad_data());
    }
    let mut updated = original.clone();
    if updated.get("hooks").is_none() {
        if !install {
            return Ok(updated);
        }
        updated["hooks"] = json!({});
    }
    let hooks = updated["hooks"].as_object_mut().ok_or_else(bad_data)?;
    for &event in events(source) {
        if !install && !hooks.contains_key(event) {
            continue;
        }
        let groups = hooks
            .entry(event.to_string())
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(bad_data)?;
        for index in (0..groups.len()).rev() {
            let handlers = groups[index]
                .get_mut("hooks")
                .and_then(Value::as_array_mut)
                .ok_or_else(bad_data)?;
            let old_len = handlers.len();
            handlers.retain(|h| !owned(h, source, event));
            if old_len > 0 && handlers.is_empty() {
                groups.remove(index);
            }
        }
        if install {
            let mut group = json!({"hooks":[handler(source, event, exe)]});
            if event == "PreToolUse" {
                group["matcher"] = json!("^AskUserQuestion$");
            }
            groups.push(group);
        }
        if groups.is_empty() && !install {
            // Keep an empty array originally owned by somebody else.
            if original["hooks"][event]
                .as_array()
                .is_some_and(|items| !items.is_empty())
            {
                hooks.remove(event);
            }
        }
    }
    if !install && hooks.is_empty() && original["hooks"].as_object().is_some_and(|o| !o.is_empty()) {
        updated.as_object_mut().ok_or_else(bad_data)?.remove("hooks");
    }
    Ok(updated)
}

fn inspect(source: Source, doc: &Value, exe: &str) -> io::Result<HookStatus> {
    let clean = changed(source, doc, exe, false)?;
    if clean == *doc {
        return Ok(HookStatus::Missing);
    }
    for &event in events(source) {
        let expected = handler(source, event, exe);
        let matching = doc["hooks"][event]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|group| event != "PreToolUse" || group["matcher"] == "^AskUserQuestion$")
            .flat_map(|group| group["hooks"].as_array().into_iter().flatten())
            .filter(|entry| **entry == expected)
            .count();
        if matching != 1 {
            return Ok(HookStatus::Outdated);
        }
    }
    Ok(HookStatus::Installed)
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 || metadata.len() > MAX_CONFIG {
        return Err(bad_data());
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_CONFIG + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG {
        return Err(bad_data());
    }
    Ok(Some(bytes))
}

/// A JSON object with duplicate names can be read by serde_json, but a
/// read/modify/write would silently erase the earlier definitions. Inspect
/// key tokens only after the JSON parser has validated the whole document.
fn unambiguous(text: &[u8]) -> io::Result<()> {
    let mut objects = Vec::new();
    let mut i = 0;
    while i < text.len() {
        match text[i] {
            b'{' => objects.push(std::collections::HashSet::<String>::new()),
            b'}' => {
                objects.pop();
            }
            b'"' => {
                let start = i;
                i += 1;
                while i < text.len() && text[i] != b'"' {
                    if text[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                let end = i + 1;
                if text
                    .get(end..)
                    .is_some_and(|rest| rest.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b':'))
                {
                    let name = serde_json::from_slice(text.get(start..end).ok_or_else(bad_data)?)
                        .map_err(|_| bad_data())?;
                    if !objects.last_mut().ok_or_else(bad_data)?.insert(name) {
                        return Err(bad_data());
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    Ok(())
}

fn document(bytes: Option<&[u8]>) -> io::Result<Value> {
    match bytes {
        None => Ok(json!({})),
        Some(bytes) => {
            let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
            let doc = serde_json::from_slice(text).map_err(|_| bad_data())?;
            unambiguous(text)?;
            Ok(doc)
        }
    }
}

pub(super) fn status(source: Source) -> HookStatus {
    let inspect_file = || -> io::Result<_> {
        let raw = read(&config_path(source)?)?;
        let exe = std::env::current_exe()?;
        inspect(
            source,
            &document(raw.as_deref())?,
            exe.to_str().ok_or_else(bad_data)?,
        )
    };
    inspect_file().unwrap_or(HookStatus::Unreadable)
}

/// Keep a single local backup in the tool's *own* settings folder. Never
/// expose its contents to the UI, diagnostics, or WinDock's config export.
pub(super) fn configure(source: Source, install: bool) -> io::Result<HookStatus> {
    let target = config_path(source)?;
    let parent = target.parent().ok_or_else(bad_data)?;
    // Do not create an absent tool profile as a side effect of enabling AI.
    if !parent.is_dir() || fs::symlink_metadata(parent)?.file_attributes() & 0x400 != 0 {
        return Err(io::ErrorKind::NotFound.into());
    }
    let original = read(&target)?;
    let doc = document(original.as_deref())?;
    let exe = std::env::current_exe()?;
    let exe = exe.to_str().ok_or_else(bad_data)?;
    let next = changed(source, &doc, exe, install)?;
    if next != doc {
        let mut bytes = serde_json::to_vec_pretty(&next).map_err(|_| bad_data())?;
        bytes.push(b'\n');
        if bytes.len() as u64 > MAX_CONFIG {
            return Err(bad_data());
        }
        if let Some(old) = &original {
            write_atomic(&target.with_extension("json.windock-backup"), old, None)?;
        }
        write_atomic(&target, &bytes, Some(original.as_deref()))?;
    }
    inspect(source, &document(read(&target)?.as_deref())?, exe)
}

/// A same-directory replace prevents partially written JSON. A caller
/// editing someone else's settings supplies the exact bytes it read.
pub(super) fn write_atomic(path: &Path, bytes: &[u8], expected: Option<Option<&[u8]>>) -> io::Result<()> {
    write_if_current(path, bytes, expected, || true)
}

pub(super) fn write_if_current(
    path: &Path,
    bytes: &[u8],
    expected: Option<Option<&[u8]>>,
    current: impl FnOnce() -> bool,
) -> io::Result<()> {
    let name = format!(".windock-{}-{}.tmp", std::process::id(), super::model::fresh_id());
    let temp = path.with_file_name(name);
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .open(&temp)?;
    let commit = || -> io::Result<()> {
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if let Some(expected) = expected {
            if read(path)?.as_deref() != expected {
                return Err(io::ErrorKind::WouldBlock.into());
            }
        }
        if !current() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        fs::rename(&temp, path)
    };
    let result = commit();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_only_after_named_consent_and_round_trips_unrelated_hooks() {
        for source in [Source::Codex, Source::Claude] {
            let doc = json!({"theme":"dark","hooks":{"PermissionRequest":[
                {"matcher":"Bash","hooks":[{"type":"command","command":"other-program"}]}
            ]}});
            let exe = r"C:\Program Files\WinDock\macdock.exe";
            let first = changed(source, &doc, exe, true).unwrap();
            assert_eq!(inspect(source, &first, exe).unwrap(), HookStatus::Installed);
            assert_eq!(changed(source, &first, exe, true).unwrap(), first);
            assert_eq!(inspect(source, &first, "new.exe").unwrap(), HookStatus::Outdated);
            assert_eq!(changed(source, &first, "new.exe", false).unwrap(), doc);
            assert!(first["hooks"]["PreToolUse"].is_null() == (source == Source::Codex));
        }
    }

    #[test]
    fn malformed_and_unsafe_hook_configs_are_never_replaced() {
        for invalid in [
            json!([]),
            json!({"hooks":null}),
            json!({"hooks":{"Stop":"custom"}}),
            json!({"hooks":{"Stop":[{"custom":true}]}}),
        ] {
            assert!(changed(Source::Codex, &invalid, "app.exe", true).is_err());
        }
        assert!(changed(Source::Codex, &json!({}), "a%VAR%/app.exe", true).is_err());
        assert!(document(Some(b"{truncated")).is_err());
        assert!(document(Some(b"")).is_err());
        assert!(document(Some(br#"{"hooks":{},"h\u006foks":{}}"#)).is_err());
        assert!(document(Some(br#"{"a":{"b":"\\"},"b":{"b":1}}"#)).is_ok());
        assert!(!local_profile(Path::new(r"\\example\share\profile")));
        assert!(!local_profile(Path::new(r"C:\work\..\remote")));
        assert!(local_profile(Path::new(r"C:\program files\profile")));
    }
}
