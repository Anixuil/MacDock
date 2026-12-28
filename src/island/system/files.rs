//! The save dialog and clipboard belong to the tool window. No implicit export.
use crate::{gfx, i18n::t, shell::wide};
use std::ffi::OsString;
use std::fs;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tiny_skia::Pixmap;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::{
    Foundation::{GlobalFree, HANDLE, HWND},
    Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB},
    Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH},
    System::{DataExchange::*, Memory::*},
    UI::{
        Controls::Dialogs::*,
        WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK, MB_TOPMOST},
    },
};

pub(super) fn path_wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

pub(super) fn choose_file(owner: HWND, movie: bool) -> Option<PathBuf> {
    let (description, ext) = if movie { ("MPEG-4", "mp4") } else { ("PNG", "png") };
    choose_extension(owner, description, ext)
}

pub(super) fn choose_extension(owner: HWND, description: &str, ext: &str) -> Option<PathBuf> {
    let filter = wide(&format!("{description} (*.{ext})\0*.{ext}\0"));
    let name = wide(&format!(
        "{}.{ext}",
        t(if ext == "png" {
            "Screenshot"
        } else {
            "Screen recording"
        })
    ));
    let extension = wide(ext);
    let mut output = vec![0u16; 32768];
    output[..name.len()].copy_from_slice(&name);
    let mut dlg = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(output.as_mut_ptr()),
        nMaxFile: output.len() as u32,
        lpstrDefExt: PCWSTR(extension.as_ptr()),
        nFilterIndex: 1,
        Flags: OFN_NOCHANGEDIR | OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_NODEREFERENCELINKS,
        ..Default::default()
    };
    loop {
        if !unsafe { GetSaveFileNameW(&mut dlg).as_bool() } {
            return None;
        }
        let len = output.iter().position(|&u| u == 0)?;
        let path = PathBuf::from(OsString::from_wide(&output[..len]));
        // A long capture must never overwrite a newer file, even one which
        // looked safe to replace when the dialog first opened.
        if path.extension().is_some_and(|s| s.eq_ignore_ascii_case(ext))
            && fs::symlink_metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Some(path);
        }
        let note = wide(&format!(
            "{}   (*.{ext})",
            t("Choose a new file name. Existing files are never replaced.")
        ));
        unsafe {
            MessageBoxW(
                owner,
                PCWSTR(note.as_ptr()),
                windows::core::w!("WinDock"),
                MB_OK | MB_ICONWARNING | MB_TOPMOST,
            );
        }
    }
}

#[derive(Debug)]
pub(super) struct Output {
    pub path: PathBuf,
    pub redirected: bool,
}
pub(super) const REDIRECTED: &str = "Saved separately. Open Last saved file for the new location.";

/// Only an atomic, no-replace move may publish the file. Checking exists()
/// and then using std::fs::rename would race with edits made while recording.
fn publish(draft: &Path, target: &Path, mut move_new: impl FnMut(&Path, &Path) -> bool) -> Output {
    if move_new(draft, target) {
        return Output {
            path: target.to_owned(),
            redirected: false,
        };
    }
    let ext = target.extension().and_then(|x| x.to_str()).unwrap_or("mp4");
    let mut name = target.file_stem().unwrap_or_default().to_owned();
    name.push("-WinDock");
    for n in 1..=32 {
        let mut next = name.clone();
        next.push(format!("-{n}.{ext}"));
        let path = target.with_file_name(next);
        if move_new(draft, &path) {
            return Output {
                path,
                redirected: true,
            };
        }
    }
    // The encoder succeeded. Retain its private sibling even if renames fail
    // (read-only destination, another process locking the file, etc.).
    Output {
        path: draft.to_owned(),
        redirected: true,
    }
}

pub(super) struct Staging {
    draft: PathBuf,
    target: PathBuf,
    committed: bool,
}

