//! Clipboard restore is deliberately separate from preference migration.
//! Each attempt is local, temporary, content-free in the preview and bound to
//! two explicit decisions. The second decision consumes the inspected data,
//! not a newly opened path that might now refer to something else.
mod format;

use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{
    GetDriveTypeW, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE};
use windows::Win32::UI::Shell::{
    Common::COMDLG_FILTERSPEC, FileOpenDialog, IFileOpenDialog, FOS_DONTADDTORECENT, FOS_FILEMUSTEXIST,
    FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_NODEREFERENCELINKS, SIGDN_FILESYSPATH,
};

use super::history::History;
use super::*;

pub(super) const RESTORE: u8 = 32;
const INCLUDE: u8 = 33;
const PICK: u8 = 34;
const INSPECT: u8 = 35;
const APPEND: u8 = 36;
const ADD: u8 = 37;
const CANCEL: u8 = 38;
const MAX_INPUT: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    Invalid,
    Local,
    Limit,
    NoHistory,
    Cancelled,
    Store,
}
type Outcome<T> = Result<T, Failure>;

impl Failure {
    fn label(self) -> &'static str {
        t(match self {
            Self::Invalid => "Invalid or damaged Fly Island 3.7.1 backup. No items added.",
            Self::Local => {
                "Choose a local JSON file. Network, cloud placeholders and redirected paths are unavailable."
            }
            Self::Limit => "This import exceeds a size or history limit. No items added.",
            Self::NoHistory => "This backup has no clipboard history.",
            Self::Cancelled => "Restore cancelled.",
            Self::Store => "Cannot save the restored items. The existing history was kept.",
        })
    }
}

#[derive(Default)]
struct Batch {
    merged: History,
    counts: [usize; 3],
    duplicates: usize,
    skipped: usize,
}

impl Batch {
    fn added(&self) -> usize {
        self.counts.iter().sum()
    }
    fn summary(&self, rich: bool) -> String {
        let mut stats = vec![format!("{} {}", t("Text"), self.counts[0])];
        if rich {
            stats.push(format!("{} {}", t("File lists"), self.counts[1]));
            stats.push(format!("{} {}", t("Images"), self.counts[2]));
        }
        stats.push(format!("{} {}", t("Duplicates"), self.duplicates));
        stats.push(format!("{} {}", t("Skipped"), self.skipped));
        stats.join(" · ")
    }
}

fn choose(owner: isize) -> Option<PathBuf> {
    if owner == 0 {
        return None;
    }
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?
            | FOS_FORCEFILESYSTEM
            | FOS_FILEMUSTEXIST
            | FOS_NODEREFERENCELINKS
            | FOS_DONTADDTORECENT
            | FOS_NOCHANGEDIR;
        dialog.SetOptions(options).ok()?;
        dialog
            .SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: w!("Fly Island 3.7.1 · JSON"),
                pszSpec: w!("*.json"),
            }])
            .ok()?;
        dialog.Show(HWND(owner as _)).ok()?;
        let file = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let chosen = file.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(file.0.cast()));
        chosen
    }
}

