//! Hang watchdog. Record the last UI operation and changes in thread CPU time.
//! A timeout must never suspend other threads or follow pointers into their live stacks.

use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU8, Ordering::Relaxed};
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, GetProcessIdOfThread, GetThreadTimes,
    OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetWindowThreadProcessId, SendMessageTimeoutW, SMTO_NORMAL, WM_NULL,
};

/// What the UI loop is doing now.
pub const IDLE: u8 = 0;
pub const DISPATCH: u8 = 1;
pub const EVENT: u8 = 2;
pub const FRAME: u8 = 3;
pub const GENIE: u8 = 4;
pub const FLUSH: u8 = 5;
const NAMES: [&str; 6] = ["idle (GetMessage)", "dispatching a window message", "handling an event", "dock frame", "genie frame", "DwmFlush"];

static PHASE: AtomicU8 = AtomicU8::new(IDLE);
static DETAIL: AtomicU32 = AtomicU32::new(0); // message id, or event kind
static TARGET: AtomicIsize = AtomicIsize::new(0); // the window the message went to

#[inline]
pub fn mark(phase: u8, detail: u32, hwnd: isize) {
    PHASE.store(phase, Relaxed);
    DETAIL.store(detail, Relaxed);
    TARGET.store(hwnd, Relaxed);
}

/// Starts the watchdog. Call on the UI thread, once its main window exists.
pub fn watch(main: HWND) {
    let tid = unsafe { GetCurrentThreadId() };
    let h = main.0 as isize;
    let _ = std::thread::Builder::new().name("hang-watch".into()).spawn(move || {
        let mut logged = false;
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let window = HWND(h as *mut _);
            if unsafe { GetWindowThreadProcessId(window, None) } != tid { return; }
            let mut r = 0usize;
            let ok = unsafe { SendMessageTimeoutW(window, WM_NULL, WPARAM(0), LPARAM(0), SMTO_NORMAL, 2000, Some(&mut r)) };
            if ok.0 != 0 {
                logged = false; // answering again
                continue;
            }
            if logged {
                continue; // one report per hang
            }
            logged = true;
            write_report(tid);
        }
    });
}

fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

/// 只查询当前进程的线程运行时间。即使目标正处于系统调用或加载器内部，
/// 诊断也不能挂起它、读取栈指针或在进程内手动展开它的栈。
fn cpu_time_us(tid: u32) -> Option<u64> {
    unsafe {
        let thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, tid).ok()?;
        let (mut created, mut exited, mut kernel, mut user) = Default::default();
        // 线程号可能已经被其他进程复用。始终在返回前关闭查询句柄。
        let valid = GetProcessIdOfThread(thread) == GetCurrentProcessId()
            && GetThreadTimes(thread, &mut created, &mut exited, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(thread);
        valid.then(|| ticks(kernel).saturating_add(ticks(user)) / 10)
    }
}

