//! Listen only after explicit opt-in, on a worker-owned message-only HWND.
//! Closing the subscription disconnects the receiver immediately, so delayed
//! clipboard owners can never publish an item after permission is revoked.
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::history::{Body, MAX_IMAGE, MAX_TEXT};
use super::transfer;

static OUR_COPY: AtomicU32 = AtomicU32::new(0);

pub(super) fn png_format() -> Option<u16> {
    u16::try_from(unsafe { RegisterClipboardFormatW(w!("PNG")) })
        .ok()
        .filter(|v| *v != 0)
}

pub(super) fn write(owner: isize, format: u16, bytes: &[u8]) -> bool {
    if owner == 0 || bytes.is_empty() || format == 0 {
        return false;
    }
    let Ok(block) = transfer::allocate(bytes) else {
        return false;
    };
    unsafe {
        if OpenClipboard(HWND(owner as _)).is_ok() {
            let ok = EmptyClipboard().is_ok() && SetClipboardData(format as u32, HANDLE(block.0)).is_ok();
            if ok {
                OUR_COPY.store(GetClipboardSequenceNumber(), Ordering::Release);
            }
            let _ = CloseClipboard();
            if ok {
                return true;
            }
        }
        let _ = GlobalFree(block);
    }
    false
}

/// Read only while the worker owns the clipboard. Copy the bounded payload
/// out before decoding images or notifying the main thread.
unsafe fn bytes(format: u32, max: usize) -> Option<Vec<u8>> {
    let block = HGLOBAL(GetClipboardData(format).ok()?.0);
    let n = GlobalSize(block);
    if n == 0 || n > max {
        return None;
    }
    let p = GlobalLock(block) as *const u8;
    if p.is_null() {
        return None;
    }
    let bytes = std::slice::from_raw_parts(p, n).to_vec();
    let _ = GlobalUnlock(block);
    Some(bytes)
}

fn decode_text(data: &[u8]) -> Option<Body> {
    let mut units = Vec::with_capacity(data.len() / 2);
    for b in data.chunks_exact(2) {
        let ch = u16::from_le_bytes([b[0], b[1]]);
        if ch == 0 {
            return Body::text(String::from_utf16(&units).ok()?);
        }
        units.push(ch);
    }
    None
}

fn permits_history(marker: &[u8]) -> bool {
    marker.get(..4) == Some(&1u32.to_le_bytes())
}

struct Formats {
    ignore: [u32; 4],
    permission: [u32; 2],
    png: u32,
}

impl Formats {
    unsafe fn new() -> Option<Self> {
        let formats = Self {
            ignore: [
                RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
                RegisterClipboardFormatW(w!("Clipboard Viewer Ignore")),
                RegisterClipboardFormatW(w!("application/x-kde-passwordManagerHint")),
                RegisterClipboardFormatW(w!("Password")),
            ],
            permission: [
                RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
            ],
            png: u32::from(png_format()?),
        };
        (!formats.ignore.contains(&0) && !formats.permission.contains(&0)).then_some(formats)
    }

    unsafe fn capture(&self, rich: bool) -> Option<Snapshot> {
        let has = |id| IsClipboardFormatAvailable(id).is_ok();
        if self.ignore.iter().copied().any(has) {
            return None;
        }
        for &id in &self.permission {
            if has(id) && !permits_history(&bytes(id, 128)?) {
                return None;
            }
        }
        let files = CF_HDROP.0 as u32;
        if has(files) {
            if !rich {
                return None;
            }
            let block = HGLOBAL(GetClipboardData(files).ok()?.0);
            return Some(Snapshot::Files(transfer::files(block)?));
        }
        let dib = CF_DIB.0 as u32;
        if has(dib) || has(self.png) {
            if !rich {
                return None;
            }
            if has(dib) {
                if let Some(raw) = bytes(dib, MAX_IMAGE) {
                    return Some(Snapshot::Image(raw, false));
                }
            }
            return Some(Snapshot::Image(bytes(self.png, MAX_IMAGE)?, true));
        }
        let text = CF_UNICODETEXT.0 as u32;
        if !has(text) {
            return None;
        }
        Some(Snapshot::Text(bytes(text, MAX_TEXT * 2 + 64)?))
    }
}

enum Snapshot {
    Text(Vec<u8>),
    Files(Vec<String>),
    Image(Vec<u8>, bool),
}