fn local_bytes(path: &Path, stop: &AtomicBool) -> Outcome<Vec<u8>> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(Failure::Local);
    };
    let Prefix::Disk(drive) = prefix.kind() else {
        return Err(Failure::Local);
    };
    if !matches!(parts.next(), Some(Component::RootDir))
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        return Err(Failure::Local);
    }
    let root = [drive as u16, b':' as u16, b'\\' as u16, 0];
    if !matches!(
        unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) },
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK
    ) {
        return Err(Failure::Local);
    }
    let refused = FILE_ATTRIBUTE_REPARSE_POINT.0
        | FILE_ATTRIBUTE_OFFLINE.0
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
        | FILE_ATTRIBUTE_RECALL_ON_OPEN.0;
    let mut checked = PathBuf::from(format!("{}:\\", drive as char));
    for component in parts {
        let Component::Normal(name) = component else {
            return Err(Failure::Local);
        };
        let s = name.to_str().ok_or(Failure::Local)?;
        if s.contains([':', '\0']) || s.ends_with([' ', '.']) {
            return Err(Failure::Local);
        }
        checked.push(name);
        if stop.load(Ordering::Acquire) {
            return Err(Failure::Cancelled);
        }
        let attributes = fs::symlink_metadata(&checked)
            .map_err(|_| Failure::Local)?
            .file_attributes();
        if attributes & refused != 0 {
            return Err(Failure::Local);
        }
    }
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(&checked)
        .map_err(|_| Failure::Local)?;
    let meta = file.metadata().map_err(|_| Failure::Local)?;
    if !meta.is_file() || meta.file_attributes() & refused != 0 {
        return Err(Failure::Local);
    }
    if meta.len() > MAX_INPUT {
        return Err(Failure::Limit);
    }
    let mut data = Vec::new();
    data.try_reserve_exact(meta.len() as usize)
        .map_err(|_| Failure::Limit)?;
    let mut chunk = [0; 65_536];
    loop {
        if stop.load(Ordering::Acquire) {
            return Err(Failure::Cancelled);
        }
        let n = file.read(&mut chunk).map_err(|_| Failure::Local)?;
        if n == 0 {
            break;
        }
        if data.len() + n > meta.len() as usize {
            return Err(Failure::Invalid);
        }
        data.extend_from_slice(&chunk[..n]);
    }
    if data.len() != meta.len() as usize {
        return Err(Failure::Invalid);
    }
    Ok(data)
}

struct Reader {
    cancel: Arc<AtomicBool>,
    result: mpsc::Receiver<Outcome<Batch>>,
}
impl Drop for Reader {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

enum Phase {
    Choose,
    Selected(u32, PathBuf),
    Reading(Reader),
    Preview(Batch, Option<u32>),
    Saving(usize),
    Finished(usize),
    Error(Failure),
}

pub(super) struct Restore {
    phase: Phase,
    label: String,
    owner: isize,
    started: Instant,
    rich: bool,
    permission: (bool, bool),
    limit: usize,
}

fn token(op: u8) -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    key(NEXT.fetch_add(1, Ordering::Relaxed), op)
}

fn permissions(ctx: &Context<'_>) -> (bool, bool) {
    (
        ctx.on("clipboard"),
        ctx.on("clipboard") && ctx.on("clipboard_rich"),
    )
}

impl Restore {
    pub fn new(ctx: &Context<'_>, limit: usize) -> Self {
        Self {
            phase: Phase::Choose,
            label: String::new(),
            owner: ctx.window,
            started: Instant::now(),
            rich: false,
            permission: permissions(ctx),
            limit,
        }
    }

    pub fn valid(&self, ctx: &Context<'_>, limit: usize) -> bool {
        self.permission == permissions(ctx)
            && self.limit == limit
            && ctx.enabled
            && (self.started.elapsed() < Duration::from_secs(180) || matches!(self.phase, Phase::Saving(_)))
    }

    pub fn reviewing(&self) -> bool {
        !matches!(self.phase, Phase::Finished(_))
    }

