//! Removable volumes. A selection retains the volume GUID and file identity;
//! revalidate both after confirmation so a reused drive letter is not a target.
use super::{files::path_wide, media::Outcome};
use crate::{
    i18n::t,
    island::api::{wake, Action, Context, Effect, InputKind, Page, Row},
    shell,
};
use serde_json::json;
use std::{
    fs,
    mem::size_of,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{s, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, HWND},
        Storage::FileSystem::*,
        System::{
            DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard},
            Ioctl::*,
            Ole::{OleInitialize, OleUninitialize, CF_HDROP},
            WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE},
            IO::DeviceIoControl,
        },
        UI::{
            Shell::*,
            WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL},
        },
    },
};

const STALE: &str = "The drive or file changed. Refresh and try again.";
const ERROR: &str = "Storage operation failed";
const PAGE: usize = 18;
const REFRESH: u32 = 1;
const ROOT: u32 = 2;
const UP: u32 = 3;
const OPEN: u32 = 4;
const FILES: u32 = 5;
const FOLDER: u32 = 6;
const PASTE: u32 = 7;
const EJECT: u32 = 8;
const MONITOR: u32 = 9;
const PREV: u32 = 10;
const NEXT: u32 = 11;
const COPY: u32 = 12;
const SHELF: u32 = 13;
const RENAME: u32 = 14;
const DELETE: u32 = 15;
const CANCEL: u32 = 16;
const REVEAL: u32 = 17;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Volume {
    root: PathBuf,
    identity: String,
    label: String,
    free: u64,
    total: u64,
}

fn mount_id(root: &Path) -> Option<String> {
    let mut buf = [0u16; 128];
    unsafe {
        GetVolumeNameForVolumeMountPointW(PCWSTR(path_wide(root).as_ptr()), &mut buf).ok()?;
    }
    Some(String::from_utf16_lossy(
        &buf[..buf.iter().position(|&c| c == 0)?],
    ))
}

fn removable_bus(letter: char) -> bool {
    unsafe {
        let name = shell::wide(&format!(r"\\.\{letter}:"));
        let Ok(device) = CreateFileW(
            PCWSTR(name.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) else {
            return false;
        };
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceProperty,
            QueryType: PropertyStandardQuery,
            ..Default::default()
        };
        let mut bytes = [0u8; 2048];
        let mut read = 0;
        let ok = DeviceIoControl(
            device,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&query as *const STORAGE_PROPERTY_QUERY).cast()),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(bytes.as_mut_ptr().cast()),
            bytes.len() as u32,
            Some(&mut read),
            None,
        )
        .is_ok();
        let _ = CloseHandle(device);
        if !ok || read < size_of::<STORAGE_DEVICE_DESCRIPTOR>() as u32 {
            return false;
        }
        let descriptor = bytes
            .as_ptr()
            .cast::<STORAGE_DEVICE_DESCRIPTOR>()
            .read_unaligned();
        [BusTypeUsb, BusTypeSd, BusTypeMmc].contains(&descriptor.BusType)
    }
}

fn volumes() -> Vec<Volume> {
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();
    for i in 0..26 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = PathBuf::from(format!("{letter}:\\"));
        let path = path_wide(&root);
        let drive = unsafe { GetDriveTypeW(PCWSTR(path.as_ptr())) };
        if drive != DRIVE_REMOVABLE && !(drive == DRIVE_FIXED && removable_bus(letter)) {
            continue;
        }
        let Some(identity) = mount_id(&root) else { continue };
        let mut buf = [0u16; 256];
        let (mut free, mut total) = (0, 0);
        unsafe {
            let _ = GetVolumeInformationW(PCWSTR(path.as_ptr()), Some(&mut buf), None, None, None, None);
            let _ = GetDiskFreeSpaceExW(PCWSTR(path.as_ptr()), Some(&mut free), Some(&mut total), None);
        }
        let name = String::from_utf16_lossy(&buf[..buf.iter().position(|&v| v == 0).unwrap_or(buf.len())]);
        drives.push(Volume {
            root,
            identity,
            label: format!("{letter}:  {name}"),
            free,
            total,
        });
    }
    drives
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Entry {
    path: PathBuf,
    dir: bool,
    created: u64,
    modified: u64,
    size: u64,
}
impl Entry {
    fn read(path: PathBuf) -> Option<Self> {
        let meta = fs::symlink_metadata(&path).ok()?;
        if meta.file_attributes()
            & (FILE_ATTRIBUTE_SYSTEM.0 | FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_REPARSE_POINT.0)
            != 0
        {
            return None;
        }
        Some(Self {
            path,
            dir: meta.is_dir(),
            created: meta.creation_time(),
            modified: meta.last_write_time(),
            size: meta.len(),
        })
    }
    fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
}

