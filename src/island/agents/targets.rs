//! Resolve a known conversation or an unambiguous user window. Never issue
//! commands to a terminal, infer approvals from window titles or force focus.
use super::approvals::Signal;
use super::model::{short, Host, Key, Phase, Session, Source};
use crate::shell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use windows::core::{PCWSTR, PWSTR, VARIANT};
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_NamePropertyId,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

fn image_path(pid: u32) -> Option<PathBuf> {
    let mut wide = vec![0u16; 32_768];
    let mut count = wide.len() as u32;
    // SAFETY: count is in WCHARs and the process handle is not retained.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(wide.as_mut_ptr()), &mut count);
        let _ = CloseHandle(handle);
        ok.ok()?;
    }
    Some(PathBuf::from(OsString::from_wide(wide.get(..count as usize)?)))
}

pub(super) fn is_same_binary(pid: u32) -> bool {
    let Some(path) = image_path(pid) else { return false };
    std::env::current_exe().is_ok_and(|exe| exe == path)
}

fn desktop(source: Source, name: &str) -> bool {
    match source {
        Source::Claude => name == "claude.exe",
        Source::Codex => matches!(name, "chatgpt.exe" | "codex.exe"),
        Source::DeepSeek => matches!(
            name,
            "deepseek harness.exe" | "dsh desktop.exe" | "dsh desktop beta.exe" | "dsh next.exe"
        ),
        Source::WorkBuddy => name == "workbuddy.exe",
        Source::Cursor => name == "cursor.exe",
        Source::Kimi => name == "kimi.exe",
        Source::CodeBuddy => name == "codebuddy.exe",
        Source::Antigravity => matches!(name, "antigravity.exe" | "antigravity ide.exe"),
        Source::MiniMax => matches!(name, "minimax.exe" | "minimax code.exe" | "mmx.exe"),
        Source::Doubao => matches!(name, "doubao.exe" | "doubaowork.exe"),
        _ => false,
    }
}

fn terminal(name: &str) -> bool {
    matches!(
        name,
        "windowsterminal.exe"
            | "wezterm-gui.exe"
            | "alacritty.exe"
            | "conhost.exe"
            | "mintty.exe"
            | "orca.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "cmd.exe"
    )
}

fn editor(name: &str) -> bool {
    matches!(
        name,
        "code.exe" | "code - insiders.exe" | "cursor.exe" | "windsurf.exe" | "vscodium.exe" | "trae.exe"
    )
}

/// Called by a pipe worker, never from a frame. Only public process names
/// and parent PIDs are inspected, not command lines or process memory.
pub(super) fn originating_process(mut pid: u32, source: Source) -> Option<u32> {
    let mut parents = HashMap::new();
    // SAFETY: the snapshot outlives traversal, and PROCESSENTRY32W carries
    // its required size for the first and subsequent calls.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut read = Process32FirstW(snapshot, &mut entry);
        while read.is_ok() {
            let n = entry
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(entry.szExeFile.len());
            let image = String::from_utf16_lossy(&entry.szExeFile[..n]).to_ascii_lowercase();
            parents.insert(entry.th32ProcessID, (entry.th32ParentProcessID, image));
            read = Process32NextW(snapshot, &mut entry);
        }
        let _ = CloseHandle(snapshot);
    }
    let mut owner = None;
    for _ in 0..16 {
        let Some((parent, _)) = parents.get(&pid) else {
            break;
        };
        if *parent == 0 || *parent == pid {
            break;
        }
        pid = *parent;
        let Some((_, name)) = parents.get(&pid) else { break };
        if name == "explorer.exe" {
            break;
        }
        if desktop(source, name) || editor(name) || terminal(name) {
            owner = Some(pid);
            if editor(name) || name == "chatgpt.exe" || name == "windowsterminal.exe" {
                break;
            }
        }
    }
    owner
}

fn caption(hwnd: HWND) -> String {
    let mut text = [0u16; 512];
    // SAFETY: only the window caption is queried, using a bounded buffer.
    let n = unsafe { GetWindowTextW(hwnd, &mut text) }.max(0) as usize;
    short(&String::from_utf16_lossy(&text[..n]), 256)
}

