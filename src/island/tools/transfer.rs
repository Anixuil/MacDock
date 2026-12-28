//! OLE boundaries. The shelf stores references only. Never move or delete a
//! source here, even if a target returns an unexpected drop effect.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::{Component, Path, Prefix};

use windows::core::{implement, Result, HRESULT};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{
    IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, DATADIR_GET, DVASPECT_CONTENT,
    FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP, DROPEFFECT,
    DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::Shell::{
    DragQueryFileW, SHCreateDataObject, SHCreateStdEnumFmtEtc, SHDoDragDrop, CFSTR_PREFERREDDROPEFFECT, HDROP,
};

pub(super) const MAX_FILES: usize = 100;
const MAX_PATHS_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub(crate) enum DropEvent {
    Hover(bool),
    Files(Vec<String>),
}

#[derive(Default)]
struct Targets {
    zones: HashMap<isize, RECT>,
    active: Option<isize>,
    queued: VecDeque<DropEvent>,
    exporting: bool,
}

thread_local! {
    static TARGETS: RefCell<Targets> = RefCell::default();
}

pub(crate) fn take_drop() -> Option<DropEvent> {
    TARGETS.with_borrow_mut(|t| t.queued.pop_front())
}

/// Register once per window and update the screen-pixel target as it moves.
/// Call with None before the HWND goes away. The caller initializes OLE on this thread.
pub(crate) fn drop_zone(hwnd: HWND, rect: Option<RECT>) -> bool {
    let id = hwnd.0 as isize;
    if id == 0 {
        return false;
    }
    let Some(area) = rect.filter(|r| r.right > r.left && r.bottom > r.top) else {
        let removed = TARGETS.with_borrow_mut(|t| {
            let removed = t.zones.remove(&id).is_some();
            if t.active == Some(id) {
                t.active = None;
                t.queued.push_back(DropEvent::Hover(false));
            }
            if t.zones.is_empty() {
                t.queued.clear();
            }
            removed
        });
        return !removed || unsafe { RevokeDragDrop(hwnd).is_ok() };
    };
    if !TARGETS.with_borrow(|t| t.zones.contains_key(&id)) {
        let target: IDropTarget = Receiver {
            id,
            allowed: Cell::new(false),
        }
        .into();
        if unsafe { RegisterDragDrop(hwnd, &target) }.is_err() {
            return false;
        }
    }
    TARGETS.with_borrow_mut(|t| t.zones.insert(id, area));
    true
}

fn contains(r: RECT, pt: &POINTL) -> bool {
    (r.left..r.right).contains(&pt.x) && (r.top..r.bottom).contains(&pt.y)
}

fn hovering(id: isize, inside: bool) {
    let changed = TARGETS.with_borrow_mut(|t| {
        if inside {
            if t.active.replace(id).is_some() {
                return false;
            }
        } else if t.active == Some(id) {
            t.active = None;
        } else {
            return false;
        }
        if matches!(t.queued.back(), Some(DropEvent::Hover(_))) {
            t.queued.pop_back();
        }
        t.queued.push_back(DropEvent::Hover(inside));
        true
    });
    if changed {
        super::wake(id);
    }
}

#[implement(IDropTarget)]
struct Receiver {
    id: isize,
    allowed: Cell<bool>,
}

impl Receiver {
    fn hit(&self, pt: &POINTL) -> bool {
        self.allowed.get()
            && TARGETS
                .with_borrow(|t| !t.exporting && t.zones.get(&self.id).is_some_and(|r| contains(*r, pt)))
    }
}

fn hdrop() -> FORMATETC {
    format(CF_HDROP.0)
}

fn format(id: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: id,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

impl IDropTarget_Impl for Receiver_Impl {
    fn DragEnter(
        &self,
        data: Option<&IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let copy = unsafe { effect.as_ref() }.is_some_and(|e| e.0 & DROPEFFECT_COPY.0 != 0);
        self.allowed
            .set(copy && data.is_some_and(|d| unsafe { d.QueryGetData(&hdrop()).is_ok() }));
        self.DragOver(keys, pt, effect)
    }

    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let effect = unsafe { effect.as_mut() }.ok_or(E_POINTER)?;
        let hit = self.hit(pt);
        hovering(self.id, hit);
        *effect = if hit { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.allowed.set(false);
        hovering(self.id, false);
        Ok(())
    }

    fn Drop(
        &self,
        data: Option<&IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let effect = unsafe { effect.as_mut() }.ok_or(E_POINTER)?;
        let accept = self.hit(pt) && effect.0 & DROPEFFECT_COPY.0 != 0;
        *effect = DROPEFFECT_NONE;
        self.DragLeave()?;
        if !accept {
            return Ok(());
        }
        let Some(data) = data else { return Ok(()) };
        // Query the payload only on an actual drop, not while passing over the bar.
        let mut medium = unsafe { data.GetData(&hdrop())? };
        let paths = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            unsafe { files(medium.u.hGlobal) }
        } else {
            None
        };
        unsafe { ReleaseStgMedium(&mut medium) };
        if let Some(paths) = paths {
            let accepted = TARGETS.with_borrow_mut(|t| {
                if !t.zones.contains_key(&self.id) || t.queued.len() >= 16 {
                    return false;
                }
                t.queued.push_back(DropEvent::Files(paths));
                true
            });
            if accepted {
                *effect = DROPEFFECT_COPY;
                super::wake(self.id);
            }
        }
        Ok(())
    }
}

/// Only filesystem paths. Reject device namespaces, relative paths, embedded
/// NULs and command strings even when reading an old saved list.
pub(super) fn valid_path(path: &str) -> bool {
    if path.is_empty()
        || path.len() > 131_068
        || path
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '<' | '>' | '|' | '*'))
    {
        return false;
    }
    let p = Path::new(path);
    let Some(Component::Prefix(prefix)) = p.components().next() else {
        return false;
    };
    if !p.is_absolute()
        || !matches!(
            prefix.kind(),
            Prefix::Disk(_) | Prefix::UNC(_, _) | Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(_, _)
        )
    {
        return false;
    }
    let tail = &path[prefix.as_os_str().len()..];
    !tail.contains([':', '?'])
        && !p.components().any(|c| matches!(c, Component::ParentDir))
        && path.encode_utf16().count() < 32_768
}