    fn mode(&self) -> &'static str {
        t(if self.rich {
            "Text, local file references and embedded static PNG images"
        } else {
            "Text only. Images and file lists will be skipped."
        })
    }

    pub fn rows(&self, out: &mut Vec<Row>) {
        out.push(Row::heading(t("Restore Fly Island history")));
        out.push(Row::text(t("Fly Island 3.7.1 · Format 1 JSON only. Recording pauses during review. No settings, permissions or system clipboard changes.")));
        out.push(Row::text(self.mode()));
        if !self.label.is_empty() {
            out.push(Row::text(format!("{}  {}", t("Selected backup"), self.label)));
        }
        match &self.phase {
            Phase::Choose | Phase::Selected(..) | Phase::Error(_) => {
                if let Phase::Error(reason) = self.phase {
                    out.push(Row::text(reason.label()));
                }
                if self.permission.1 {
                    out.push(Row::toggle(
                        button(INCLUDE),
                        t("Include eligible images and files this time"),
                        self.rich,
                    ));
                } else {
                    out.push(Row::text(t("Image and file restore requires both clipboard permissions and a separate choice for this import.")));
                }
                out.push(Row::text(format!(
                    "{} · {} {}",
                    t("Backup up to 256 MiB. Up to 500 source items. Text up to 1 MiB."),
                    self.limit,
                    t("items and 48 MiB total after merging.")
                )));
                if self.rich {
                    out.push(Row::text(t("Only embedded static PNGs up to 10 MiB and local data paths. Network paths and executable references are skipped.")));
                }
                out.push(actions(0, [(PICK, "Choose backup"), (CANCEL, "Cancel")]));
            }
            Phase::Reading(_) => {
                out.push(Row::text(t("Checking the selected backup…")));
                out.push(actions(0, [(CANCEL, "Cancel")]));
            }
            Phase::Preview(batch, _) => {
                out.push(Row::text(batch.summary(self.rich)));
                out.push(Row::text(t("Existing items, favorites and remarks will be kept. Imported copies are encrypted for this Windows account.")));
                if batch.added() > 0 {
                    out.push(actions(0, [(APPEND, "Review and add"), (CANCEL, "Cancel")]));
                } else {
                    out.push(actions(0, [(CANCEL, "Back to history")]));
                }
            }
            Phase::Saving(_) => out.push(Row::text(t("Saving protected history…"))),
            Phase::Finished(n) => {
                out.push(Row::text(format!("{} {n}", t("Added"))));
                out.push(actions(0, [(CANCEL, "Back to history")]));
            }
        }
    }

    pub fn poll(&mut self, store: &Store<History>) -> bool {
        match &self.phase {
            Phase::Reading(job) => {
                self.phase = match job.result.try_recv() {
                    Ok(Ok(batch)) => Phase::Preview(batch, None),
                    Ok(Err(e)) => Phase::Error(e),
                    Err(mpsc::TryRecvError::Disconnected) => Phase::Error(Failure::Invalid),
                    Err(mpsc::TryRecvError::Empty) => return false,
                };
                true
            }
            Phase::Saving(n) if !store.staging() => {
                self.phase = if store.failed {
                    Phase::Error(Failure::Store)
                } else {
                    Phase::Finished(*n)
                };
                true
            }
            _ => false,
        }
    }

    fn read(&mut self, file: PathBuf, current: History, host: isize) {
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let (tx, result) = mpsc::channel();
        let (rich, limit) = (self.rich, self.limit);
        let started = std::thread::Builder::new()
            .name("island-clip-recovery".into())
            .spawn(move || {
                let batch = local_bytes(&file, &stop).and_then(|buffer| {
                    let com = rich && unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
                    let parsed = format::scan(&buffer, rich, &current, limit, &stop);
                    if com {
                        unsafe {
                            CoUninitialize();
                        }
                    }
                    parsed
                });
                if !stop.load(Ordering::Acquire) && tx.send(batch).is_ok() {
                    wake(host);
                }
            });
        self.phase = if started.is_ok() {
            Phase::Reading(Reader { cancel, result })
        } else {
            Phase::Error(Failure::Local)
        };
    }

    /// None closes the temporary flow without changing the recording policy.
    pub fn act(
        &mut self,
        ctx: &Context<'_>,
        action: Action,
        store: &mut Store<History>,
    ) -> Option<Vec<Effect>> {
        if self.owner != ctx.window || self.permission != permissions(ctx) {
            return None;
        }
        match action {
            Action::Click(id) if op(id) == CANCEL => return None,
            Action::Click(id) if op(id) == INCLUDE && self.permission.1 => {
                self.rich = !self.rich;
                self.label.clear();
                self.phase = Phase::Choose;
            }
            Action::Click(id) if op(id) == PICK && !store.failed && !store.saving() => {
                self.phase = Phase::Choose;
                self.label.clear();
                if let Some(path) = choose(ctx.window) {
                    self.label = display(&path);
                    let ticket = token(INSPECT);
                    self.phase = Phase::Selected(ticket, path);
                    self.started = Instant::now();
                    let message = format!(
                        "{}\n\n{}\n\n{}",
                        t("Read clipboard history from this local backup?"),
                        self.label,
                        self.mode()
                    );
                    return Some(vec![Effect::Confirm(ticket, message)]);
                }
            }
            Action::Confirmed(id) if matches!(&self.phase, Phase::Selected(n, _) if id == *n) => {
                if let Phase::Selected(_, path) = std::mem::replace(&mut self.phase, Phase::Choose) {
                    self.read(path, store.data.clone(), ctx.host);
                }
            }
            Action::Click(id) if op(id) == APPEND => {
                if let Phase::Preview(batch, approval) = &mut self.phase {
                    if batch.added() == 0 {
                        return None;
                    }
                    let ticket = token(ADD);
                    *approval = Some(ticket);
                    let message = format!(
                        "{}\n\n{}\n{}\n\n{}  {} → {}",
                        t("Add these copies to the encrypted local history?"),
                        self.label,
                        batch.summary(self.rich),
                        t("Saved items"),
                        store.data.entries.len(),
                        batch.merged.entries.len()
                    );
                    return Some(vec![Effect::Confirm(ticket, message)]);
                }
            }
            Action::Confirmed(id) if matches!(&self.phase, Phase::Preview(_, Some(ticket)) if *ticket == id) => {
                if let Phase::Preview(batch, _) = std::mem::replace(&mut self.phase, Phase::Choose) {
                    let n = batch.added();
                    self.phase =
                        if n > 0 && batch.merged.entries.len() <= self.limit && store.stage(batch.merged) {
                            Phase::Saving(n)
                        } else {
                            Phase::Error(Failure::Store)
                        };
                }
            }
            _ => return Some(vec![]),
        }
        Some(vec![Effect::Refresh])
    }
}