fn labels_session(title: &str, row: &Session) -> bool {
    let title = title.to_lowercase();
    [&row.title, &row.project]
        .into_iter()
        .any(|candidate| candidate.chars().count() >= 3 && title.contains(&candidate.to_lowercase()))
}

pub(super) fn focused(row: &Session, foreground: isize) -> bool {
    if foreground == 0 {
        return false;
    }
    let hwnd = HWND(foreground as _);
    let pid = shell::window_pid(hwnd);
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    if row.pid == Some(pid) {
        return true;
    }
    // A single desktop process can own several unrelated conversations.
    // Do not clear every row merely because the app is in the foreground.
    if !labels_session(&caption(hwnd), row) {
        return false;
    }
    shell::exe_name(pid).is_some_and(|name| {
        let name = name.to_ascii_lowercase();
        desktop(row.key.source, &name) || editor(&name) || terminal(&name)
    })
}

fn desktop_matches(source: Source, foreground: &str, owner: Option<&str>) -> bool {
    // A background terminal or editor running the same tool is a distinct
    // session host. Its approval still belongs in the island.
    desktop(source, foreground) && !owner.is_some_and(|name| terminal(name) || editor(name))
}

pub(super) fn foreground_matches(signal: &Signal) -> bool {
    // SAFETY: we use the foreground handle only as a snapshot.
    let hwnd = unsafe { GetForegroundWindow() };
    let pid = shell::window_pid(hwnd);
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    if signal.pid == Some(pid) {
        return true;
    }
    let Some(name) = shell::exe_name(pid).map(|s| s.to_ascii_lowercase()) else {
        return false;
    };
    let owner = signal
        .pid
        .and_then(shell::exe_name)
        .map(|s| s.to_ascii_lowercase());
    desktop_matches(signal.key.source, &name, owner.as_deref())
        || ((editor(&name) || terminal(&name))
            && !signal.project.is_empty()
            && caption(hwnd)
                .to_lowercase()
                .contains(&signal.project.to_lowercase()))
}

fn windows() -> Vec<(HWND, u32, String)> {
    unsafe extern "system" fn add(hwnd: HWND, param: LPARAM) -> BOOL {
        if !IsWindowVisible(hwnd).as_bool() {
            return true.into();
        }
        let pid = shell::window_pid(hwnd);
        if pid != 0 && pid != std::process::id() {
            // SAFETY: EnumWindows invokes this callback synchronously with
            // the pointer to the local Vec below.
            (*(param.0 as *mut Vec<(HWND, u32)>)).push((hwnd, pid));
        }
        true.into()
    }
    let mut found: Vec<(HWND, u32)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(add), LPARAM((&mut found as *mut Vec<(HWND, u32)>) as isize));
    }
    let mut cache = HashMap::new();
    found
        .into_iter()
        .filter_map(|(h, pid)| {
            let image = cache
                .entry(pid)
                .or_insert_with(|| shell::exe_name(pid).map(|s| s.to_ascii_lowercase()));
            Some((h, pid, image.clone()?))
        })
        .collect()
}

fn deep_link(row: &Session) -> Option<String> {
    let id = row.key.link_id()?;
    match (row.key.source, row.host) {
        (Source::Codex, Host::Desktop) => Some(format!("codex://threads/{id}")),
        (Source::Codex, Host::Editor) => Some(format!("vscode://openai.chatgpt/local/{id}")),
        (Source::Claude, Host::Editor) => Some(format!("vscode://anthropic.claude-code/open?session={id}")),
        (Source::Claude, Host::Desktop) if id.starts_with("local_") => {
            Some(format!("claude://code/continue?session={id}"))
        }
        _ => None,
    }
}