/// The caller owns the storage medium for the duration of this call.
pub(super) unsafe fn files(block: HGLOBAL) -> Option<Vec<String>> {
    if block.is_invalid() {
        return None;
    }
    let handle = HDROP(block.0);
    let n = DragQueryFileW(handle, u32::MAX, None);
    if n == 0 || n as usize > MAX_FILES {
        return None;
    }
    let mut total = 0;
    let mut paths = Vec::with_capacity(n as usize);
    for index in 0..n {
        let len = DragQueryFileW(handle, index, None) as usize;
        if !(1..32_768).contains(&len) {
            return None;
        }
        total += 2 * len;
        if total > MAX_PATHS_BYTES {
            return None;
        }
        let mut buf = vec![0; len + 1];
        if DragQueryFileW(handle, index, Some(&mut buf)) as usize != len {
            return None;
        }
        let path = String::from_utf16(&buf[..len]).ok()?;
        if !valid_path(&path) {
            return None;
        }
        paths.push(path);
    }
    Some(paths)
}

pub(super) fn unicode(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

pub(super) fn file_bytes(paths: &[String]) -> Option<Vec<u8>> {
    if paths.is_empty() || paths.len() > MAX_FILES {
        return None;
    }
    // DROPFILES is a packed 20-byte structure with pFiles=20, fWide=TRUE.
    let mut out = vec![0; 20];
    out[0] = 20;
    out[16] = 1;
    for path in paths {
        if !valid_path(path) {
            return None;
        }
        out.extend(unicode(path));
        if out.len() > MAX_PATHS_BYTES {
            return None;
        }
    }
    out.extend([0, 0]);
    Some(out)
}

pub(super) fn allocate(bytes: &[u8]) -> Result<HGLOBAL> {
    unsafe {
        let block = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let p = GlobalLock(block) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(block);
            return Err(E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(block);
        Ok(block)
    }
}

// A read-only data object avoids touching the user's clipboard while dragging.
// It offers the same CF_HDROP, CF_UNICODETEXT or image bytes as a normal copy.
#[implement(IDataObject)]
struct Export {
    format: u16,
    bytes: Vec<u8>,
}

impl IDataObject_Impl for Export_Impl {
    fn GetData(&self, requested: *const FORMATETC) -> Result<STGMEDIUM> {
        self.QueryGetData(requested).ok()?;
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 {
                hGlobal: allocate(&self.bytes)?,
            },
            ..Default::default()
        })
    }
    fn QueryGetData(&self, requested: *const FORMATETC) -> HRESULT {
        let Some(r) = (unsafe { requested.as_ref() }) else {
            return E_POINTER;
        };
        if r.cfFormat != self.format || r.lindex != -1 {
            DV_E_FORMATETC
        } else if r.tymed & TYMED_HGLOBAL.0 as u32 == 0 {
            DV_E_TYMED
        } else if r.dwAspect != DVASPECT_CONTENT.0 {
            DV_E_DVASPECT
        } else {
            S_OK
        }
    }
    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if let Some(out) = unsafe { out.as_mut() } {
            out.ptd = std::ptr::null_mut();
        }
        DATA_S_SAMEFORMATETC
    }
    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EnumFormatEtc(&self, dir: u32) -> Result<IEnumFORMATETC> {
        if dir != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&[format(self.format)]) }
    }
    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Option<&IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