fn display(path: &Path) -> String {
    let source = path.to_string_lossy().replace(
        |c: char| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'),
        "�",
    );
    if source.chars().count() <= 320 {
        source
    } else {
        let first: String = source.chars().take(110).collect();
        let last: String = source
            .chars()
            .rev()
            .take(206)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("{first}…{last}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_defaults_to_text_and_cannot_reuse_a_confirmation_across_windows_or_permissions() {
        let settings = json!({"clipboard":true, "clipboard_rich":true});
        let ctx = Context {
            host: 0,
            window: 71,
            page: Some(Page::Clipboard),
            settings: &settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        };
        let mut flow = Restore::new(&ctx, 75);
        let mut store = Store::<History>::default();
        store.ready = true;
        assert!(!flow.rich);
        flow.act(&ctx, Action::Click(button(INCLUDE)), &mut store);
        assert!(flow.rich);
        let mut batch = Batch::default();
        batch.counts[0] = 1;
        batch
            .merged
            .insert(history::Body::text("example".into()).unwrap(), 1, 75);
        flow.phase = Phase::Preview(batch, None);
        let confirmation = flow.act(&ctx, Action::Click(button(APPEND)), &mut store).unwrap();
        let [Effect::Confirm(id, _)] = confirmation.as_slice() else {
            panic!()
        };
        assert!(store.data.entries.is_empty() && !store.staging());
        let disabled = json!({"clipboard":true});
        let changed = Context {
            settings: &disabled,
            ..ctx
        };
        assert!(!flow.valid(&changed, 75));
        assert!(flow.act(&changed, Action::Confirmed(*id), &mut store).is_none());
        let other = Context { window: 72, ..ctx };
        assert!(flow.act(&other, Action::Confirmed(*id), &mut store).is_none());
        assert!(flow
            .act(&ctx, Action::Confirmed(id.wrapping_add(256)), &mut store)
            .unwrap()
            .is_empty());
        assert!(flow
            .act(&ctx, Action::Click(button(CANCEL)), &mut store)
            .is_none());
        assert!(store.data.entries.is_empty() && !store.staging());
    }
}
