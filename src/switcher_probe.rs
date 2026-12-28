//! Run switcher_live alone on an idle, isolated Windows desktop.
//! MACDOCK_SWITCHER_INPUT_PROBE=1 also measures the same 60 switches with
//! a focused edit control in each fixture. No extra global input is sent.
use std::{
    cell::Cell,
    sync::atomic::{AtomicI64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}},
    time::{Duration, Instant},
};
use windows::{
    core::w,
    Win32::{
        Foundation::*,
        System::{LibraryLoader::GetModuleHandleW, Performance::{QueryPerformanceCounter, QueryPerformanceFrequency}},
        UI::{Input::KeyboardAndMouse::*, Shell::{DefSubclassProc, SetWindowSubclass}, WindowsAndMessaging::*},
    },
};
static FORWARD: AtomicUsize = AtomicUsize::new(0);
static REVERSE: AtomicUsize = AtomicUsize::new(0);
static NATIVE: AtomicUsize = AtomicUsize::new(0);
static COMMITS: AtomicUsize = AtomicUsize::new(0);
static LAST_COMMIT: AtomicI64 = AtomicI64::new(0);

unsafe extern "system" fn dispatched(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 && w.0 == PM_REMOVE.0 as usize {
        let m = &*(l.0 as *const MSG);
        if m.message == WM_APP + 1 { // WM_SW_TAB, high bits carry the input timestamp
            if m.wParam.0 & 1 != 0 {
                REVERSE.fetch_add(1, Relaxed);
            } else {
                FORWARD.fetch_add(1, Relaxed);
            }
        } else if m.message == WM_APP + 3 { // WM_SW_COMMIT
            LAST_COMMIT.store(ticks(), Relaxed);
            COMMITS.fetch_add(1, Release);
        }
    }
    CallNextHookEx(None, code, w, l)
}

fn measure_input() -> bool {
    std::env::var_os("MACDOCK_SWITCHER_INPUT_PROBE").is_some_and(|v| v == "1")
}

// Parent and fixture processes share QPC, unlike process-local Instant epochs.
fn ticks() -> i64 {
    let mut value = 0;
    unsafe { let _ = QueryPerformanceCounter(&mut value); }
    value
}

const CHECK_EDIT: u32 = WM_APP + 101;
const EDIT_READY: windows::core::PCWSTR = w!("MacDock.SwitcherProbe.EditReady");

