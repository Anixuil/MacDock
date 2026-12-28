//! Single background scanner. The first visit reads a bounded head and tail,
//! subsequent visits read only complete new lines. A disabled source is
//! removed from the working set before the next pass.
use super::hooks::{self, HookStatus};
use super::model::{folder, short, Key, Phase, Session, Source, SESSION_AGE};
use super::records::{dsh_checkpoint, DshPending, LocalLimit, Stream};
use super::{database, targets};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const HEAD: u64 = 256 * 1024;
const TAIL: u64 = 640 * 1024;
const MAX_ACTIVE_LOGS: usize = 96;
const DIRECTORY_INTERVAL: i64 = 12;

#[derive(Default)]
pub(super) struct Snapshot {
    pub sessions: BTreeMap<Key, Session>,
    pub hooks: BTreeMap<Source, HookStatus>,
    pub local_limits: Option<(i64, Vec<LocalLimit>)>,
    pub found: BTreeSet<Source>,
    pub errors: BTreeSet<Source>,
}

impl Snapshot {
    fn insert(&mut self, mut session: Session, now: i64) {
        if session.updated < now - SESSION_AGE || session.updated > now + 120 {
            return;
        }
        session.expire(now);
        if self
            .sessions
            .get(&session.key)
            .is_none_or(|v| session.updated > v.updated)
        {
            self.sessions.insert(session.key.clone(), session);
        }
    }
}

#[derive(Default)]
struct CachedStream {
    info: Option<(u64, u64)>,
    next: u64,
    state: Stream,
}

#[derive(Default)]
struct CachedDatabase {
    changed: Option<(u64, u64)>,
    rows: Vec<Session>,
}

#[derive(Default)]
pub(super) struct Scanner {
    selected: BTreeSet<Source>,
    next_walk: i64,
    files: Vec<(Source, PathBuf)>,
    streams: HashMap<PathBuf, CachedStream>,
    db: HashMap<PathBuf, CachedDatabase>,
    titles: HashMap<String, String>,
    title_mtime: u64,
    last_doubao: Option<Session>,
    next_doubao: i64,
    dsh_pending: HashMap<PathBuf, (u64, Option<String>)>,
}

fn seconds(modified: io::Result<SystemTime>) -> i64 {
    modified
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|age| age.as_secs() as i64)
        .unwrap_or_default()
}

fn local(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        && path.is_absolute()
}

fn regular(path: &Path) -> Option<Metadata> {
    let meta = fs::symlink_metadata(path).ok()?;
    (meta.file_attributes() & 0x400 == 0 && meta.is_file()).then_some(meta)
}

fn dir(path: &Path) -> bool {
    local(path) && fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & 0x400 == 0 && m.is_dir())
}

fn json_file(path: &Path, max: u64) -> Option<Value> {
    if regular(path)?.len() > max {
        return None;
    }
    let mut data = Vec::new();
    File::open(path).ok()?.take(max + 1).read_to_end(&mut data).ok()?;
    if data.len() as u64 > max {
        return None;
    }
    serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data)).ok()
}

fn log_matches(source: Source, path: &Path) -> bool {
    let file = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    match source {
        Source::DeepSeek => file.starts_with("session-") && file.ends_with(".json"),
        Source::Kimi => {
            file == "wire.jsonl"
                && path.parent().is_some_and(|p| {
                    p.file_name().is_some_and(|n| n == "main")
                        || p.parent()
                            .is_none_or(|p| p.file_name().is_none_or(|n| n != "agents"))
                })
        }
        Source::Codex => file.starts_with("rollout-") && file.ends_with(".jsonl"),
        _ => file.ends_with(".jsonl") && !file.starts_with("agent-"),
    }
}

