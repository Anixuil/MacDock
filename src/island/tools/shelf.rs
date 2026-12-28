//! File references and browser shortcuts. No filesystem probes on the UI
//! thread. A failed probe is a status, never permission to delete a reference.
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, Prefix};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Ole::{CF_HDROP, DROPEFFECT_MOVE, DROPEFFECT_NONE};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetDoubleClickTime, GetKeyState, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::organizer::{title, web_url, FileRef, Link, MAX_LINKS};
use super::*;

const PICK: u8 = 1;
const MULTI: u8 = 2;
const SELECT_ALL: u8 = 3;
const REMOVE: u8 = 4;
const REMOVE_ALL: u8 = 5;
const PIN: u8 = 6;
const COPY_FILES: u8 = 7;
const COPY_PATH: u8 = 8;
const OPEN: u8 = 9;
const REVEAL: u8 = 10;
const MOVE_NEXT: u8 = 11;
const RECHECK: u8 = 12;
const ADD: u8 = 13;
const EDIT: u8 = 14;
const FIND: u8 = 15;
const PREV: u8 = 16;
const NEXT: u8 = 17;
const RESET_FIND: u8 = 18;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    Present,
    Missing,
    Offline,
}

fn access(path: &str) -> Access {
    match std::fs::metadata(path) {
        Ok(_) => Access::Present,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let Some(Component::Prefix(prefix)) = Path::new(path).components().next() else {
                return Access::Offline;
            };
            if let Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) = prefix.kind() {
                let drive = [letter as u16, ':' as u16, '\\' as u16, 0];
                // A missing path is reported as such only on a fixed local disk.
                if unsafe { GetDriveTypeW(PCWSTR(drive.as_ptr())) } == 3 {
                    return Access::Missing;
                }
            }
            Access::Offline
        }
        Err(_) => Access::Offline,
    }
}

enum ResultEvent {
    Checked(u32, String, Access),
    Thumbnail(u32, Arc<tiny_skia::Pixmap>),
    Finished,
    OpenFailed,
}

#[derive(Default)]
pub(super) struct Shelf {
    selected: HashSet<u32>,
    anchor: Option<u32>,
    last_pick: Option<(u32, Instant)>,
    path_query: String,
    thumbnail: Option<(u32, Arc<tiny_skia::Pixmap>)>,
    multi: bool,
    move_once: bool,
    checking: bool,
    manual_check: bool,
    checked: HashMap<u32, Access>,
    last_check: Option<Instant>,
    inbox: Option<(mpsc::Sender<ResultEvent>, mpsc::Receiver<ResultEvent>)>,
    cancelled: Arc<AtomicBool>,
    edit_links: bool,
    selected_link: Option<u32>,
    query: String,
}

impl Drop for Shelf {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Shelf {
    fn visible(&self, file: &FileRef) -> bool {
        self.path_query.is_empty()
            || file
                .path
                .replace('/', "\\")
                .to_lowercase()
                .contains(&self.path_query)
    }

    fn select(&mut self, files: &[FileRef], id: u32, ctrl: bool, shift: bool) {
        if shift {
            if let Some(start) = self.anchor {
                let ids = files
                    .iter()
                    .filter(|f| self.visible(f))
                    .map(|f| f.id)
                    .collect::<Vec<_>>();
                if let (Some(a), Some(b)) = (
                    ids.iter().position(|n| *n == start),
                    ids.iter().position(|n| *n == id),
                ) {
                    if !ctrl {
                        self.selected.clear();
                    }
                    self.selected.extend(ids[a.min(b)..=a.max(b)].iter().copied());
                    self.multi = true;
                    self.move_once = false;
                    return;
                }
            }
        }
        let active = self.selected.contains(&id);
        self.multi |= ctrl || shift;
        if !self.multi {
            self.selected.clear();
        }
        if active {
            self.selected.remove(&id);
        } else {
            self.selected.insert(id);
        }
        self.anchor = Some(id);
        self.move_once = false;
    }