unsafe extern "system" fn fixture(
    host: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, edit: usize,
) -> LRESULT {
    match msg {
        WM_ACTIVATE if w.0 & 0xffff != 0 => {
            // Wait for normal activation and the fixture's next message pump.
            let _ = PostMessageW(host, CHECK_EDIT, WPARAM(0), LPARAM(0));
        }
        CHECK_EDIT => {
            let edit = HWND(edit as *mut _);
            if GetForegroundWindow() != host || !IsChild(host, edit).as_bool()
                || crate::shell::window_pid(edit) != std::process::id() {
                return LRESULT(0);
            }
            if GetFocus() == host { let _ = SetFocus(edit); }
            if GetFocus() == edit && GetForegroundWindow() == host {
                let before = GetWindowTextLengthW(edit);
                // Only the child process talks to its own edit. This checks UI
                // responsiveness, not hardware input routing or IME latency.
                SendMessageW(edit, WM_CHAR, WPARAM(b'x' as usize), LPARAM(1));
                if GetWindowTextLengthW(edit) == before + 1 {
                    let _ = SetPropW(host, EDIT_READY, HANDLE(ticks() as *mut _));
                }
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => { let _ = RemovePropW(host, EDIT_READY); }
        _ => {}
    }
    DefSubclassProc(host, msg, w, l)
}

thread_local! {
    static FOREGROUND: Cell<Option<(HWND, i64)>> = const { Cell::new(None) };
}

fn elapsed_us(start: i64, commit: i64, observed: i64, deadline: i64, hz: i64) -> Option<u64> {
    (start > 0 && hz > 0 && commit >= start && (commit..=deadline).contains(&observed))
        .then(|| ((observed - start) as f64 * 1_000_000. / hz as f64).round() as u64)
}

fn percentiles(values: &mut [u64]) -> Option<(u64, u64)> {
    if values.is_empty() { return None; }
    values.sort_unstable();
    let rank = |p: usize| values[(values.len() * p).div_ceil(100) - 1];
    Some((rank(50), rank(95)))
}

fn time_field(value: Option<u64>) -> String {
    value.map_or_else(|| "NA".into(), |us| us.to_string())
}

fn report(name: &str, samples: &[Option<u64>]) {
    let mut valid: Vec<_> = samples.iter().flatten().copied().collect();
    let times = percentiles(&mut valid);
    println!("{name} samples={} success={} timeout={} p50_us={} p95_us={}",
        samples.len(), valid.len(), samples.len() - valid.len(),
        time_field(times.map(|v| v.0)), time_field(times.map(|v| v.1)));
}

#[test]
fn input_timings_reject_stale_and_late_samples() {
    let elapsed = |stamp| elapsed_us(100_000, 120_000, stamp, 550_000, 10_000_000);
    assert_eq!(elapsed_us(100_000, 0, 150_000, 550_000, 10_000_000), None);
    assert_eq!(elapsed(0), None);
    assert_eq!(elapsed(99_999), None);
    assert_eq!(elapsed(110_000), None);
    assert_eq!(elapsed(180_000), Some(8_000));
    assert_eq!(elapsed(550_000), Some(45_000));
    assert_eq!(elapsed(550_001), None);
}

#[test]
fn input_percentiles_use_nearest_rank_and_handle_no_successes() {
    assert_eq!(percentiles(&mut []), None);
    assert_eq!(percentiles(&mut [41]), Some((41, 41)));
    assert_eq!(percentiles(&mut (1..=20).rev().collect::<Vec<_>>()), Some((10, 19)));
}

unsafe fn pause(ms: u64) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(ms) {
        let mut m = MSG::default();
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&m);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
#[test]
#[ignore = "temporary test windows for switcher_live only"]
fn probe_windows() {
    if std::env::var_os("MD_TEMP_WINDOWS").is_none() {
        return;
    }
    unsafe {
        let mut windows = Vec::new();
        for i in 0..1 {
            let h = CreateWindowExW(
                WS_EX_APPWINDOW,
                w!("STATIC"),
                w!("MacDock temporary switch test"),
                WS_OVERLAPPEDWINDOW,
                100 + 100 * i,
                160,
                320,
                160,
                None,
                None,
                GetModuleHandleW(None).unwrap(),
                None,
            )
            .unwrap();
            if measure_input() {
                let edit = CreateWindowExW(
                    WINDOW_EX_STYLE(0), w!("EDIT"), w!(""), WS_CHILD | WS_VISIBLE | WS_BORDER,
                    12, 12, 260, 30, h, None, GetModuleHandleW(None).unwrap(), None,
                ).unwrap();
                assert!(SetWindowSubclass(h, Some(fixture), 1, edit.0 as usize).as_bool());
            }
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
            windows.push(h);
        }
        let until = Instant::now() + Duration::from_secs(14);
        while Instant::now() < until && windows.iter().any(|h| IsWindow(*h).as_bool()) {
            pause(5);
        }
    }
}
unsafe fn keys(seq: &[(VIRTUAL_KEY, bool)]) -> i64 {
    let list: Vec<_> = seq
        .iter()
        .map(|(key, up)| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: *key,
                    dwFlags: if *up {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS(0)
                    },
                    ..Default::default()
                },
            },
        })
        .collect();
    let sent = ticks();
    assert_eq!(
        SendInput(&list, std::mem::size_of::<INPUT>() as i32),
        list.len() as u32
    );
    sent
}
#[test]
#[ignore = "sends actual Windows shortcuts, run only on an idle interactive desktop"]
fn switcher_live() {
    use windows::Win32::UI::Accessibility::*;
    unsafe extern "system" fn switched(
        _: HWINEVENTHOOK,
        _: u32,
        _: HWND,
        _: i32,
        _: i32,
        _: u32,
        _: u32,
    ) {
        NATIVE.fetch_add(1, Relaxed);
    }
    unsafe extern "system" fn foreground_event(
        _: HWINEVENTHOOK, _: u32, h: HWND, object: i32, child: i32, _: u32, _: u32,
    ) {
        // Callback delivery may be later than the child processing its input.
        if object == 0 && child == 0 { FOREGROUND.set(Some((h, ticks()))); }
    }
    unsafe {
        let original = GetForegroundWindow();
        struct Restore(HWND);
        impl Drop for Restore {
            fn drop(&mut self) {
                unsafe {
                    let _ = SetForegroundWindow(self.0);
                }
            }
        }
        let _restore = Restore(original);
        crate::switcher::start();
        pause(900);
        let mut h = HWND::default();
        loop {
            h = FindWindowExW(None, h, w!("MacDockSwitcher"), None).unwrap();
            if crate::shell::window_pid(h) == std::process::id() {
                break;
            }
        }
        let hook = SetWindowsHookExW(
            WH_GETMESSAGE,
            Some(dispatched),
            None,
            GetWindowThreadProcessId(h, None),
        )
        .unwrap();
        let native = SetWinEventHook(
            0x14,
            0x14,
            None,
            Some(switched),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        assert!(!native.is_invalid());
        let root = std::env::temp_dir().join(format!("switch-test-fixture-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let mut children = vec![];
        for name in [
            "WindowFixtureA.exe",
            "WindowFixtureB.exe",
            "WindowFixtureC.exe",
        ] {
            let exe = root.join(name);
            std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
            let child = std::process::Command::new(&exe)
                .env("MD_TEMP_WINDOWS", "1")
                .args(["--ignored", "--exact", "switcher_probe::probe_windows"])
                .spawn()
                .unwrap();
            children.push((child, exe));
            pause(250);
        }
        let owned = |h: HWND| {
            let pid = crate::shell::window_pid(h);
            children
                .iter()
                .any(|(c, _)| c.id() == pid)
        };
        let idle = || {
            [VK_MENU, VK_CONTROL, VK_LWIN, VK_RWIN, VK_SHIFT, VK_TAB]
                .iter()
                .all(|v| GetAsyncKeyState(v.0 as i32) >= 0)
        };
        assert!(owned(GetForegroundWindow()) && idle(), "test window not active or keys held");
        keys(&[(VK_TAB, false), (VK_TAB, true)]);
        pause(80);
        assert_eq!(FORWARD.load(Relaxed) + REVERSE.load(Relaxed), 0);
        let mut hz = 0;
        let observer = measure_input().then(|| {
            QueryPerformanceFrequency(&mut hz).unwrap();
            let hook = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND,
                None, Some(foreground_event), 0, 0, WINEVENT_OUTOFCONTEXT);
            assert!(!hook.is_invalid());
            hook
        });
        let mut sent_ticks = Vec::with_capacity(60);
        let mut foreground_us = Vec::with_capacity(60);
        let mut edit_us = Vec::with_capacity(60);
        let mut changes = 0;
        for i in 0..60 {
            let old = GetForegroundWindow();
            assert!(
                owned(old) && idle(),
                "focus left test windows or keys held at {i}"
            );
            let mut seq = vec![(VK_LMENU, false), (VK_TAB, false)];
            if i % 3 == 0 {
                seq.extend([
                    (VK_TAB, true),
                    (VK_TAB, false),
                    (VK_TAB, true),
                    (VK_LSHIFT, false),
                    (VK_TAB, false),
                    (VK_TAB, true),
                    (VK_LSHIFT, true),
                    (VK_LMENU, true),
                ]);
            } else if i % 3 == 1 {
                seq.extend([(VK_LMENU, true), (VK_TAB, true)]);
            } else {
                seq.extend([(VK_TAB, true), (VK_LMENU, true)]);
            }
            let wait_ms = if i % 10 == 9 { 150 } else { 45 };
            FOREGROUND.set(None);
            let caught_up = COMMITS.load(Acquire) == i;
            let sent = keys(&seq);
            pause(wait_ms);
            let target = GetForegroundWindow();
            changes += usize::from(target != old);
            if observer.is_some() {
                // Preserve the original burst cadence. Observations outside
                // this round's window are timeouts, never zero-latency hits.
                let deadline = sent + hz * wait_ms as i64 / 1000;
                let commit = if caught_up && COMMITS.load(Acquire) == i + 1 {
                    LAST_COMMIT.load(Relaxed)
                } else { 0 };
                let mut event = 0;
                let mut edit = 0;
                if target != old && owned(target) {
                    if let Some((h, at)) = FOREGROUND.get() {
                        if h == target { event = at; }
                    }
                    edit = GetPropW(target, EDIT_READY).0 as i64;
                }
                sent_ticks.push(sent);
                foreground_us.push(elapsed_us(sent, commit, event, deadline, hz));
                edit_us.push(elapsed_us(sent, commit, edit, deadline, hz));
            }
        }
        if let Some(observer) = observer {
            let _ = UnhookWinEvent(observer);
            println!("QPC frequency={hz}Hz, observation window 45ms (every 10th round 150ms)");
            for (i, sent) in sent_ticks.iter().enumerate() {
                println!("round={} send_qpc={sent} foreground_callback_us={} edit_processed_us={}",
                    i + 1, time_field(foreground_us[i]), time_field(edit_us[i]));
            }
            report("send_to_foreground_callback", &foreground_us);
            report("send_to_fixture_edit", &edit_us);
        }
        pause(500);
        println!(
            "forward={} reverse={} native_switch_start={} foreground_changes={changes}",
            FORWARD.load(Relaxed),
            REVERSE.load(Relaxed),
            NATIVE.load(Relaxed)
        );
        if owned(GetForegroundWindow()) && idle() {
            keys(&[
                (VK_LWIN, false),
                (VK_TAB, false),
                (VK_TAB, true),
                (VK_LWIN, true),
            ]);
            pause(600);
            let cls = crate::class_of(GetForegroundWindow());
            println!("Win+Tab foreground class={cls}");
            if matches!(
                cls.as_str(),
                "MultitaskingViewFrame"
                    | "XamlExplorerHostIslandWindow"
                    | "Windows.UI.Core.CoreWindow"
            ) && idle()
            {
                keys(&[
                    (VK_LWIN, false),
                    (VK_TAB, false),
                    (VK_TAB, true),
                    (VK_LWIN, true),
                ]);
                pause(500);
            }
        }
        UnhookWindowsHookEx(hook).unwrap();
        let _ = UnhookWinEvent(native);
        for w in crate::shell::Shell::default().app_windows() {
            if children
                .iter()
                .any(|(c, _)| crate::shell::window_pid(w.hwnd) == c.id())
            {
                let _ = PostMessageW(w.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        for (mut c, path) in children {
            let _ = c.wait();
            let _ = std::fs::remove_file(path);
        }
        let _ = std::fs::remove_dir(root);
        let _ = SetForegroundWindow(original);
        assert_eq!(
            (
                FORWARD.load(Relaxed),
                REVERSE.load(Relaxed),
                NATIVE.load(Relaxed)
            ),
            (80, 20, 0)
        );
        assert!(changes > 0);
        if !edit_us.is_empty() {
            assert!(edit_us.iter().zip(&foreground_us).any(|(edit, fg)| edit.is_some() && fg.is_some()),
                "no switch reported both foreground and fixture input within the observation window");
        }
    }
}