impl Staging {
    /// Create an exclusive sibling for the encoder. The destination only
    /// becomes visible after finalisation.
    pub fn new(target: &Path) -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let ext = target.extension()?.to_str()?;
        for _ in 0..12 {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_nanos();
            let path = target.with_file_name(format!(
                "WinDock-Recovery-{}-{stamp}-{}.{ext}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::OpenOptions::new().create_new(true).write(true).open(&path) {
                Ok(_) => {
                    return Some(Self {
                        draft: path,
                        target: target.to_path_buf(),
                        committed: false,
                    })
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return None,
            }
        }
        None
    }

    pub fn path(&self) -> &Path {
        &self.draft
    }

    pub fn commit(mut self) -> Option<Output> {
        if fs::metadata(&self.draft).is_ok_and(|m| m.len() == 0) {
            return None;
        }
        self.committed = true;
        let result = publish(&self.draft, &self.target, |from, to| unsafe {
            MoveFileExW(
                PCWSTR(path_wide(from).as_ptr()),
                PCWSTR(path_wide(to).as_ptr()),
                MOVEFILE_WRITE_THROUGH,
            )
            .is_ok()
        });
        fs::metadata(&result.path)
            .is_ok_and(|m| m.is_file() && m.len() > 0)
            .then_some(result)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.draft);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn a_file_created_or_modified_during_recording_is_not_overwritten() {
        for old in ["new concurrent file", "existing file changed while recording"] {
            let draft = Path::new(r"D:\work\WinDock-Recovery-a.mp4");
            let destination = Path::new(r"D:\work\screen.mp4");
            let first = Path::new(r"D:\work\screen-WinDock-1.mp4");
            let mut storage = BTreeMap::from([
                (destination.to_owned(), old),
                (draft.to_owned(), "completed stream"),
                (first.to_owned(), "another file"),
            ]);
            let published = publish(draft, destination, |source, path| {
                if storage.contains_key(path) {
                    return false;
                }
                let data = storage.remove(source).unwrap();
                storage.insert(path.to_owned(), data);
                true
            });
            assert!(published.redirected);
            assert_eq!(storage[destination], old);
            assert_eq!(storage[first], "another file");
            assert_eq!(storage[&published.path], "completed stream");
            assert_eq!(published.path, Path::new(r"D:\work\screen-WinDock-2.mp4"));
        }
    }

    #[test]
    fn failed_publication_preserves_completed_recovery_artifact() {
        let draft = Path::new(r"D:\work\WinDock-Recovery-sample.gif");
        let selected = Path::new(r"D:\work\clip.gif");
        let protected = publish(draft, selected, |_, _| false);
        assert!(protected.redirected);
        assert_eq!(protected.path, draft);
        let normal = publish(draft, selected, |_, _| true);
        assert!(!normal.redirected);
        assert_eq!(normal.path, selected);
    }
}

pub(super) fn save_png(path: &Path, img: &Pixmap) -> Option<Output> {
    let file = Staging::new(path)?;
    let draft = file.path().to_str()?;
    if !gfx::save_png(draft, img.width(), img.height(), img.data()) {
        return None;
    }
    file.commit()
}

pub(super) fn copy_png_pixels(owner: HWND, img: &Pixmap) -> bool {
    const CF_DIB: u32 = 8;
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: img.width() as i32,
        biHeight: -(img.height() as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: img.data().len() as u32,
        ..Default::default()
    };
    unsafe {
        let bytes = size_of::<BITMAPINFOHEADER>() + img.data().len();
        let Ok(block) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
            return false;
        };
        let ptr = GlobalLock(block).cast::<u8>();
        if ptr.is_null() {
            let _ = GlobalFree(block);
            return false;
        }
        ptr.cast::<BITMAPINFOHEADER>().write_unaligned(header);
        std::ptr::copy_nonoverlapping(
            img.data().as_ptr(),
            ptr.add(size_of::<BITMAPINFOHEADER>()),
            img.data().len(),
        );
        let _ = GlobalUnlock(block);
        let success = if OpenClipboard(owner).is_ok() {
            let sent = EmptyClipboard().is_ok() && SetClipboardData(CF_DIB, HANDLE(block.0)).is_ok();
            let _ = CloseClipboard();
            sent
        } else {
            false
        };
        if !success {
            let _ = GlobalFree(block);
        }
        success
    }
}
