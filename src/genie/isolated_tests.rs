//! Opt-in Win32 state test. Only the disposable worker attaches to the private
//! desktop. The test runner closes its handle after the worker exits, even on panic.

use super::*;
use std::ffi::c_void;
use std::mem::size_of_val;
use std::ptr::null;
use std::sync::atomic::{AtomicIsize, Ordering};

// Keep these test-only bindings local. The application does not need the
// StationsAndDesktops feature or permission to switch the input desktop.
#[link(name = "user32")]
extern "system" {
    fn CreateDesktopW(name: *const u16, device: *const u16, mode: *const c_void,
                      flags: u32, access: u32, attributes: *const c_void) -> isize;
    fn SetThreadDesktop(desktop: isize) -> i32;
    fn GetThreadDesktop(thread: u32) -> isize;
    fn GetUserObjectInformationW(object: isize, index: i32, data: *mut c_void,
                                 bytes: u32, needed: *mut u32) -> i32;
    fn CloseDesktop(desktop: isize) -> i32;
}

fn bind_private_desktop(created: &AtomicIsize) -> Result<(), String> {
    const DESKTOP_READOBJECTS: u32 = 0x0001;
    const DESKTOP_CREATEWINDOW: u32 = 0x0002;
    const DESKTOP_WRITEOBJECTS: u32 = 0x0080;
    const UOI_NAME: i32 = 2;
    const UOI_IO: i32 = 6;

    let id = windows::core::GUID::new().map_err(|e| format!("desktop name: {e}"))?;
    let name: Vec<u16> = format!("MacDockGenieTest-{id:?}\0").encode_utf16().collect();
    let access = DESKTOP_READOBJECTS | DESKTOP_CREATEWINDOW | DESKTOP_WRITEOBJECTS;
    unsafe {
        let thread = GetCurrentThreadId();
        let original = GetThreadDesktop(thread);
        if original == 0 {
            return Err(format!("GetThreadDesktop: {}", std::io::Error::last_os_error()));
        }
        let desktop = CreateDesktopW(name.as_ptr(), null(), null(), 0, access, null());
        if desktop == 0 {
            return Err(format!("CreateDesktopW: {}", std::io::Error::last_os_error()));
        }
        created.store(desktop, Ordering::Release);
        if SetThreadDesktop(desktop) == 0 {
            return Err(format!("SetThreadDesktop: {}", std::io::Error::last_os_error()));
        }
        let current = GetThreadDesktop(thread);
        if current == 0 || current == original {
            return Err("test thread did not leave its original desktop".into());
        }
        let mut actual = [0u16; 128];
        let mut needed = 0;
        if GetUserObjectInformationW(current, UOI_NAME, actual.as_mut_ptr().cast(),
                                     size_of_val(&actual) as u32, &mut needed) == 0 {
            return Err(format!("desktop name verification: {}", std::io::Error::last_os_error()));
        }
        if !actual.starts_with(&name) {
            return Err("test thread did not attach to its new desktop".into());
        }
        let mut input = 1i32;
        if GetUserObjectInformationW(current, UOI_IO, (&mut input as *mut i32).cast(),
                                     size_of_val(&input) as u32, &mut needed) == 0 {
            return Err(format!("non-input desktop check: {}", std::io::Error::last_os_error()));
        }
        if input != 0 {
            return Err("the new desktop receives interactive input".into());
        }
    }
    Ok(())
}

struct TestWindow(HWND);

impl Drop for TestWindow {
    fn drop(&mut self) {
        let _ = OVERLAY.compare_exchange(self.0.0 as isize, 0, Ordering::Relaxed, Ordering::Relaxed);
        unsafe { let _ = DestroyWindow(self.0); }
    }
}