fn write_report(tid: u32) {
    let phase = PHASE.load(Relaxed) as usize;
    let detail = DETAIL.load(Relaxed);
    let target = TARGET.load(Relaxed);
    let mut class = [0u16; 128];
    let cl = if target != 0 { (unsafe { GetClassNameW(HWND(target as *mut _), &mut class) }) as usize } else { 0 };
    let mut s = format!(
        "MacDock {} stopped answering for 2 s at {}\nUI loop: {} (detail {detail:#x}, window {target:#x} {})\n",
        env!("CARGO_PKG_VERSION"),
        crate::hang::now(),
        NAMES.get(phase).copied().unwrap_or("?"),
        String::from_utf16_lossy(&class[..cl]),
    );
    s += &thread_samples("ui", tid, 3);
    // the UI thread may be waiting on one of these (live glass capture, 4 Dec 2026)
    let others: Vec<(&'static str, u32)> = THREADS.lock().map(|t| t.clone()).unwrap_or_default();
    for (name, tid) in others {
        s += &thread_samples(name, tid, 1);
    }
    append(&s);
}

/// Other threads whose activity is relevant to a hang, newest last.
static THREADS: std::sync::Mutex<Vec<(&'static str, u32)>> = std::sync::Mutex::new(Vec::new());

/// Call on a worker thread the UI thread may end up waiting on.
pub fn register(name: &'static str) {
    let tid = unsafe { GetCurrentThreadId() };
    if let Ok(mut t) = THREADS.lock() {
        if t.len() >= 12 {
            t.remove(0);
        }
        t.push((name, tid));
    }
}

/// 多次读取活动计数即可区分持续计算和等待。诊断失败时保留原有主循环阶段信息。
fn thread_samples(name: &str, tid: u32, n: usize) -> String {
    use std::fmt::Write;
    let mut result = String::new();
    let mut last = None;
    for i in 0..n {
        if i != 0 {
            std::thread::sleep(Duration::from_millis(300));
        }
        let Some(cpu) = cpu_time_us(tid) else { break };
        let _ = write!(result, "thread {name} ({tid}) sample {i}: cpu={cpu}us");
        if let Some(previous) = last {
            let _ = write!(result, " delta={}us", cpu.saturating_sub(previous));
        }
        last = Some(cpu);
        result.push('\n');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchdog_can_sample_its_own_thread_without_suspending_it() {
        let tid = unsafe { GetCurrentThreadId() };
        let before = cpu_time_us(tid).expect("current thread exists");
        let report = thread_samples("test", tid, 1);
        assert!(report.contains("sample 0: cpu="));
        assert!(cpu_time_us(tid).unwrap() >= before);
    }

    #[test]
    fn missing_thread_keeps_the_diagnostic_nonfatal() {
        assert_eq!(cpu_time_us(0), None);
        assert!(thread_samples("gone", 0, 2).is_empty());
        assert_eq!(ticks(FILETIME { dwHighDateTime: 1, dwLowDateTime: 42 }), (1u64 << 32) + 42);
    }
}

/// Log worker activity asynchronously when the UI itself remains responsive.
pub fn report_threads(what: &str, threads: &[(&'static str, u32)]) {
    let what = what.to_string();
    let threads = threads.to_vec();
    let _ = std::thread::Builder::new().name("hang-report".into()).spawn(move || {
        let mut s = format!("MacDock {} at {}: {what}\n", env!("CARGO_PKG_VERSION"), crate::hang::now());
        for (name, tid) in threads {
            s += &thread_samples(name, tid, 2);
        }
        append(&s);
    });
}

fn append(s: &str) {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = LOCK.lock();
    let path = format!("{}\\hang.log", crate::config::dir());
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let keep: String = old.chars().rev().take(60_000).collect::<Vec<_>>().into_iter().rev().collect();
    let _ = std::fs::write(&path, format!("{keep}{s}\n"));
}

pub fn panic_report(info: &std::panic::PanicHookInfo<'_>) {
    // No raw payload, user paths, HWNDs or command lines in crash reports.
    let msg = info.payload_as_str().unwrap_or("");
    let category = ["already borrowed","already mutably borrowed","index out of bounds","unwrap","overflow","assertion"]
        .into_iter().find(|kind|msg.contains(kind)).unwrap_or("panic");
    let (file,line)=info.location().map(|l|(l.file().rsplit(['/', '\\']).next().unwrap_or("?"),l.line())).unwrap_or(("?",0));
    let dir=std::path::PathBuf::from(crate::config::dir());
    let _=std::fs::create_dir_all(&dir);
    let path=dir.join("panic.log");
    let report=format!("{} {} Windows build {} {} {}:{} phase={} detail={} recent={:?}\n",
        now(),crate::update::VERSION,crate::compat::build_number(),category,file,line,
        PHASE.load(Relaxed),DETAIL.load(Relaxed),RECENT.get());
    if std::fs::metadata(&path).is_ok_and(|m|m.len()<=8192) {
        let _=std::fs::rename(&path,dir.join("panic.previous.log"));
    }
    let _=std::fs::write(path,report);
}
thread_local! {static RECENT: std::cell::Cell<[u8;8]>=const{std::cell::Cell::new([0;8])};}
pub fn event(kind:u32){
    let mut last=RECENT.get();
    last.rotate_left(1);
    last[7]=kind as u8;
    RECENT.set(last);
}

fn now() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}