fn walk(
    source: Source,
    root: &Path,
    depth: usize,
    cut: i64,
    budget: &mut usize,
    found: &mut Vec<(i64, Source, PathBuf)>,
    cancel: &AtomicBool,
) {
    if !dir(root) || *budget == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else { return };
    let mut children = Vec::new();
    for entry in entries.flatten() {
        if *budget == 0 || cancel.load(Ordering::Relaxed) {
            return;
        }
        *budget -= 1;
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.file_attributes() & 0x400 != 0 {
            continue;
        }
        if meta.is_dir() && depth > 0 && entry.file_name() != "subagents" {
            children.push(path);
        } else if meta.is_file() && log_matches(source, &path) {
            let modified = seconds(meta.modified());
            if modified >= cut {
                found.push((modified, source, path));
            }
        }
    }
    // Codex groups rollouts by year/month/day; a resumed session can also
    // live under an older date, so never use today's folder alone.
    children.sort_unstable_by(|a, b| b.cmp(a));
    for path in children {
        if *budget == 0 {
            break;
        }
        walk(source, &path, depth - 1, cut, budget, found, cancel);
    }
}

/// Return the byte position after the last complete line. For a large inline
/// media record, skip its body rather than allocating a line-sized buffer.
fn visit(
    file: &mut (impl Read + Seek),
    start: u64,
    end: u64,
    skip_partial: bool,
    mut line: impl FnMut(&Value),
) -> io::Result<u64> {
    file.seek(SeekFrom::Start(start))?;
    let mut data = Vec::new();
    file.take(end.saturating_sub(start)).read_to_end(&mut data)?;
    let mut done = start;
    for (index, raw) in data.split_inclusive(|c| *c == b'\n').enumerate() {
        if raw.last() != Some(&b'\n') {
            break;
        }
        done += raw.len() as u64;
        if (skip_partial && index == 0) || raw.len() > HEAD as usize {
            continue;
        }
        if let Ok(v) = serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw)) {
            line(&v);
        }
    }
    Ok(done)
}

fn kimi_dir(path: &Path) -> Option<&Path> {
    let parent = path.parent()?;
    if parent.file_name()? == "main" && parent.parent()?.file_name()? == "agents" {
        parent.parent()?.parent()
    } else {
        Some(parent)
    }
}

fn stream_update(cached: &mut CachedStream, source: Source, path: &Path, meta: &Metadata) -> io::Result<()> {
    let fingerprint = (meta.last_write_time(), meta.len());
    if cached.info == Some(fingerprint) {
        return Ok(());
    }
    let mut file = File::open(path)?;
    let mut offset = cached.next;
    let modified = seconds(meta.modified());
    if offset > meta.len() || cached.info.is_some_and(|(_, n)| n == meta.len()) {
        cached.state = Stream::default();
        offset = 0;
    }
    let base = if source == Source::Kimi {
        kimi_dir(path).and_then(Path::file_name)
    } else {
        path.file_stem()
    }
    .and_then(|s| s.to_str())
    .unwrap_or_default();
    let read = |v: &Value| cached.state.apply(source, base, v, modified);
    if meta.len().saturating_sub(offset) > TAIL {
        if offset == 0 {
            visit(&mut file, 0, HEAD, false, read)?;
        }
        offset = meta.len() - TAIL;
        cached.next = visit(&mut file, offset, meta.len(), true, |v| {
            cached.state.apply(source, base, v, modified)
        })?;
    } else {
        cached.next = visit(&mut file, offset, meta.len(), false, read)?;
    }
    cached.info = Some(fingerprint);
    Ok(())
}