impl TestWindow {
    fn tile(g: &mut Genie, x: i32, color: tiny_skia::Color) -> Self {
        let h = unsafe {
            CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
                w!("STATIC"), w!("Genie test tile"), WS_POPUP, x, 32, 128, 80,
                HWND::default(), HMENU::default(), GetModuleHandleW(None).unwrap(), None).unwrap()
        };
        let window = Self(h);
        let mut img = Pixmap::new(128, 80).unwrap();
        img.fill(color);
        let mut surface = Surface::new(128, 80).unwrap();
        surface.bytes().copy_from_slice(img.data());
        surface.present(h, x, 32);
        window.show(SW_SHOWNOACTIVATE);
        g.store(h.0 as isize, img, R { x: x as f64, y: 32., w: 128., h: 80. });
        window
    }

    fn show(&self, state: SHOW_WINDOW_CMD) {
        unsafe { let _ = ShowWindow(self.0, state); }
    }

    fn iconic(&self) -> bool {
        unsafe { IsIconic(self.0).as_bool() }
    }

    fn visible(&self) -> bool {
        unsafe { IsWindowVisible(self.0).as_bool() }
    }

    fn item(&self, g: &Genie) -> Item {
        let h = self.0.0 as isize;
        let snap = &g.snaps[&h];
        Item { h, img: snap.img.clone(), win: snap.rect }
    }

    // Retrieve only this tile's posted minimize command. The test deliberately
    // controls when the target handles it, without running a general message pump.
    fn take_minimize(&self) -> bool {
        let mut msg = MSG::default();
        if !unsafe { PeekMessageW(&mut msg, self.0, WM_SYSCOMMAND, WM_SYSCOMMAND, PM_REMOVE) }.as_bool() {
            return false;
        }
        assert_eq!(msg.hwnd, self.0);
        assert_eq!(msg.wParam.0, SC_MINIMIZE as usize);
        true
    }
}

fn reach_endpoint(g: &mut Genie) {
    // Stop before the normal foreground polling path. These windows deliberately
    // never request foreground activation, including during a restore.
    let deadline = Instant::now() + Duration::from_secs(3);
    while g.anim.as_ref().expect("gesture disappeared").finished.is_none() {
        assert!(Instant::now() < deadline, "gesture did not reach its endpoint");
        g.frame();
        std::thread::yield_now();
    }
}

// A Win32 client whose repaint changes while iconic. Check its repaint and the
// bounded PrintWindow result independently, without reading the user's screen.
fn exercise_changed_client() {
    unsafe extern "system" fn draw(h: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if !matches!(message, WM_PAINT | WM_PRINT | WM_PRINTCLIENT) {
            return DefWindowProcW(h, message, wp, lp);
        }
        let mut paint = PAINTSTRUCT::default();
        let dc = if message == WM_PAINT { BeginPaint(h, &mut paint) } else { HDC(wp.0 as _) };
        let mut rect = RECT::default();
        if GetClientRect(h, &mut rect).is_ok() {
            let color = windows::Win32::Foundation::COLORREF(GetWindowLongPtrW(h, GWLP_USERDATA) as u32);
            let brush = CreateSolidBrush(color);
            if !brush.is_invalid() {
                FillRect(dc, &rect, brush);
                let _ = DeleteObject(brush);
            }
        }
        if message == WM_PAINT { let _ = EndPaint(h, &paint); }
        LRESULT(0)
    }

    let class = w!("MacDockGenieUpdatedClient");
    let instance = unsafe { GetModuleHandleW(None).unwrap() };
    let wc = WNDCLASSW { lpfnWndProc: Some(draw), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
    assert_ne!(unsafe { RegisterClassW(&wc) }, 0);
    let client = TestWindow(unsafe {
        CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!("Test client"),
            WS_POPUP, 40, 32, 160, 96, HWND::default(), HMENU::default(), instance, None).unwrap()
    });
    let paint = |color| unsafe { SetWindowLongPtrW(client.0, GWLP_USERDATA, color); };
    let read = || {
        assert!(client.visible() && !client.iconic());
        unsafe {
            let _ = InvalidateRect(client.0, None, false);
            let _ = UpdateWindow(client.0);
        }
        let mut frame = RECT::default();
        unsafe { GetWindowRect(client.0, &mut frame).unwrap(); }
        let (w, h) = ((frame.right - frame.left) as u32, (frame.bottom - frame.top) as u32);
        let mut dib = Surface::new(w, h).expect("private client DIB");
        unsafe {
            // Read only this disposable client's own paint handler. No display DC or desktop fallback.
            SendMessageW(client.0, WM_PRINT, WPARAM(dib.dc().0 as usize), LPARAM(0x04)); // PRF_CLIENT
            assert!(GdiFlush().as_bool());
        }
        let painted = crop_window_pixels(dib.bytes(), w as usize, (0, 0), (w, h)).expect("empty WM_PRINT");
        (painted, frame)
    };
    paint(0xCB5519);
    client.show(SW_SHOWNOACTIVATE);
    let (old, _) = read();
    assert!(old.data().chunks_exact(4).all(|p| p == [203, 85, 25, 255]));
    client.show(SW_SHOWMINNOACTIVE);
    assert!(client.iconic());
    paint(0x22B670);
    client.show(SW_SHOWNOACTIVATE);
    let (new, frame) = read();
    assert!(new.data().chunks_exact(4).all(|p| p == [34, 182, 112, 255]));
    assert!(live_frame::usable_update(&old, &new));
    assert!(!live_frame::usable_update(&old, &old));

    // The compositor may return no frame or stale redirected pixels on a
    // private desktop. The production filter must never promote those pixels.
    let start = Instant::now();
    for ms in [0, 32, 145] {
        std::thread::sleep(Duration::from_millis(ms).saturating_sub(start.elapsed()));
        let Some(printed) = grab_window_bounded(client.0, frame, 8192, 9_000_000) else {
            eprintln!("client sample at {ms}ms: no redirected pixels");
            continue;
        };
        let accepted = live_frame::usable_update(&old, &printed);
        let center = (printed.width() * (printed.height() / 2) + printed.width() / 2) as usize * 4;
        let sample = &printed.data()[center..center + 4];
        eprintln!("client sample at {ms}ms: BGRA={sample:?}, accepted={accepted}");
        if accepted {
            assert_eq!(sample, &[34, 182, 112, 255], "promoted stale redirected pixels");
            assert!(printed.data().chunks_exact(4).all(|p| p == [34, 182, 112, 255]),
                "partial redraw was promoted");
        }
    }
    drop(client);
    unsafe { UnregisterClassW(class, instance).unwrap(); }
}