pub(super) fn open_link(url: &str) -> bool {
    let address = shell::wide(url);
    // SAFETY: callers supply only fixed HTTPS URLs or a validated session
    // identifier inserted into an allowlisted application URI.
    unsafe {
        ShellExecuteW(
            HWND::default(),
            windows::core::w!("open"),
            PCWSTR(address.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
        .0 as isize
            > 32
    }
}

/// More than one plausible terminal is a failure, not permission to guess.
pub(super) fn jump(row: &Session) -> bool {
    if deep_link(row).is_some_and(|link| open_link(&link)) {
        return true;
    }
    let mut candidates = Vec::new();
    for (hwnd, pid, name) in windows() {
        let personal = desktop(row.key.source, &name);
        let terminal = terminal(&name) || editor(&name);
        if !personal && !terminal {
            continue;
        }
        let title = caption(hwnd);
        if title.is_empty() {
            continue;
        }
        let pid_match = row.pid == Some(pid);
        let titled = labels_session(&title, row);
        if !personal && !pid_match && !titled {
            continue;
        }
        let score = (pid_match, personal, titled);
        candidates.push((score, hwnd, pid));
    }
    candidates.sort_by_key(|row| std::cmp::Reverse(row.0));
    let Some(&(score, hwnd, pid)) = candidates.first() else {
        return false;
    };
    if candidates.get(1).is_some_and(|r| r.0 == score) || shell::window_pid(hwnd) != pid {
        return false;
    }
    shell::activate_visible(hwnd, pid);
    true
}

/// Observe only public button names in Doubao's own window. An inaccessible
/// UI tree is unknown, not an indication that an answer finished.
pub(super) fn doubao(now: i64, prior: Option<&Session>) -> Option<Session> {
    let (hwnd, pid, _) = windows()
        .into_iter()
        .find(|(h, _, name)| desktop(Source::Doubao, name) && !caption(*h).is_empty())?;
    let mut row = Session::new(Key::new(Source::Doubao, "desktop")?);
    row.host = Host::Desktop;
    row.title = short(&caption(hwnd), 100);
    row.pid = Some(pid);
    // SAFETY: called on a dedicated COM-initialized worker. COM objects are
    // local to it and never cross the channel to the UI.
    let snapshot = unsafe {
        let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let element = automation.ElementFromHandle(hwnd).ok()?;
        let find = |name: &str| {
            automation
                .CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(name))
                .ok()
        };
        let mut condition = find("停止生成")?;
        for name in ["停止回答", "停止输出", "Stop generating"] {
            condition = automation.CreateOrCondition(&condition, &find(name)?).ok()?;
        }
        element
            .FindAll(TreeScope_Descendants, &condition)
            .ok()?
            .Length()
            .ok()?
            > 0
    };
    row.updated = now;
    let previous = prior.filter(|p| p.pid == row.pid && p.title == row.title);
    if snapshot {
        if let Some(old) = previous.filter(|p| p.phase == Phase::Running) {
            row.turn = old.turn.clone();
        } else {
            row.turn = now.to_string();
        }
        row.phase = Phase::Running;
        row.user_turn = true;
    } else if let Some(old) = previous {
        row = old.clone();
        if row.phase == Phase::Running && now.saturating_sub(row.updated) >= 3 {
            row.finish(Phase::Done, now);
        }
    }
    Some(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desktop_window_does_not_hide_requests_from_another_known_host() {
        assert!(!desktop_matches(
            Source::Codex,
            "chatgpt.exe",
            Some("windowsterminal.exe")
        ));
        assert!(!desktop_matches(Source::Codex, "codex.exe", Some("code.exe")));
        assert!(!desktop_matches(Source::Claude, "claude.exe", Some("pwsh.exe")));
        assert!(desktop_matches(Source::Codex, "chatgpt.exe", Some("codex.exe")));
        assert!(desktop_matches(Source::Claude, "claude.exe", None));
    }

    #[test]
    fn links_require_the_right_host_and_a_safe_identifier() {
        let mut row = Session::new(Key::new(Source::Codex, "thread-id").unwrap());
        row.host = Host::Desktop;
        assert_eq!(deep_link(&row).as_deref(), Some("codex://threads/thread-id"));
        row.host = Host::Terminal;
        assert_eq!(deep_link(&row), None);
        row.host = Host::Editor;
        row.key.id = "thread?command=open".into();
        assert_eq!(deep_link(&row), None);
    }
}