    fn preview(&mut self, file: &FileRef, host: isize) {
        self.thumbnail = None;
        if file.manual || self.multi || !self.selected.contains(&file.id) {
            return;
        }
        let path = Path::new(&file.path);
        let ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp") {
            return;
        }
        let (id, path) = (file.id, file.path.clone());
        let tx = self.sender();
        let cancelled = self.cancelled.clone();
        let _ = std::thread::Builder::new()
            .name("island-file-preview".into())
            .spawn(move || {
                if cancelled.load(Ordering::Acquire)
                    || !std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 40 * 1024 * 1024)
                {
                    return;
                }
                let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
                let image = crate::gfx::image_file(&path, 320);
                if com {
                    unsafe {
                        CoUninitialize();
                    }
                }
                if let Some(image) = image {
                    if tx.send(ResultEvent::Thumbnail(id, Arc::new(image))).is_ok() {
                        wake(host);
                    }
                }
            });
    }

    pub(super) fn leave(&mut self) {
        self.move_once = false;
        self.last_pick = None;
        self.thumbnail = None;
    }

    pub(super) fn back(&mut self, page: Page) -> bool {
        if page == Page::Shelf {
            if self.selected.is_empty() && !self.multi && self.path_query.is_empty() {
                return false;
            }
            if self.selected.is_empty() && !self.multi {
                self.path_query.clear();
            }
            self.selected.clear();
            self.multi = false;
            self.leave();
        } else if self.edit_links {
            self.edit_links = false;
            self.selected_link = None;
        } else if !self.query.is_empty() {
            self.query.clear();
        } else {
            return false;
        }
        true
    }

    fn sender(&mut self) -> mpsc::Sender<ResultEvent> {
        self.inbox.get_or_insert_with(mpsc::channel).0.clone()
    }

    fn launch(&mut self, host: isize, path: String, reveal: bool, link: bool) -> Vec<Effect> {
        let safe = if link {
            web_url(&path).as_deref() == Some(&path)
        } else {
            transfer::valid_path(&path)
        };
        if !safe {
            return toast("Check the address or file path.");
        }
        let tx = self.sender();
        let result = std::thread::Builder::new()
            .name("island-open".into())
            .spawn(move || {
                let ok = unsafe {
                    let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
                    let path = HSTRING::from(path.as_str());
                    let ok = if reveal {
                        let mut pidl = std::ptr::null_mut();
                        if SHParseDisplayName(&path, None, &mut pidl, 0, None).is_ok() && !pidl.is_null() {
                            let opened = SHOpenFolderAndSelectItems(pidl, None, 0).is_ok();
                            windows::Win32::System::Com::CoTaskMemFree(Some(pidl.cast()));
                            opened
                        } else {
                            false
                        }
                    } else {
                        let result = ShellExecuteW(
                            HWND::default(),
                            w!("open"),
                            &path,
                            PCWSTR::null(),
                            PCWSTR::null(),
                            SW_SHOWNORMAL,
                        );
                        result.0 as isize > 32
                    };
                    if com {
                        CoUninitialize();
                    }
                    ok
                };
                if !ok && tx.send(ResultEvent::OpenFailed).is_ok() {
                    wake(host);
                }
            });
        if result.is_ok() {
            vec![]
        } else {
            toast("Could not open this item.")
        }
    }
}