fn valid_leaf(value: &str) -> bool {
    let stem = value
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !value.trim().is_empty()
        && value.encode_utf16().count() <= 255
        && !value.ends_with(['.', ' '])
        && !value.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "NUL" | "AUX" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}

fn validate(volume: &Volume, dir: &Path, entry: Option<&Entry>) -> Outcome<()> {
    if mount_id(&volume.root).as_ref() != Some(&volume.identity) {
        return Err(STALE);
    }
    let relative = dir.strip_prefix(&volume.root).map_err(|_| STALE)?;
    let mut prefix = volume.root.clone();
    for part in relative.components() {
        let std::path::Component::Normal(leaf) = part else {
            return Err(STALE);
        };
        prefix.push(leaf);
        let info = fs::symlink_metadata(&prefix).map_err(|_| STALE)?;
        if !info.is_dir() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(STALE);
        }
    }
    if let Some(item) = entry {
        if item.path.parent() != Some(dir) || Entry::read(item.path.clone()).as_ref() != Some(item) {
            return Err(STALE);
        }
    }
    Ok(())
}

fn clipboard_files(owner: isize) -> Vec<String> {
    unsafe {
        if OpenClipboard(HWND(owner as _)).is_err() {
            return Vec::new();
        }
        let read = || -> Option<Vec<String>> {
            let data = HDROP(GetClipboardData(CF_HDROP.0 as u32).ok()?.0);
            let count = DragQueryFileW(data, u32::MAX, None);
            if count == 0 || count > 256 {
                return None;
            }
            let mut paths = Vec::new();
            for i in 0..count {
                let len = DragQueryFileW(data, i, None);
                if len == 0 || len > 32767 {
                    return None;
                }
                let mut buf = vec![0u16; len as usize + 1];
                if DragQueryFileW(data, i, Some(&mut buf)) != len {
                    return None;
                }
                paths.push(String::from_utf16(&buf[..len as usize]).ok()?);
            }
            Some(paths)
        };
        let result = read().unwrap_or_default();
        let _ = CloseClipboard();
        result
    }
}

fn shell_operation(from: &[PathBuf], destination: Option<&Path>) -> Outcome<()> {
    if from.is_empty()
        || from
            .iter()
            .any(|p| !p.is_absolute() || p.as_os_str().encode_wide().any(|v| v == 0 || v == 42 || v == 63))
    {
        return Err(ERROR);
    }
    let mut src = Vec::new();
    for path in from {
        src.extend(path_wide(path));
    }
    src.push(0);
    let mut dst = destination.map(path_wide).unwrap_or_default();
    dst.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: if destination.is_some() { FO_COPY } else { FO_DELETE },
        pFrom: PCWSTR(src.as_ptr()),
        pTo: PCWSTR(dst.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0
            | FOF_WANTNUKEWARNING.0
            | FOF_NORECURSEREPARSE.0
            | FOF_NO_CONNECTED_ELEMENTS.0
            | FOF_RENAMEONCOLLISION.0) as u16,
        ..Default::default()
    };
    let result = unsafe { SHFileOperationW(&mut op) };
    if op.fAnyOperationsAborted.as_bool() {
        return Err("Cancelled");
    }
    if result != 0 {
        return Err(ERROR);
    }
    Ok(())
}

/// Request the Explorer verb; never force dismount, lock, or power down a disk.
fn eject(v: &Volume) -> Outcome<()> {
    const BUSY: &str = "Windows could not eject this drive. Close files and retry.";
    unsafe {
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(path_wide(&v.root).as_ptr()), None).map_err(|_| BUSY)?;
        let menu: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject).map_err(|_| BUSY)?;
        let popup = CreatePopupMenu().map_err(|_| BUSY)?;
        let available = menu.QueryContextMenu(popup, 0, 1, 0x7fff, CMF_NORMAL).is_ok();
        let _ = DestroyMenu(popup);
        if !available {
            return Err(BUSY);
        }
        let command = CMINVOKECOMMANDINFO {
            cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
            lpVerb: s!("Eject"),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        menu.InvokeCommand(&command).map_err(|_| BUSY)?;
    }
    Ok(())
}