fn exercise_handoff() {
    // No start/stop, capture, foreground activation or persisted snapshots.
    let mut g = Genie::new();
    let overlay = TestWindow(g.hwnd);
    g.gpu_tried = true;
    g.secs = (0.030, 0.030);
    let first = TestWindow::tile(&mut g, 40, tiny_skia::Color::from_rgba8(25, 85, 203, 255));
    let second = TestWindow::tile(&mut g, 104, tiny_skia::Color::from_rgba8(190, 92, 18, 255));
    assert!(first.visible() && second.visible() && !first.iconic() && !second.iconic());
    let icon = R { x: 8., y: 52., w: 24., h: 24. };
    let minimize = |g: &mut Genie| {
        g.play_set(vec![second.item(g), first.item(g)], icon, false,
            Then::Minimize(vec![first.0, second.0]), Then::Nothing, Pour::Left)
    };

    // Cancelling before the handoff must leave both real windows untouched.
    assert!(minimize(&mut g));
    g.frame();
    assert!(overlay.visible());
    assert!(g.reverse_click(&[first.0]));
    assert!(!g.busy() && !overlay.visible());
    assert!(!first.take_minimize() && !second.take_minimize());
    assert!(!first.iconic() && !second.iconic());

    // The selected group member has no snapshot but still belongs to the
    // pending command. A new selection must not minimize that window.
    assert!(g.play_set(vec![first.item(&g)], icon, false,
        Then::Minimize(vec![first.0, second.0]), Then::Nothing, Pour::Left));
    g.frame();
    g.select_visible(second.0);
    assert!(!g.busy() && !overlay.visible() && g.stack_batch.is_empty());
    assert!(!first.take_minimize() && !second.take_minimize());

    assert!(minimize(&mut g));
    g.frame();
    assert!(g.anim.as_ref().unwrap().entrance.awaiting_surface());
    // 两个测试窗重叠处必须保持前窗像素，不能闪出橙色的后窗。
    let (surface, area) = g.surface.as_mut().unwrap();
    let index = ((70 - area.y as i32) as usize * surface.w as usize + (120 - area.x as i32) as usize) * 4;
    assert_eq!(&surface.bytes()[index..index + 4], &[25, 85, 203, 255]);
    assert!(!first.take_minimize() && !second.take_minimize());
    g.after_composition(true); // Synthetic signal. No claim about physical display timing.
    g.frame();
    assert!(first.take_minimize() && second.take_minimize());
    assert!(overlay.visible() && !first.iconic());
    second.show(SW_SHOWMINNOACTIVE);
    g.frame();
    assert!(second.iconic() && !g.anim.as_ref().unwrap().entrance.moving());
    first.show(SW_SHOWMINNOACTIVE);
    g.frame();
    assert!(first.iconic() && g.anim.as_ref().unwrap().entrance.moving());
    let request = |window: &TestWindow, elapsed| NativeMinimize {
        hwnd: window.0, pid: std::process::id(), requested: Instant::now() - Duration::from_millis(elapsed),
    };
    assert!(!g.prepare_native(request(&first, 1)));
    assert!(!g.prepare_native(request(&second, 1)));
    assert!(g.stack_batch.is_empty());
    reach_endpoint(&mut g);
    g.frame();
    assert!(!g.busy() && !overlay.visible());

    // Then::Nothing lets our tiles acknowledge the restore themselves. The
    // production focus helper must never be invoked from this hidden desktop.
    second.show(SW_SHOWNOACTIVATE);
    assert!(second.visible() && !second.iconic());
    assert!(g.play_set(vec![first.item(&g)], icon, true, Then::Nothing, Then::Nothing, Pour::Left));
    reach_endpoint(&mut g);
    assert!(overlay.visible() && first.iconic());
    first.show(SW_SHOWNOACTIVATE);
    assert!(first.visible() && !first.iconic());
    // 模拟应用在最小化期间已经刷新。旧动画退场不能把新画面重新替换成动画首图。
    let mut updated = Pixmap::new(128, 80).unwrap();
    updated.fill(tiny_skia::Color::from_rgba8(34, 182, 112, 255));
    let live = first.item(&g);
    g.store(live.h, updated, live.win);
    assert!(!g.reverse_click(&[first.0]));
    assert!(!overlay.visible() && !g.busy());
    assert_eq!(&first.item(&g).img.data()[..4], &[34, 182, 112, 255]);
    assert!(!Arc::ptr_eq(&first.item(&g).img, &live.img));

    // A later selection beats an unfinished restore. The target has just
    // appeared, so retiring it must not schedule a snapshot write.
    first.show(SW_SHOWMINNOACTIVE);
    assert!(first.iconic());
    g.secs.1 = 0.5;
    assert!(g.play_set(vec![first.item(&g)], icon, true, Then::Nothing, Then::Nothing, Pour::Left));
    g.frame();
    assert!(overlay.visible() && g.anim.as_ref().unwrap().finished.is_none());
    first.show(SW_SHOWNOACTIVATE);
    assert!(!first.iconic());
    g.select_visible(second.0);
    g.frame();
    assert!(!g.busy() && !overlay.visible() && first.visible() && second.visible());
    assert!(!first.take_minimize() && !second.take_minimize());

    // 模拟快捷键已让真实窗口收起。迟到通知绝不能重新显示整窗，新通知可直接用待命表面。
    let snap = first.item(&g);
    assert!(g.upload_cover(&snap.img, snap.win));
    g.standby = Some((snap.h, Arc::downgrade(&snap.img)));
    first.show(SW_SHOWMINNOACTIVE);
    assert!(first.iconic() && !overlay.visible());
    assert!(!g.prepare_native(request(&first, 200)));
    assert!(!overlay.visible());
    assert!(g.prepare_native(request(&first, 0)));
    assert!(g.cover_armed() && overlay.visible());
    g.disarm();
    assert!(!overlay.visible() && !g.cover_armed());
}