impl Tools {
    pub(super) fn poll_shelf(&mut self, ctx: &Context<'_>) -> Vec<Effect> {
        let s = &mut self.shelf;
        let mut effects = Vec::new();
        if let Some((_, rx)) = &s.inbox {
            let mut changed = false;
            while let Ok(e) = rx.try_recv() {
                match e {
                    ResultEvent::Checked(id, path, state) => {
                        if self.book.data.files.iter().any(|f| f.id == id && f.path == path) {
                            changed |= s.checked.insert(id, state) != Some(state);
                        }
                    }
                    ResultEvent::Finished => s.checking = false,
                    ResultEvent::Thumbnail(id, image) => {
                        if s.selected.len() == 1 && s.selected.contains(&id) {
                            s.thumbnail = Some((id, image));
                            changed = true;
                        }
                    }
                    ResultEvent::OpenFailed => effects.extend(toast("Could not open this item.")),
                }
            }
            if changed && ctx.page == Some(Page::Shelf) {
                effects.push(Effect::Refresh);
            }
        }
        if ctx.page != Some(Page::Shelf) || ctx.on("tools_shelf_off") {
            s.move_once = false;
            return effects;
        }
        if !s.checking
            && !self.book.data.files.is_empty()
            && s.last_check
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(30))
        {
            let include_imports = std::mem::take(&mut s.manual_check);
            let paths: Vec<_> = self
                .book
                .data
                .files
                .iter()
                .filter(|f| !f.manual || include_imports)
                .cloned()
                .collect();
            if paths.is_empty() {
                s.last_check = Some(Instant::now());
                return effects;
            }
            let tx = s.sender();
            let host = ctx.host;
            let cancelled = s.cancelled.clone();
            s.last_check = Some(Instant::now());
            s.checking = std::thread::Builder::new()
                .name("island-file-status".into())
                .spawn(move || {
                    for item in paths {
                        if cancelled.load(Ordering::Acquire) {
                            break;
                        }
                        let state = access(&item.path);
                        if tx.send(ResultEvent::Checked(item.id, item.path, state)).is_err() {
                            return;
                        }
                    }
                    if tx.send(ResultEvent::Finished).is_ok() {
                        wake(host);
                    }
                })
                .is_ok();
        }
        effects
    }

    pub(super) fn add_to_shelf(&mut self, paths: Vec<String>) -> Vec<Effect> {
        let requested = paths.len();
        let added = self.book.data.add_files(paths);
        if added > 0 {
            self.book.changed();
            self.shelf.last_check = None;
        }
        let mut out = vec![Effect::Refresh];
        if added < requested {
            out.push(Effect::Toast(format!(
                "{} {added}/{requested} · {}",
                t("Added"),
                t("Duplicates and invalid or excess paths skipped.")
            )));
        }
        out
    }

    fn files_for(&self, id: u32) -> Vec<String> {
        let s = &self.shelf;
        self.book
            .data
            .files
            .iter()
            .filter(|f| {
                if id != 0 && !s.selected.contains(&id) {
                    f.id == id
                } else {
                    s.selected.contains(&f.id)
                }
            })
            .map(|f| f.path.clone())
            .collect()
    }

    fn missing_path(&self, paths: &[String]) -> bool {
        self.book
            .data
            .files
            .iter()
            .any(|f| self.shelf.checked.get(&f.id) == Some(&Access::Missing) && paths.contains(&f.path))
    }

    pub(super) fn shelf_rows(&self, rows: &mut Vec<Row>) {
        let files = &self.book.data.files;
        let s = &self.shelf;
        rows.push(Row::heading(format!("{} · {}/100", t("File shelf"), files.len())));
        if files.is_empty() {
            rows.push(Row::text(t(
                "Drag files or folders to the island. Drag them out to copy. Your originals stay in place.",
            )));
            rows.push(actions(0, [(ADD, "Add paths")]));
            return;
        }
        rows.push(actions(
            0,
            [
                (ADD, "Add paths"),
                (FIND, "Search"),
                (MULTI, if s.multi { "Done" } else { "Select" }),
                (REMOVE_ALL, "Clear shelf"),
            ],
        ));
        if !s.path_query.is_empty() {
            rows.push(Row::item(button(RESET_FIND), &s.path_query, t("Clear search")));
        }
        if s.multi {
            rows.push(actions(0, [(SELECT_ALL, "Select all")]));
        }
        if s.multi && !s.selected.is_empty() {
            rows.push(Row::heading(format!("{} · {}", t("Selected"), s.selected.len())));
            rows.push(actions(
                0,
                [
                    (COPY_FILES, "Copy files"),
                    (COPY_PATH, "Copy paths"),
                    (REMOVE, "Remove"),
                ],
            ));
            rows.push(Row::toggle(
                button(MOVE_NEXT),
                t("Move on next drag"),
                s.move_once,
            ));
        }
        rows.push(Row::text(t(if s.move_once {
            "Dragging now moves the selected originals."
        } else {
            "Drag out to copy. Removing a reference leaves the file intact."
        })));
        let mut any = false;
        for file in files.iter().filter(|f| s.visible(f)) {
            any = true;
            let name = filename(&file.path);
            let prefix = if s.selected.contains(&file.id) { "✓ " } else { "" };
            let pin = if file.pinned { "★ " } else { "" };
            let status = match s.checked.get(&file.id) {
                Some(Access::Offline) => t("Unavailable or offline"),
                Some(Access::Missing) => t("File not found"),
                _ => "",
            };
            let detail = if status.is_empty() {
                file.path.clone()
            } else {
                format!("{status} · {}", file.path)
            };
            rows.push(Row::item(
                key(file.id, PICK),
                format!("{prefix}{pin}{name}"),
                detail,
            ));
            if !s.multi && s.selected.contains(&file.id) {
                rows.push(actions(
                    file.id,
                    [
                        (OPEN, "Open"),
                        (REVEAL, "Locate"),
                        (PIN, if file.pinned { "Unpin" } else { "Pin" }),
                    ],
                ));
                rows.push(actions(
                    0,
                    [
                        (COPY_FILES, "Copy files"),
                        (COPY_PATH, "Copy paths"),
                        (REMOVE, "Remove"),
                    ],
                ));
                rows.push(Row::toggle(
                    button(MOVE_NEXT),
                    t("Move on next drag"),
                    s.move_once,
                ));
                if let Some((_, image)) = s.thumbnail.as_ref().filter(|(id, _)| *id == file.id) {
                    rows.push(Row::Image {
                        id: key(file.id, PICK),
                        image: image.clone(),
                        height: 144.,
                    });
                }
            }
        }
        if !any {
            rows.push(Row::text(t("No matching items.")));
        }
        rows.push(actions(0, [(RECHECK, "Check paths")]));
    }

    pub(super) fn shelf_action(&mut self, ctx: &Context<'_>, action: Action) -> Vec<Effect> {
        // Consumption precedes hit testing and validation. A failed attempt
        // can never make the next unrelated drag move a different file.
        let armed = matches!(action, Action::Drag(_)) && std::mem::take(&mut self.shelf.move_once);
        match action {
            Action::Drop(paths) => return self.add_to_shelf(paths),
            Action::Edited(id, query) if op(id) == FIND => {
                self.shelf.path_query = short(query.trim(), 256).replace('/', "\\").to_lowercase();
                self.shelf.selected.clear();
                self.shelf.move_once = false;
            }
            Action::Edited(id, text) if op(id) == ADD => {
                let paths = text
                    .lines()
                    .map(|s| s.trim().trim_matches('"'))
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                return self.add_to_shelf(paths);
            }
            Action::Drag(id) if op(id) == PICK => {
                let paths = self.files_for(target(id));
                if self.missing_path(&paths) {
                    return toast("A file is missing. Check paths before retrying.");
                }
                let Some(bytes) = transfer::file_bytes(&paths) else {
                    return toast("Check the address or file path.");
                };
                self.shelf.last_pick = None;
                let mv = armed && self.shelf.selected.contains(&target(id));
                let result = transfer::drag(ctx.window, CF_HDROP.0, bytes, mv);
                self.shelf.last_check = None;
                return match result {
                    Ok(DROPEFFECT_NONE) => vec![Effect::Refresh],
                    Ok(DROPEFFECT_MOVE) if mv => {
                        toast("Moved. Check the destination before removing references.")
                    }
                    Ok(_) => vec![Effect::Refresh],
                    Err(_) => toast("Drag failed. Try copying instead."),
                };
            }
            Action::Confirmed(id) if op(id) == REMOVE_ALL => {
                self.book.data.files.clear();
                self.shelf.selected.clear();
                self.shelf.checked.clear();
                self.shelf.move_once = false;
                self.book.changed();
            }
            Action::Confirmed(id) if op(id) == MOVE_NEXT => {
                self.shelf.move_once = true;
            }
            Action::Confirmed(id) if op(id) == OPEN => {
                if let Some(f) = self.book.data.files.iter().find(|f| f.id == target(id)) {
                    return self.shelf.launch(ctx.host, f.path.clone(), false, false);
                }
            }
            Action::Click(id) => {
                let paths = self.files_for(0);
                if op(id) == COPY_FILES && self.missing_path(&paths) {
                    return toast("A file is missing. Check paths before retrying.");
                }
                let s = &mut self.shelf;
                let files = &mut self.book.data.files;
                let object = target(id);
                match op(id) {
                    ADD => {
                        return edit(
                            id,
                            "One absolute file or folder path per line",
                            "",
                            InputKind::Multiline,
                        )
                    }
                    FIND => return edit(id, "Search names and paths", &s.path_query, InputKind::Line),
                    RESET_FIND => {
                        s.path_query.clear();
                        s.selected.clear();
                        s.move_once = false;
                    }
                    PICK if files.iter().any(|f| f.id == object) => {
                        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
                        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
                        let window = Duration::from_millis(unsafe { GetDoubleClickTime() } as u64);
                        if !s.multi
                            && !ctrl
                            && !shift
                            && s.last_pick
                                .take()
                                .is_some_and(|(key, at)| key == object && at.elapsed() <= window)
                        {
                            return self.shelf_action(ctx, Action::Click(key(object, OPEN)));
                        }
                        s.select(files, object, ctrl, shift);
                        s.last_pick = Some((object, Instant::now()));
                        if let Some(file) = files.iter().find(|f| f.id == object) {
                            s.preview(file, ctx.host);
                        }
                    }
                    MULTI => {
                        s.multi = !s.multi;
                        s.selected.clear();
                        s.move_once = false;
                    }
                    SELECT_ALL => {
                        s.selected = files.iter().filter(|f| s.visible(f)).map(|f| f.id).collect();
                        s.move_once = false;
                    }
                    REMOVE_ALL => return confirm(
                        id,
                        "Clear all shelf references, including pinned items? Original files stay in place.",
                    ),
                    MOVE_NEXT if !s.move_once => {
                        return confirm(
                            id,
                            "Move the originals on the next drag? Files will leave their current location.",
                        )
                    }
                    MOVE_NEXT => s.move_once = false,
                    PIN => {
                        if let Some(f) = files.iter_mut().find(|f| f.id == object) {
                            f.pinned = !f.pinned;
                            files.sort_by_key(|f| !f.pinned);
                            self.book.changed();
                        }
                    }
                    REMOVE => {
                        files.retain(|file| !s.selected.contains(&file.id));
                        s.checked.retain(|id, _| !s.selected.contains(id));
                        s.selected.clear();
                        s.move_once = false;
                        self.book.changed();
                    }
                    RECHECK => {
                        s.manual_check = true;
                        s.last_check = None;
                    }
                    COPY_PATH if !paths.is_empty() => return copy_text(ctx, &paths.join("\r\n")),
                    COPY_FILES => {
                        if let Some(bytes) = transfer::file_bytes(&paths) {
                            return copy(ctx, CF_HDROP.0, &bytes);
                        }
                        return toast("Check the address or file path.");
                    }
                    OPEN | REVEAL => {
                        if let Some(f) = files.iter().find(|f| f.id == object) {
                            if f.manual && op(id) == OPEN {
                                let message = format!(
                                    "{}\n\n{}",
                                    t("Open this imported file using its default application?"),
                                    f.path
                                );
                                return vec![Effect::Confirm(id, message)];
                            }
                            return s.launch(ctx.host, f.path.clone(), op(id) == REVEAL, false);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        vec![Effect::Refresh]
    }

    pub(super) fn link_rows(&self, rows: &mut Vec<Row>) {
        let s = &self.shelf;
        let links = &self.book.data.links;
        rows.push(actions(
            0,
            [
                (ADD, "Add link"),
                (FIND, "Search"),
                (MULTI, if s.edit_links { "Done" } else { "Manage" }),
            ],
        ));
        if !s.query.is_empty() {
            rows.push(Row::item(
                button(RESET_FIND),
                short(&s.query, 60),
                t("Clear search"),
            ));
        }
        if links.is_empty() {
            rows.push(Row::text(t("Add a website to open it in your default browser.")));
            return;
        }
        let q = s.query.to_lowercase();
        let mut shown = 0;
        for link in links.iter().filter(|l| {
            q.is_empty() || l.label.to_lowercase().contains(&q) || l.url.to_lowercase().contains(&q)
        }) {
            let mark = if link.icon.is_empty() { "↗" } else { &link.icon };
            rows.push(Row::item(
                key(link.id, PICK),
                format!("{mark}  {}", link.label),
                &link.url,
            ));
            if s.edit_links && s.selected_link == Some(link.id) {
                rows.push(actions(
                    link.id,
                    [
                        (EDIT, "Edit"),
                        (PREV, "Move up"),
                        (NEXT, "Move down"),
                        (REMOVE, "Delete"),
                    ],
                ));
                rows.push(actions(link.id, [(OPEN, "Open"), (COPY_PATH, "Copy address")]));
            }
            shown += 1;
        }
        if shown == 0 {
            rows.push(Row::text(t("No matching items.")));
        }
    }

    pub(super) fn link_action(&mut self, ctx: &Context<'_>, action: Action) -> Vec<Effect> {
        const PROMPT: &str = "Website address, name and optional icon on separate lines";
        let s = &mut self.shelf;
        match action {
            Action::ImportText(text) => return edit(button(ADD), PROMPT, &text, InputKind::Multiline),
            Action::Click(id) => {
                let links = &mut self.book.data.links;
                let i = links.iter().position(|l| l.id == target(id));
                match op(id) {
                    ADD => return edit(id, PROMPT, "", InputKind::Multiline),
                    MULTI => {
                        s.edit_links = !s.edit_links;
                        s.selected_link = None;
                    }
                    FIND => return edit(id, "Search websites", &s.query, InputKind::Line),
                    RESET_FIND => s.query.clear(),
                    PICK if s.edit_links => s.selected_link = Some(target(id)),
                    _ if i.is_none() => return vec![],
                    PICK | OPEN => return s.launch(ctx.host, links[i.unwrap()].url.clone(), false, true),
                    COPY_PATH => return copy_text(ctx, &links[i.unwrap()].url),
                    EDIT => {
                        let l = &links[i.unwrap()];
                        return edit(
                            id,
                            PROMPT,
                            &format!("{}\r\n{}\r\n{}", l.url, l.label, l.icon),
                            InputKind::Multiline,
                        );
                    }
                    PREV | NEXT => {
                        let pos = i.unwrap();
                        let dest = if op(id) == PREV {
                            pos.saturating_sub(1)
                        } else {
                            (pos + 1).min(links.len() - 1)
                        };
                        links.swap(pos, dest);
                        self.book.changed();
                    }
                    REMOVE => return confirm(id, "Remove this shortcut?"),
                    _ => {}
                }
            }
            Action::Edited(id, text) if op(id) == FIND => s.query = short(text.trim(), 128),
            Action::Edited(id, text) if matches!(op(id), ADD | EDIT) => {
                let mut lines = text.lines();
                let Some(url) = lines.next().and_then(web_url) else {
                    return toast("Enter a valid HTTP or HTTPS address.");
                };
                let label = lines
                    .next()
                    .and_then(title)
                    .unwrap_or_else(|| url.split('/').nth(2).unwrap_or_default().to_owned());
                let icon = lines.next().unwrap_or_default().trim().to_string();
                if icon.chars().count() > 8
                    || icon.chars().any(char::is_control)
                    || lines.any(|s| !s.trim().is_empty())
                {
                    return toast("Use one short icon and at most three lines.");
                }
                let book = &mut self.book.data;
                if op(id) == ADD {
                    if book.links.len() >= MAX_LINKS {
                        return toast("The links list is full.");
                    }
                    let id = book.id();
                    book.links.push(Link { id, label, url, icon });
                } else if let Some(link) = book.links.iter_mut().find(|l| l.id == target(id)) {
                    *link = Link {
                        id: link.id,
                        label,
                        url,
                        icon,
                    };
                }
                s.query.clear();
                self.book.changed();
            }
            Action::Confirmed(id) if op(id) == REMOVE => {
                self.book.data.links.retain(|l| l.id != target(id));
                s.selected_link = None;
                self.book.changed();
            }
            _ => {}
        }
        vec![Effect::Refresh]
    }
}

pub(super) fn filename(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_once_is_consumed_even_by_a_failed_drag_or_navigation() {
        let settings = json!({});
        let ctx = Context {
            host: 0,
            window: 0,
            page: Some(Page::Shelf),
            settings: &settings,
            enabled: true,
            quiet: false,
            typing: false,
            visible: true,
            foreground: 0,
        };
        let mut tools = Tools::default();
        tools.shelf.move_once = true;
        tools.shelf.selected.insert(1);
        tools.shelf_action(&ctx, Action::Drag(key(1, PICK)));
        assert!(!tools.shelf.move_once);
        tools.shelf.move_once = true;
        tools.leaving(Page::Shelf);
        assert!(!tools.shelf.move_once);
    }

    #[test]
    fn shift_selection_uses_only_matching_stable_file_ids() {
        let files = ["a", "hide", "a1", "a2"]
            .iter()
            .enumerate()
            .map(|(i, name)| FileRef {
                id: i as u32 + 3,
                path: format!(r"C:\fixtures\{name}"),
                pinned: false,
                manual: false,
            })
            .collect::<Vec<_>>();
        let mut s = Shelf::default();
        s.path_query = "a".into();
        s.select(&files, 3, false, false);
        s.select(&files, 6, false, true);
        assert_eq!(s.selected, HashSet::from([3, 5, 6]));
        s.select(&files, 5, true, false);
        assert_eq!(s.selected, HashSet::from([3, 6]));
    }
}