impl Snapshot {
    fn decode(self) -> Option<Body> {
        match self {
            Self::Text(data) => decode_text(&data),
            Self::Files(paths) => Some(Body::Files(Arc::new(paths))),
            Self::Image(bytes, png) => Body::image(bytes, png),
        }
    }
}

#[derive(Default)]
struct Control {
    closed: AtomicBool,
    window: AtomicIsize,
}

pub(super) struct Listener {
    ctl: Arc<Control>,
    pub rich: bool,
    pub events: mpsc::Receiver<Body>,
}

impl Listener {
    pub fn start(host: isize, rich: bool) -> Option<Self> {
        let (tx, events) = mpsc::sync_channel(4);
        let ctl = Arc::new(Control::default());
        let thread = ctl.clone();
        std::thread::Builder::new()
            .name("island-clipboard".into())
            .spawn(move || {
                unsafe {
                    let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                    if let (Some(formats), Ok(hwnd)) = (
                        Formats::new(),
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            w!("STATIC"),
                            None,
                            WINDOW_STYLE(0),
                            0,
                            0,
                            0,
                            0,
                            HWND_MESSAGE,
                            None,
                            None,
                            None,
                        ),
                    ) {
                        thread.window.store(hwnd.0 as isize, Ordering::Release);
                        if !thread.closed.load(Ordering::Acquire) && AddClipboardFormatListener(hwnd).is_ok()
                        {
                            watch(hwnd, host, &thread, &formats, rich, &tx);
                            let _ = RemoveClipboardFormatListener(hwnd);
                        }
                        thread.window.store(0, Ordering::Release);
                        let _ = DestroyWindow(hwnd);
                    }
                    if com {
                        CoUninitialize();
                    }
                }
                drop(tx);
                if !thread.closed.load(Ordering::Acquire) {
                    super::wake(host);
                }
            })
            .ok()?;
        Some(Self { ctl, rich, events })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.ctl.closed.store(true, Ordering::Release);
        let hwnd = self.ctl.window.load(Ordering::Acquire);
        if hwnd != 0 {
            unsafe {
                let _ = PostMessageW(HWND(hwnd as _), WM_NULL, WPARAM(0), LPARAM(0));
            }
        }
    }
}

unsafe fn watch(
    hwnd: HWND,
    host: isize,
    ctl: &Control,
    formats: &Formats,
    rich: bool,
    tx: &mpsc::SyncSender<Body>,
) {
    // Do not collect the item that was already present before opt-in.
    let mut seen = GetClipboardSequenceNumber();
    let mut msg = MSG::default();
    while !ctl.closed.load(Ordering::Acquire) && GetMessageW(&mut msg, HWND::default(), 0, 0).0 > 0 {
        if msg.message != WM_CLIPBOARDUPDATE {
            DispatchMessageW(&msg);
            continue;
        }
        for delay in [0, 12, 36, 90] {
            if delay != 0 {
                std::thread::sleep(Duration::from_millis(delay));
            }
            if ctl.closed.load(Ordering::Acquire) {
                return;
            }
            if OpenClipboard(hwnd).is_err() {
                continue;
            }
            let seq = GetClipboardSequenceNumber();
            let fresh = seq != seen && seq != OUR_COPY.load(Ordering::Acquire);
            seen = seq;
            let raw = if fresh && !ctl.closed.load(Ordering::Acquire) {
                formats.capture(rich)
            } else {
                None
            };
            let _ = CloseClipboard();
            if let Some(body) = raw.and_then(Snapshot::decode) {
                if ctl.closed.load(Ordering::Acquire) {
                    return;
                }
                if tx.try_send(body).is_ok() {
                    super::wake(host);
                }
            }
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_flags_and_invalid_unicode_are_rejected() {
        assert!(!permits_history(&[]));
        assert!(!permits_history(&0u32.to_le_bytes()));
        assert!(!permits_history(&[1]));
        assert!(permits_history(&1u32.to_le_bytes()));
        assert!(decode_text(&[0, 0xd8, 0, 0]).is_none());
        assert!(decode_text(&[65, 0]).is_none());
        let Some(Body::Text(s)) = decode_text(&transfer::unicode("文🙂")) else {
            panic!()
        };
        assert_eq!(s.as_str(), "文🙂");
    }
}