#[test]
#[ignore = "opt in with MACDOCK_TEST_PRIVATE_DESKTOP=1, uses a non-input Win32 desktop"]
fn private_desktop_handoff_and_cancellation() {
    if !std::env::var_os("MACDOCK_TEST_PRIVATE_DESKTOP").is_some_and(|v| v == "1") {
        eprintln!("SKIP: MACDOCK_TEST_PRIVATE_DESKTOP=1 is required");
        return;
    }
    if diagnostics() || OVERLAY.load(Ordering::Relaxed) != 0 || HOOK_THREAD.load(Ordering::Relaxed) != 0 {
        eprintln!("SKIP: run this test alone with Genie diagnostics disabled");
        return;
    }
    let created = AtomicIsize::new(0);
    let outcome = std::thread::scope(|scope| {
        scope.spawn(|| {
            bind_private_desktop(&created)?;
            exercise_handoff();
            exercise_changed_client();
            Ok::<(), String>(())
        }).join()
    });
    let desktop = created.load(Ordering::Acquire);
    if desktop != 0 {
        assert_ne!(unsafe { CloseDesktop(desktop) }, 0, "CloseDesktop: {}", std::io::Error::last_os_error());
    }
    match outcome {
        Ok(Ok(())) => eprintln!("PASS: private non-input desktop, two tiles, handoff, cancellation and updated client pixels"),
        Ok(Err(reason)) => eprintln!("SKIP: could not verify private desktop isolation: {reason}"),
        Err(panic) => std::panic::resume_unwind(panic),
    }
}