/// DSH stores a succession of small Zstandard frames, one or more events per
/// frame. Only follow active checkpoints. Never run the DSH client or keep
/// any text from its replies. Ignore incomplete last frames during a write.
fn dsh_waiting(path: &Path) -> Option<String> {
    const MAX_INPUT: u64 = 4 * 1024 * 1024;
    const MAX_OUTPUT: u64 = 12 * 1024 * 1024;
    let length = regular(path)?.len();
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(length.saturating_sub(MAX_INPUT)))
        .ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_INPUT).read_to_end(&mut bytes).ok()?;
    let magic = b"\x28\xb5\x2f\xfd";
    let mut rest = bytes.as_slice();
    let mut parser = DshPending::default();
    let mut budget = MAX_OUTPUT;
    for _ in 0..2048 {
        let Some(next) = rest.windows(4).position(|p| p == magic) else {
            break;
        };
        rest = &rest[next..];
        if rest.len() < 6 || budget == 0 {
            break;
        }
        // Limit frame window and declared single-segment output before the
        // decoder allocates either. The retained input is bounded separately.
        let flags = rest[4];
        let trusted_size = if flags & 0x20 == 0 {
            rest[5] < 13 * 8
        } else {
            let dict = [0, 1, 2, 4][(flags & 3) as usize];
            let width = [1, 2, 4, 8][(flags >> 6) as usize];
            let Some(size) = rest.get(5 + dict..5 + dict + width) else {
                break;
            };
            let mut n = [0; 8];
            n[..width].copy_from_slice(size);
            u64::from_le_bytes(n) <= MAX_OUTPUT
        };
        if !trusted_size {
            break;
        }
        let Ok(mut decoder) = ruzstd::decoding::StreamingDecoder::new(rest) else {
            rest = &rest[4..];
            continue;
        };
        let mut data = Vec::new();
        let count = match decoder.by_ref().take(budget + 1).read_to_end(&mut data) {
            Ok(count) if count as u64 <= budget => count,
            _ => break,
        };
        budget -= count as u64;
        rest = decoder.into_inner();
        for raw in data.split(|b| *b == b'\n') {
            if raw.len() > HEAD as usize {
                continue;
            }
            if let Ok(value) = serde_json::from_slice(raw) {
                parser.apply(&value);
            }
        }
    }
    parser.waiting()
}

fn dsh_log(checkpoint: &Path) -> Option<PathBuf> {
    let id = checkpoint.file_stem()?;
    let root = checkpoint.ancestors().nth(4)?.join("sessions");
    if !dir(&root) {
        return None;
    }
    for shard in fs::read_dir(root).ok()?.flatten().take(512) {
        let sub = shard.path().join(id);
        if !dir(&shard.path()) || !dir(&sub) {
            continue;
        }
        let entries = fs::read_dir(sub).ok()?;
        return entries.flatten().map(|e| e.path()).find(|path| {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
            name.starts_with("session.v") && name.ends_with(".jsonl.zstd")
        });
    }
    None
}