fn provide(object: &IDataObject, id: u16, bytes: &[u8]) -> Result<()> {
    let mut medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 {
            hGlobal: allocate(bytes)?,
        },
        ..Default::default()
    };
    // A successful SetData with fRelease transfers ownership to the Shell.
    unsafe {
        let result = object.SetData(&format(id), &medium, true);
        if result.is_err() {
            ReleaseStgMedium(&mut medium);
        }
        result
    }
}

fn shell_data(id: u16, bytes: &[u8], preferred: DROPEFFECT) -> Result<IDataObject> {
    let object: IDataObject = unsafe { SHCreateDataObject(None, None, None)? };
    provide(&object, id, bytes)?;
    let format = unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) };
    if format != 0 {
        provide(&object, format as u16, &preferred.0.to_le_bytes())?;
    }
    Ok(object)
}

pub(super) fn drag(window: isize, format: u16, bytes: Vec<u8>, move_files: bool) -> Result<DROPEFFECT> {
    let preferred = if move_files && format == CF_HDROP.0 {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY
    };
    // Shell targets can add their drag image and completion formats. Do not
    // offer MOVE at all unless this one drag was explicitly armed.
    let effect = if format == CF_HDROP.0 && !move_files {
        DROPEFFECT_COPY | DROPEFFECT_LINK
    } else {
        preferred
    };
    let source = shell_data(format, &bytes, preferred).unwrap_or_else(|_| Export { format, bytes }.into());
    TARGETS.with_borrow_mut(|t| t.exporting = true);
    let result = unsafe {
        let _ = ReleaseCapture();
        SHDoDragDrop(HWND(window as _), &source, None, effect)
    };
    TARGETS.with_borrow_mut(|t| t.exporting = false);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_drag_target_accepts_only_copy_inside_the_current_island_zone() {
        // 两端都用内存中的 COM 对象，无真实桌面拖曳、剪贴板或磁盘操作。
        let id = 0;
        let paths = vec![
            r"C:\example\report.txt".to_string(),
            r"C:\example\样例.md".to_string(),
        ];
        let object: IDataObject = Export {
            format: CF_HDROP.0,
            bytes: file_bytes(&paths).unwrap(),
        }
        .into();
        let target: IDropTarget = Receiver {
            id,
            allowed: Cell::new(false),
        }
        .into();
        TARGETS.with_borrow_mut(|t| {
            t.zones.insert(
                id,
                RECT {
                    left: 700,
                    right: 860,
                    top: 0,
                    bottom: 30,
                },
            );
        });
        let inside = POINTL { x: 781, y: 15 };
        let outside = POINTL { x: 860, y: 16 };
        let keys = MODIFIERKEYS_FLAGS(0);
        unsafe {
            let mut effect = DROPEFFECT_MOVE;
            target.DragEnter(&object, keys, inside, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_NONE);
            assert_eq!(take_drop(), None);
            target.DragLeave().unwrap();
            effect = DROPEFFECT_COPY;
            target.DragEnter(&object, keys, outside, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_NONE);
            effect = DROPEFFECT_COPY;
            target.DragOver(keys, inside, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            assert_eq!(take_drop(), Some(DropEvent::Hover(true)));
            target.Drop(&object, keys, inside, &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            assert_eq!(take_drop(), Some(DropEvent::Hover(false)));
            assert_eq!(take_drop(), Some(DropEvent::Files(paths)));
            assert_eq!(take_drop(), None);
        }
        TARGETS.with_borrow_mut(|t| *t = Targets::default());
    }

    #[test]
    fn paths_and_drop_bounds_are_unambiguous() {
        let bounds = RECT {
            left: -80,
            top: 40,
            right: 120,
            bottom: 90,
        };
        assert!(contains(bounds, &POINTL { x: -80, y: 40 }));
        assert!(!contains(bounds, &POINTL { x: 120, y: 89 }));
        assert!(!contains(bounds, &POINTL { x: 0, y: 90 }));
        for path in [r"C:\folder\中文🙂.md", r"\\server\share\a", r"\\?\C:\测试"] {
            assert!(valid_path(path), "{path}");
        }
        for path in [
            r".\relative",
            r"D:relative",
            "http://example.test",
            r"\\.\PhysicalDrive1",
            r"C:\a:stream",
            "C:\\a\0b",
        ] {
            assert!(!valid_path(path), "{path}");
        }
    }

    #[test]
    fn drop_payload_round_trips_without_touching_files() {
        let paths = vec![
            r"C:\folder\中文🙂.md".to_owned(),
            r"\\server\share\item".to_owned(),
        ];
        let bytes = file_bytes(&paths).unwrap();
        assert_eq!(&bytes[bytes.len() - 4..], &[0; 4]);
        let block = allocate(&bytes).unwrap();
        unsafe {
            let got = files(block);
            let _ = GlobalFree(block);
            assert_eq!(got, Some(paths));
        }
    }
}