fn quantity(bytes: u64) -> String {
    let value = bytes as f64;
    if bytes >= 1 << 30 {
        format!("{:.1} GiB", value / (1u64 << 30) as f64)
    } else if bytes >= 1 << 20 {
        format!("{:.1} MiB", value / 1_048_576.)
    } else if bytes >= 1024 {
        format!("{:.1} KiB", value / 1024.)
    } else {
        format!("{bytes} B")
    }
}

enum Work {
    Scan,
    List,
    Open,
    Reveal(Entry),
    Rename(Entry, String),
    Delete(Entry),
    Paste(Vec<PathBuf>),
    Eject,
}

impl Work {
    fn writes(&self) -> bool {
        matches!(
            self,
            Work::Rename(..) | Work::Delete(_) | Work::Paste(_) | Work::Eject
        )
    }
}

enum Update {
    Scanned(Vec<Volume>),
    Listed(PathBuf, Vec<Entry>, bool),
    Changed(&'static str),
    EjectSent,
    Opened,
}

fn operation(work: Work, v: Option<Volume>, dir: PathBuf, cancel: &AtomicBool) -> Outcome<Update> {
    if matches!(work, Work::Scan) {
        return Ok(Update::Scanned(volumes()));
    }
    let v = v.ok_or(STALE)?;
    let entry = match &work {
        Work::Rename(item, _) | Work::Delete(item) | Work::Reveal(item) => Some(item),
        _ => None,
    };
    validate(&v, &dir, entry)?;
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled");
    }
    match work {
        Work::List => {
            let mut items = Vec::new();
            let mut capped = false;
            for e in fs::read_dir(&dir).map_err(|_| ERROR)?.flatten() {
                if cancel.load(Ordering::Acquire) {
                    return Err("Cancelled");
                }
                if items.len() == 2048 {
                    capped = true;
                    break;
                }
                if let Some(item) = Entry::read(e.path()) {
                    items.push(item);
                }
            }
            items.sort_by_cached_key(|e| (!e.dir, e.name().to_lowercase()));
            Ok(Update::Listed(dir, items, capped))
        }
        Work::Open => {
            shell::launch(&dir.to_string_lossy());
            Ok(Update::Opened)
        }
        Work::Reveal(entry) => {
            shell::show_in_explorer(&entry.path.to_string_lossy());
            Ok(Update::Opened)
        }
        Work::Rename(entry, new_name) => {
            if !valid_leaf(&new_name) {
                return Err("Choose a valid file name");
            }
            let dst = entry.path.with_file_name(new_name);
            let from = path_wide(&entry.path);
            let to = path_wide(&dst);
            // Never replace an existing destination.
            unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVEFILE_WRITE_THROUGH) }
                .map_err(|_| ERROR)?;
            Ok(Update::Changed("Renamed"))
        }
        Work::Delete(item) => {
            shell_operation(&[item.path], None)?;
            Ok(Update::Changed("Removed"))
        }
        Work::Paste(items) => {
            if items
                .iter()
                .any(|p| p.as_os_str().is_empty() || p.file_name().is_none() || dir.starts_with(p))
            {
                return Err(ERROR);
            }
            shell_operation(&items, Some(&dir))?;
            Ok(Update::Changed("Files copied"))
        }
        Work::Eject => {
            eject(&v)?;
            Ok(Update::EjectSent)
        }
        Work::Scan => unreachable!(),
    }
}

#[derive(Default)]
pub(super) struct Storage {
    drives: Vec<Volume>,
    selected: Option<Volume>,
    directory: PathBuf,
    entries: Vec<Entry>,
    file: Option<Entry>,
    page: usize,
    capped: bool,
    serial: u32,
    buttons: Vec<u32>,
    pending: Option<(u32, Work)>,
    busy: Option<(Receiver<Outcome<Update>>, Arc<AtomicBool>)>,
    scan: bool,
    rename_draft: Option<(Entry, String)>,
    last_scan: Option<Instant>,
    changed: bool,
    seen: bool,
    notice: Option<&'static str>,
}