impl Scanner {
    fn discover(&mut self, home: &Path, app: Option<&Path>, now: i64, cancel: &AtomicBool) {
        let mut recent = Vec::new();
        for &source in &self.selected {
            let base = hooks::tool_dir(source, home);
            let mut budget = 16_384;
            let mut scan = |root: PathBuf, depth| {
                walk(
                    source,
                    &root,
                    depth,
                    now - SESSION_AGE,
                    &mut budget,
                    &mut recent,
                    cancel,
                )
            };
            match source {
                Source::Codex => scan(base.join("sessions"), 4),
                Source::Claude | Source::WorkBuddy | Source::CodeBuddy => scan(base.join("projects"), 2),
                Source::Kimi => {
                    scan(base.join("sessions"), 4);
                    let old = std::env::var_os("KIMI_SHARE_DIR")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| home.join(".kimi"));
                    scan(old.join("sessions"), 2);
                }
                Source::DeepSeek => {
                    let mut roots = vec![base, home.join(".dsh-beta")];
                    if let Some(app) = app {
                        roots.push(app.join("dsh-desktop/harness"));
                    }
                    for root in roots {
                        scan(root.join("storages/session_projcache/sessions"), 0);
                    }
                }
                _ => {}
            }
        }
        recent.sort_unstable_by_key(|row| std::cmp::Reverse(row.0));
        self.files = recent
            .into_iter()
            .take(MAX_ACTIVE_LOGS)
            .map(|(_, s, p)| (s, p))
            .collect();
        self.streams
            .retain(|path, _| self.files.iter().any(|(_, file)| file == path));
        self.next_walk = now + DIRECTORY_INTERVAL;
    }

    fn codex_titles(&mut self, home: &Path) {
        let index = hooks::tool_dir(Source::Codex, home).join("session_index.jsonl");
        if !local(&index) {
            return;
        }
        let Some(meta) = regular(&index) else {
            self.titles.clear();
            self.title_mtime = 0;
            return;
        };
        if self.title_mtime == meta.last_write_time() {
            return;
        }
        let Ok(mut file) = File::open(index) else { return };
        let offset = meta.len().saturating_sub(TAIL);
        let mut titles = HashMap::new();
        let result = visit(&mut file, offset, meta.len(), offset > 0, |v| {
            if let (Some(id), Some(name)) = (v["id"].as_str(), v["thread_name"].as_str()) {
                if id.len() <= 180 && !name.trim().is_empty() {
                    titles.insert(id.to_owned(), short(name, 120));
                }
            }
        });
        if result.is_ok() {
            self.titles = titles;
            self.title_mtime = meta.last_write_time();
        }
    }

    fn databases(
        &mut self,
        home: &Path,
        app: Option<&Path>,
        out: &mut Snapshot,
        now: i64,
        cancel: &AtomicBool,
    ) {
        let mut files = Vec::new();
        for &source in &self.selected {
            match source {
                Source::Cursor => {
                    if let Some(app) = app {
                        files.push((source, app.join("Cursor/User/globalStorage/state.vscdb")));
                    }
                }
                Source::Antigravity => {
                    for folder in ["antigravity", "antigravity-cli", "antigravity-ide"] {
                        files.push((
                            source,
                            home.join(".gemini")
                                .join(folder)
                                .join("conversation_summaries.db"),
                        ));
                    }
                }
                Source::Hermes => {
                    let mut roots = vec![hooks::tool_dir(source, home)];
                    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
                        roots.push(PathBuf::from(local).join("hermes"));
                    }
                    for root in roots {
                        if !dir(&root) {
                            continue;
                        }
                        files.push((source, root.join("state.db")));
                        if let Ok(subdirs) = fs::read_dir(root.join("profiles")) {
                            for profile in subdirs.flatten().take(16).filter(|p| dir(&p.path())) {
                                files.push((source, profile.path().join("state.db")));
                            }
                        }
                    }
                }
                Source::MiniMax => files.push((source, home.join(".minimax/v2/sqlite/runtime-state.sqlite"))),
                _ => {}
            }
        }
        self.db.retain(|p, _| files.iter().any(|(_, db)| p == db));
        for (source, file) in files {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            if !local(&file) {
                continue;
            }
            let Some(meta) = regular(&file) else { continue };
            out.found.insert(source);
            let mut wal = file.as_os_str().to_owned();
            wal.push("-wal");
            let signature = (
                meta.last_write_time(),
                regular(Path::new(&wal)).map_or(0, |m| m.last_write_time()),
            );
            let entry = self.db.entry(file.clone()).or_default();
            if entry.changed != Some(signature) {
                if let Some(rows) = database::sessions(source, &file) {
                    entry.rows = rows;
                    entry.changed = Some(signature);
                } else {
                    out.errors.insert(source);
                }
            }
            for row in &entry.rows {
                out.insert(row.clone(), now);
            }
        }
    }

    pub(super) fn run(
        &mut self,
        selected: BTreeSet<Source>,
        inspect_hooks: bool,
        force: bool,
        cancel: &AtomicBool,
    ) -> Snapshot {
        let mut out = Snapshot::default();
        let now = crate::ai_usage::now();
        let Some(home) = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .filter(|p| local(p))
        else {
            return out;
        };
        let app = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .filter(|p| local(p));
        if self.selected != selected {
            self.selected = selected;
            self.next_walk = 0;
            if !self.selected.contains(&Source::Codex) {
                self.titles.clear();
                self.title_mtime = 0;
            }
            if !self.selected.contains(&Source::Doubao) {
                self.last_doubao = None;
            }
        }
        if force || now >= self.next_walk {
            self.discover(&home, app.as_deref(), now, cancel);
        }
        if cancel.load(Ordering::Acquire) {
            return out;
        }
        if self.selected.contains(&Source::Codex) {
            self.codex_titles(&home);
        }
        if inspect_hooks {
            for source in [Source::Claude, Source::Codex] {
                if cancel.load(Ordering::Acquire) {
                    return out;
                }
                if self.selected.contains(&source) {
                    out.hooks.insert(source, hooks::status(source));
                }
            }
        }
        let mut active_logs = HashSet::new();
        for (source, path) in &self.files {
            if cancel.load(Ordering::Acquire) {
                return out;
            }
            let Some(meta) = regular(path) else { continue };
            let modified = seconds(meta.modified());
            if modified < now - SESSION_AGE {
                continue;
            }
            out.found.insert(*source);
            if *source == Source::DeepSeek {
                let id = path
                    .file_stem()
                    .and_then(|p| p.to_str())
                    .unwrap_or("")
                    .trim_start_matches("session-");
                let Some(mut row) = json_file(path, TAIL).and_then(|v| dsh_checkpoint(id, &v, modified))
                else {
                    continue;
                };
                if row.phase == Phase::Running {
                    if let Some(log) = dsh_log(path) {
                        if let Some(meta) = regular(&log) {
                            active_logs.insert(log.clone());
                            let entry = self.dsh_pending.entry(log.clone()).or_default();
                            if entry.0 != meta.last_write_time() {
                                *entry = (meta.last_write_time(), dsh_waiting(&log));
                            }
                            if let Some(tool) = &entry.1 {
                                row.tool = tool.clone();
                                row.phase = Phase::Waiting;
                                row.updated = seconds(meta.modified());
                            }
                        }
                    }
                }
                out.insert(row, now);
                continue;
            }
            let cache = self.streams.entry(path.clone()).or_default();
            if stream_update(cache, *source, path, &meta).is_err() {
                out.errors.insert(*source);
                continue;
            }
            let Some(mut row) = cache.state.row.clone() else {
                continue;
            };
            if *source == Source::Codex {
                if let Some(title) = self.titles.get(&row.key.id) {
                    row.title = title.clone();
                }
                if !cache.state.limits.is_empty()
                    && out
                        .local_limits
                        .as_ref()
                        .is_none_or(|p| cache.state.last_usage > p.0)
                {
                    out.local_limits = Some((cache.state.last_usage, cache.state.limits.clone()));
                }
            }
            if *source == Source::Kimi {
                if let Some(state) = kimi_dir(path).and_then(|root| json_file(&root.join("state.json"), HEAD))
                {
                    if state["archived"] == true {
                        continue;
                    }
                    if let Some(title) = state["title"].as_str() {
                        row.title = short(title, 120);
                    }
                    if let Some(dir) = state["work_dir"].as_str().or_else(|| state["cwd"].as_str()) {
                        row.project = folder(dir);
                    }
                }
            }
            out.insert(row, now);
        }
        self.dsh_pending.retain(|path, _| active_logs.contains(path));
        self.databases(&home, app.as_deref(), &mut out, now, cancel);
        if self.selected.contains(&Source::Doubao) && !cancel.load(Ordering::Acquire) {
            if now >= self.next_doubao || force {
                self.last_doubao = targets::doubao(now, self.last_doubao.as_ref());
                self.next_doubao = now + 5;
            }
            if let Some(row) = &self.last_doubao {
                out.found.insert(Source::Doubao);
                out.insert(row.clone(), now);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn incomplete_and_oversized_records_never_hide_the_next_complete_event() {
        let mut bytes = b"{\"n\":1}\n".to_vec();
        bytes.extend(vec![b'X'; HEAD as usize + 50]);
        bytes.extend_from_slice(b"\n{\"n\":2}\n{\"n\":");
        let mut rows = Vec::new();
        let end = bytes.len() as u64;
        let next = visit(&mut Cursor::new(&bytes), 0, end, false, |v| {
            rows.push(v["n"].as_i64().unwrap())
        })
        .unwrap();
        assert_eq!(rows, [1, 2]);
        bytes.extend_from_slice(b"3}\n");
        visit(&mut Cursor::new(&bytes), next, bytes.len() as u64, false, |v| {
            rows.push(v["n"].as_i64().unwrap())
        })
        .unwrap();
        assert_eq!(rows, [1, 2, 3]);
    }

    #[test]
    fn agent_sublogs_and_network_paths_are_excluded() {
        assert!(!local(Path::new(r"\\remote\share\settings")));
        assert!(!log_matches(Source::Claude, Path::new("agent-test.jsonl")));
        assert!(!log_matches(
            Source::Kimi,
            Path::new("session/agents/helper/wire.jsonl")
        ));
        assert!(log_matches(
            Source::Kimi,
            Path::new("session/agents/main/wire.jsonl")
        ));
    }
}