impl Storage {
    fn new_id(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1).max(1024);
        self.serial
    }

    fn rebuild(&mut self) {
        let count = if self.selected.is_some() {
            self.entries.len()
        } else {
            self.drives.len()
        };
        self.buttons = (0..count).map(|_| self.new_id()).collect();
    }

    pub fn stop(&mut self) {
        if let Some((_, cancel)) = self.busy.take() {
            cancel.store(true, Ordering::Release);
        }
        *self = Self {
            serial: self.serial,
            ..Self::default()
        };
    }

    fn run(&mut self, ctx: &Context, work: Work, dir: PathBuf) -> Vec<Effect> {
        self.run_job(ctx, work, dir, None)
    }

    fn write(&mut self, ctx: &Context, work: Work, gate: &super::writes::Gate) -> Vec<Effect> {
        let Some(permit) = gate.acquire(ctx.host) else {
            return vec![];
        };
        self.run_job(ctx, work, self.directory.clone(), Some(permit))
    }

    fn run_job(
        &mut self,
        ctx: &Context,
        work: Work,
        dir: PathBuf,
        permit: Option<super::writes::Permit>,
    ) -> Vec<Effect> {
        // Reject an untracked mutation even if a future call site accidentally
        // passes it to the scan/list path.
        if work.writes() != permit.is_some() {
            return vec![Effect::Toast(t(ERROR).into())];
        }
        if self.busy.is_some() {
            return Vec::new();
        }
        let (send, recv) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let alive = cancel.clone();
        let current = self.selected.clone();
        let host = ctx.host;
        let scan = matches!(work, Work::Scan);
        if scan {
            self.last_scan = Some(Instant::now());
            self.changed = false;
        }
        let job = std::thread::Builder::new()
            .name("island-volumes".into())
            .spawn(move || {
                let _permit = permit;
                if alive.load(Ordering::Acquire) {
                    return;
                }
                let ole = unsafe { OleInitialize(None) }.is_ok();
                let update = operation(work, current, dir, &alive);
                if !alive.load(Ordering::Acquire) && send.send(update).is_ok() {
                    wake(host);
                }
                if ole {
                    unsafe {
                        OleUninitialize();
                    }
                }
            });
        if job.is_err() {
            return vec![Effect::Toast(t(ERROR).into())];
        }
        self.busy = Some((recv, cancel));
        self.scan = scan;
        vec![Effect::Refresh]
    }

    /// A metadata refresh may be discarded; a user-initiated write may not.
    /// Hold the selected identity for the real worker to revalidate before I/O.
    fn ready_for_action(&mut self) -> bool {
        if self.scan {
            if let Some((_, cancel)) = self.busy.take() {
                cancel.store(true, Ordering::Release);
            }
            self.scan = false;
            self.changed = true;
        }
        self.busy.is_none()
    }

    fn take_rename(&mut self, id: u32, name: String) -> Option<Work> {
        if !matches!(self.pending.as_ref(),Some((ticket,Work::Rename(..))) if *ticket==id) {
            return None;
        }
        if !self.ready_for_action() {
            return None;
        }
        let (_, Work::Rename(item, _)) = self.pending.take()? else {
            return None;
        };
        self.rename_draft = Some((item.clone(), name.clone()));
        Some(Work::Rename(item, name))
    }

    pub fn back(&mut self, ctx: &Context, gate: &super::writes::Gate) -> Option<Vec<Effect>> {
        if self.selected.is_none() {
            return None;
        }
        let action = if self.file.is_some() { CANCEL } else { UP };
        Some(self.act(ctx, Action::Click(action), gate))
    }

    pub fn poll(&mut self, ctx: &Context, changed: bool) -> Vec<Effect> {
        let mut out = Vec::new();
        let active = ctx.page == Some(Page::Storage);
        let monitor = ctx.on("system_storage_watch");
        self.changed |= changed;
        if !ctx.enabled {
            self.stop();
            return out;
        }
        // Do not advance the scan or replace a directory beneath a native
        // edit/confirmation. Hotplug remains latched until the dialog closes.
        if ctx.typing && active && self.pending.is_some() {
            return out;
        }
        if let Some((rx, _)) = &self.busy {
            let message = match rx.try_recv() {
                Ok(data) => data,
                Err(TryRecvError::Empty) => return out,
                Err(TryRecvError::Disconnected) => Err(ERROR),
            };
            self.busy = None;
            self.scan = false;
            match message {
                Ok(Update::Scanned(drives)) => {
                    if self.seen && monitor && !ctx.quiet {
                        if let Some(added) = drives
                            .iter()
                            .find(|v| !self.drives.iter().any(|old| old.identity == v.identity))
                        {
                            out.push(Effect::Toast(format!(
                                "{} · {}",
                                t("Drive connected"),
                                added.label
                            )));
                        }
                    }
                    self.seen = true;
                    if let Some(old) = self.selected.as_ref() {
                        let same = drives
                            .iter()
                            .find(|v| v.identity == old.identity && v.root == old.root)
                            .cloned();
                        if same.is_none() {
                            self.entries.clear();
                            self.file = None;
                            self.pending = None;
                            self.rename_draft = None;
                            self.notice = Some("Drive disconnected");
                        }
                        self.selected = same;
                    }
                    if self.drives != drives {
                        self.drives = drives;
                        if self.selected.is_none() {
                            self.rebuild();
                        }
                    }
                }
                Ok(Update::Listed(dir, items, capped)) => {
                    self.directory = dir;
                    self.entries = items;
                    self.file = None;
                    self.capped = capped;
                    self.page = 0;
                    self.rebuild();
                }
                Ok(Update::Changed(msg)) => {
                    self.notice = Some(msg);
                    self.file = None;
                    self.rename_draft = None;
                    if active {
                        return self.run(ctx, Work::List, self.directory.clone());
                    }
                    self.changed = true;
                }
                Ok(Update::EjectSent) => {
                    self.notice = Some("Eject requested. Wait for Windows to confirm.");
                    self.selected = None;
                    self.entries.clear();
                    self.file = None;
                    self.drives.clear();
                    self.changed = true;
                    self.seen = false;
                    self.rebuild();
                }
                Ok(Update::Opened) => {}
                Err(msg) => {
                    self.notice = Some(msg);
                    if msg == STALE {
                        self.selected = None;
                        self.pending = None;
                        self.entries.clear();
                        self.file = None;
                        self.changed = true;
                        self.rebuild();
                    }
                }
            }
            if active {
                out.push(Effect::Refresh);
            }
        }
        if !active && !monitor {
            self.stop();
            return out;
        }
        if !active {
            self.entries.clear();
            self.selected = None;
            self.file = None;
            self.pending = None;
            self.rename_draft = None;
            if self.buttons.len() != self.drives.len() {
                self.rebuild();
            }
        }
        if self.changed
            || self
                .last_scan
                .is_none_or(|at| at.elapsed() > Duration::from_secs(30))
        {
            out.extend(self.run(ctx, Work::Scan, PathBuf::new()));
        }
        out
    }

    pub fn rows(&self, ctx: &Context) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some(msg) = self.notice {
            rows.push(Row::text(t(msg)));
        }
        if self.busy.is_some() && (!self.scan || self.drives.is_empty()) {
            rows.push(Row::text(t("Working…")));
            return rows;
        }
        if let Some(v) = self.selected.as_ref() {
            rows.push(Row::heading(v.label.clone()));
            rows.push(Row::text(self.directory.to_string_lossy().to_string()));
            if let Some(file) = self.file.as_ref() {
                rows.push(Row::heading(file.name()));
                if !file.dir {
                    rows.push(Row::text(quantity(file.size)));
                }
                if file.dir {
                    rows.push(Row::buttons([(FOLDER, t("Open folder"))]));
                }
                rows.push(Row::buttons([
                    (COPY, t("Copy")),
                    (SHELF, t("To shelf")),
                    (REVEAL, t("Show file")),
                ]));
                rows.push(Row::buttons([
                    (RENAME, t("Rename")),
                    (DELETE, t("Delete…")),
                    (CANCEL, t("Back")),
                ]));
            } else {
                rows.push(Row::buttons([
                    (ROOT, t("All drives")),
                    (UP, t("Up")),
                    (OPEN, t("Explorer")),
                ]));
                rows.push(Row::buttons([
                    (FILES, t("Refresh")),
                    (PASTE, t("Paste files")),
                    (EJECT, t("Eject…")),
                ]));
                if self.capped {
                    rows.push(Row::text(t(
                        "Showing up to 2,048 items. Use Explorer for the rest.",
                    )));
                }
                if self.entries.is_empty() {
                    rows.push(Row::text(t("No visible files")));
                }
                for (item, &id) in self
                    .entries
                    .iter()
                    .zip(&self.buttons)
                    .skip(self.page * PAGE)
                    .take(PAGE)
                {
                    let detail = if item.dir {
                        t("Folder").to_owned()
                    } else {
                        quantity(item.size)
                    };
                    rows.push(Row::item(id, item.name(), detail));
                }
                if self.entries.len() > PAGE {
                    rows.push(Row::buttons([(PREV, t("Previous")), (NEXT, t("Next"))]));
                }
            }
        } else {
            rows.push(Row::toggle(
                MONITOR,
                t("Notify when a drive connects"),
                ctx.on("system_storage_watch"),
            ));
            rows.push(Row::buttons([(REFRESH, t("Refresh"))]));
            if self.drives.is_empty() {
                rows.push(Row::text(t("No external drives connected")));
            }
            for (v, &id) in self.drives.iter().zip(&self.buttons) {
                let info = if v.total > 0 {
                    format!("{} {} / {}", quantity(v.free), t("free"), quantity(v.total))
                } else {
                    t("Capacity unavailable").to_owned()
                };
                rows.push(Row::item(id, &v.label, info));
            }
        }
        rows
    }

    fn confirm(&mut self, work: Work, message: String) -> Vec<Effect> {
        let id = self.new_id();
        self.pending = Some((id, work));
        vec![Effect::Confirm(id, message)]
    }

    fn paste(&mut self, paths: Vec<String>) -> Vec<Effect> {
        if self.selected.is_none() || paths.is_empty() || paths.len() > 256 {
            return vec![Effect::Toast(t("Select a drive and copy up to 256 files").into())];
        }
        let msg = format!(
            "{} ({})\n{}",
            t("Copy files to this folder?"),
            paths.len(),
            self.directory.display()
        );
        self.confirm(Work::Paste(paths.into_iter().map(PathBuf::from).collect()), msg)
    }

    pub fn act(&mut self, ctx: &Context, action: Action, gate: &super::writes::Gate) -> Vec<Effect> {
        if !ctx.enabled || gate.closed() {
            return vec![];
        }
        if let Action::Edited(id, name) = action {
            if let Some(job) = self.take_rename(id, name) {
                return self.write(ctx, job, gate);
            }
            return vec![Effect::Toast(t(STALE).into())];
        }
        if !self.ready_for_action() {
            return vec![];
        }
        let id = match action {
            Action::Drop(paths) => return self.paste(paths),
            Action::Confirmed(id) => {
                if self.pending.as_ref().is_some_and(|p| p.0 == id) {
                    if let Some((_, work)) = self.pending.take() {
                        return self.write(ctx, work, gate);
                    }
                }
                return vec![];
            }
            Action::Drag(id) => {
                if let Some(item) = self
                    .buttons
                    .iter()
                    .position(|&n| n == id)
                    .and_then(|i| self.entries.get(i))
                {
                    crate::island::tools::drag_files(ctx.window, &[item.path.to_string_lossy().to_string()]);
                }
                return vec![];
            }
            Action::Click(id) => id,
            _ => return vec![],
        };
        self.pending = None;
        self.notice = None;
        let dir = self.directory.clone();
        match id {
            MONITOR => {
                return vec![Effect::Set(
                    "system_storage_watch".into(),
                    json!(!ctx.on("system_storage_watch")),
                )]
            }
            REFRESH => return self.run(ctx, Work::Scan, PathBuf::new()),
            ROOT => {
                self.file = None;
                self.selected = None;
                self.entries.clear();
                self.rebuild();
            }
            UP => {
                if self.selected.as_ref().is_some_and(|v| v.root != dir) {
                    if let Some(parent) = dir.parent() {
                        return self.run(ctx, Work::List, parent.to_owned());
                    }
                } else {
                    self.selected = None;
                    self.entries.clear();
                    self.rebuild();
                }
            }
            FILES => return self.run(ctx, Work::List, dir),
            OPEN => return self.run(ctx, Work::Open, dir),
            PASTE => return self.paste(clipboard_files(ctx.window)),
            EJECT => {
                if let Some(vol) = self.selected.clone() {
                    return self.confirm(Work::Eject, format!("{}  {}", t("Eject this drive?"), vol.label));
                }
            }
            CANCEL => {
                self.file = None;
                return vec![Effect::PopScroll];
            }
            NEXT => self.page = (self.page + 1).min(self.entries.len().saturating_sub(1) / PAGE),
            PREV => self.page = self.page.saturating_sub(1),
            COPY | SHELF | DELETE | RENAME | FOLDER | REVEAL => {
                let Some(file) = self.file.clone() else {
                    return vec![];
                };
                let path = vec![file.path.to_string_lossy().to_string()];
                return match id {
                    COPY => vec![Effect::Toast(
                        t(if crate::island::tools::copy_files(ctx.window, &path) {
                            "File copied"
                        } else {
                            "Could not update the clipboard"
                        })
                        .into(),
                    )],
                    SHELF => vec![Effect::Shelf(path)],
                    FOLDER if file.dir => self.run(ctx, Work::List, file.path),
                    DELETE => {
                        let msg = format!(
                            "{}\n{}",
                            t("Delete this item? Removable drives may bypass the Recycle Bin."),
                            file.path.display()
                        );
                        self.confirm(Work::Delete(file), msg)
                    }
                    RENAME => {
                        let ticket = self.new_id();
                        let name = self
                            .rename_draft
                            .as_ref()
                            .filter(|(original, _)| *original == file)
                            .map_or_else(|| file.name(), |(_, name)| name.clone());
                        self.pending = Some((ticket, Work::Rename(file, String::new())));
                        vec![Effect::Edit(ticket, t("Rename").into(), name, InputKind::Line)]
                    }
                    REVEAL => self.run(ctx, Work::Reveal(file), dir),
                    _ => vec![],
                };
            }
            _ => {
                let Some(i) = self.buttons.iter().position(|&n| n == id) else {
                    return vec![];
                };
                if self.selected.is_none() {
                    if let Some(v) = self.drives.get(i).cloned() {
                        let root = v.root.clone();
                        self.selected = Some(v);
                        self.directory = root.clone();
                        self.entries.clear();
                        return self.run(ctx, Work::List, root);
                    }
                } else {
                    self.file = self.entries.get(i).cloned();
                    if self.file.is_some() {
                        return vec![Effect::PushScroll];
                    }
                }
            }
        }
        vec![Effect::Refresh]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_must_drain_shell_mutations_but_never_wait_for_enumeration() {
        let file = Entry {
            path: "Synthetic.txt".into(),
            dir: false,
            created: 0,
            modified: 0,
            size: 10,
        };
        assert!(!Work::Scan.writes() && !Work::List.writes() && !Work::Open.writes());
        assert!(!Work::Reveal(file.clone()).writes());
        assert!(Work::Rename(file.clone(), "New name".into()).writes());
        assert!(Work::Delete(file).writes());
        assert!(Work::Eject.writes() && Work::Paste(vec![]).writes());
    }

    #[test]
    fn saving_a_rename_preempts_a_scan_and_keeps_the_draft_for_retry() {
        let item = Entry {
            path: PathBuf::from(r"D:\example.txt"),
            dir: false,
            created: 1,
            modified: 2,
            size: 3,
        };
        let (send, recv) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut storage = Storage {
            pending: Some((19, Work::Rename(item.clone(), String::new()))),
            busy: Some((recv, cancelled.clone())),
            scan: true,
            ..Storage::default()
        };
        assert!(storage.take_rename(10, "stale".into()).is_none());
        assert!(!cancelled.load(Ordering::Acquire));
        let proposal = storage.take_rename(19, "新名称.txt".into()).unwrap();
        assert!(matches!(proposal,Work::Rename(file,name) if file==item&&name=="新名称.txt"));
        assert!(cancelled.load(Ordering::Acquire) && storage.busy.is_none() && storage.changed);
        assert!(send.send(Ok(Update::Scanned(Vec::new()))).is_err());
        assert_eq!(storage.rename_draft, Some((item, "新名称.txt".to_string())));
    }

    #[test]
    fn pending_mutation_cannot_be_interrupted_as_a_refresh() {
        let (_send, recv) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut storage = Storage {
            busy: Some((recv, cancel.clone())),
            ..Storage::default()
        };
        assert!(!storage.ready_for_action());
        assert!(!cancel.load(Ordering::Acquire));
    }

    #[test]
    fn leaf_rejects_escapes_reserved_names_and_alternate_streams() {
        for name in [
            "",
            ".",
            "..",
            "é:foo",
            "foo/notes",
            r"..\",
            r"C:\data",
            "LPT1.txt",
            "con",
            "PRN.bin",
            "x ",
            "x.",
            "nul.txt",
            "*",
            "COM²",
        ] {
            assert!(!valid_leaf(name), "{name}");
        }
        for name in ["report.txt", "一月.png", "COM10.log", "draft 2"] {
            assert!(valid_leaf(name));
        }
    }
}
