//! A short-lived copy of the executable forwards one tool event to the
//! already-running UI. No network listener, shell script or stored IPC token.
//! The pipe belongs to this user and both ends check the peer executable.
use super::super::api::wake;
use super::approvals::{self, Decision, Kind, Request, Signal, TIMEOUT};
use super::hooks::{self, HOOK_FLAG};
use super::model::Source;
use serde_json::{json, Value};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, HANDLE, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION};
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const MESSAGE_MAX: usize = 64 * 1024;
const MAX_CLIENTS: usize = 32;
const HANDSHAKE: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(45);

pub(super) enum Event {
    Status(Signal),
    Incoming(Request),
    Closed(u32, bool),
    Unavailable,
}

struct Run {
    stop: AtomicBool,
    permitted: AtomicU8,
    active: AtomicUsize,
    events: SyncSender<Event>,
    host: isize,
}

impl Run {
    fn accepts(&self, source: Source, event: &str) -> bool {
        !self.stop.load(Ordering::Acquire)
            && hooks::supported(source, event)
            && self.permitted.load(Ordering::Acquire) & (1 << source as u8) != 0
    }

    fn notify(&self, event: Event) -> bool {
        if self.stop.load(Ordering::Acquire) || self.events.try_send(event).is_err() {
            return false;
        }
        wake(self.host);
        true
    }
}

pub(super) struct Listener {
    state: Arc<Run>,
    pub rx: Receiver<Event>,
}

impl Listener {
    pub(super) fn start(host: isize, allowed: u8) -> Option<Self> {
        let (events, rx) = mpsc::sync_channel(128);
        let state = Arc::new(Run {
            stop: AtomicBool::new(false),
            permitted: AtomicU8::new(allowed),
            active: AtomicUsize::new(0),
            events,
            host,
        });
        let this = state.clone();
        thread::Builder::new()
            .name("island-approvals".into())
            .spawn(move || {
                if listen(&this).is_err() {
                    this.notify(Event::Unavailable);
                }
            })
            .ok()?;
        Some(Self { state, rx })
    }

    pub(super) fn limit(&self, permitted: u8) {
        self.state.permitted.store(permitted, Ordering::Release);
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Release);
    }
}

fn current_sid() -> io::Result<String> {
    let mut token = HANDLE::default();
    // SAFETY: the token is queried for the current process only. The aligned
    // buffer comfortably fits TOKEN_USER plus a Windows SID (max. 68 bytes).
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut buffer = [0usize; 48];
        let mut len = 0;
        let res = GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            std::mem::size_of_val(&buffer) as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        res?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut name = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut name)?;
        let text = name.to_string();
        let _ = LocalFree(HLOCAL(name.0.cast()));
        text.map_err(|_| io::ErrorKind::InvalidData.into())
    }
}

fn name(sid: &str) -> String {
    #[cfg(test)]
    {
        // 测试永远使用进程隔离的名称，不能连到已启动的 WinDock。
        let owner = std::env::var("WINDOCK_TEST_PIPE_OWNER")
            .ok()
            .and_then(|x| x.parse::<u32>().ok())
            .unwrap_or_else(std::process::id);
        format!(r"\\.\pipe\WinDock.Island.Test.{owner}.{sid}")
    }
    #[cfg(not(test))]
    format!(r"\\.\pipe\WinDock.Island.Agents.v1.{sid}")
}

fn raw(f: &File) -> HANDLE {
    HANDLE(f.as_raw_handle())
}

fn server(sid: &str) -> io::Result<File> {
    let acl = crate::shell::wide(&format!("D:P(A;;GA;;;{sid})"));
    let path = crate::shell::wide(&name(sid));
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: CreateNamedPipe copies the descriptor before it returns. File
    // takes ownership only of the successfully-created server handle.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(acl.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let handle = CreateNamedPipeW(
            PCWSTR(path.as_ptr()),
            PIPE_ACCESS_DUPLEX,
            PIPE_REJECT_REMOTE_CLIENTS | PIPE_NOWAIT | PIPE_TYPE_BYTE,
            MAX_CLIENTS as u32 + 1,
            MESSAGE_MAX as u32 + 16,
            MESSAGE_MAX as u32 + 16,
            300,
            Some(&attributes),
        );
        let error = io::Error::last_os_error();
        let _ = LocalFree(HLOCAL(descriptor.0));
        if handle.is_invalid() {
            return Err(error);
        }
        Ok(File::from_raw_handle(handle.0))
    }
}

fn peer(file: &File, as_server: bool) -> io::Result<u32> {
    let mut pid = 0;
    // SAFETY: each API borrows the still-owned pipe handle for this call.
    unsafe {
        if as_server {
            GetNamedPipeClientProcessId(raw(file), &mut pid)?;
        } else {
            GetNamedPipeServerProcessId(raw(file), &mut pid)?;
        }
    }
    if pid == 0 || pid == std::process::id() || !super::targets::is_same_binary(pid) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(pid)
}

fn available(f: &File) -> io::Result<usize> {
    let mut bytes = 0;
    // SAFETY: no data buffer is requested; only the initialized count is used.
    unsafe {
        PeekNamedPipe(raw(f), None, 0, None, Some(&mut bytes), None)?;
    }
    Ok(bytes as usize)
}

fn send(f: &mut File, data: &Value) -> io::Result<()> {
    let buf = serde_json::to_vec(data)?;
    if buf.len() > MESSAGE_MAX {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    f.write_all(&(buf.len() as u32).to_le_bytes())?;
    f.write_all(&buf)
}

fn receive(f: &mut File, until: Instant) -> io::Result<Value> {
    let mut length = [0; 4];
    loop {
        if available(f)? >= length.len() {
            break;
        }
        if Instant::now() >= until {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(POLL);
    }
    f.read_exact(&mut length)?;
    let n = u32::from_le_bytes(length) as usize;
    if !(1..=MESSAGE_MAX).contains(&n) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    while available(f)? < n {
        if Instant::now() >= until {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(POLL);
    }
    let mut data = vec![0; n];
    f.read_exact(&mut data)?;
    Ok(serde_json::from_slice(&data)?)
}

fn listen(run: &Arc<Run>) -> io::Result<()> {
    let sid = current_sid()?;
    while !run.stop.load(Ordering::Acquire) {
        let mut f = server(&sid)?;
        loop {
            if run.stop.load(Ordering::Acquire) {
                return Ok(());
            }
            // SAFETY: the pipe is synchronous and nonblocking. A racing
            // client can already be connected before this call.
            match unsafe { ConnectNamedPipe(raw(&f), None) } {
                // With PIPE_NOWAIT success means that this instance has
                // started listening, not that a client has connected yet.
                Ok(()) => thread::sleep(POLL),
                Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => break,
                Err(e) if e.code() == ERROR_PIPE_LISTENING.to_hresult() => thread::sleep(POLL),
                Err(_) => break,
            }
        }
        if run.active.load(Ordering::Relaxed) >= MAX_CLIENTS {
            continue;
        }
        let state = run.clone();
        state.active.fetch_add(1, Ordering::Relaxed);
        let worker = thread::Builder::new()
            .name("island-hook-event".into())
            .spawn(move || {
                let _ = process(&mut f, &state);
                state.active.fetch_sub(1, Ordering::Relaxed);
            });
        if worker.is_err() {
            run.active.fetch_sub(1, Ordering::Relaxed);
        }
    }
    Ok(())
}

fn process(f: &mut File, run: &Run) -> io::Result<()> {
    let start = Instant::now();
    let client = peer(f, true)?;
    let hello = receive(f, start + HANDSHAKE)?;
    let Some(source) = hello["provider"].as_str().and_then(Source::from_slug) else {
        return Ok(());
    };
    let event = hello["event"].as_str().unwrap_or("");
    if !run.accepts(source, event) {
        return Ok(());
    }
    send(f, &json!({"accept":true}))?;
    let msg = receive(f, start + HANDSHAKE)?;
    if !run.accepts(source, event) {
        return Ok(());
    }
    let pid = super::targets::originating_process(client, source);
    let Some(signal) = Signal::parse(source, event, &msg, pid) else {
        return Ok(());
    };
    let kind = Kind::parse(&signal, &msg);
    if let Some(kind) = kind {
        let front = super::targets::foreground_matches(&signal);
        let (card, rx) = Request::new(signal, kind, start, front);
        let id = card.token;
        let alive = card.alive.clone();
        if !run.notify(Event::Incoming(card)) {
            return Ok(());
        }
        let result = wait_for_reply(f, start + TIMEOUT, &rx, run, source, event);
        alive.store(false, Ordering::Release);
        run.notify(Event::Closed(id, result.is_ok()));
        result
    } else {
        run.notify(Event::Status(signal));
        send(f, &json!({}))
    }
}

fn wait_for_reply(
    f: &mut File,
    until: Instant,
    rx: &Receiver<Decision>,
    run: &Run,
    source: Source,
    event: &str,
) -> io::Result<()> {
    let decision = loop {
        if !run.accepts(source, event) || Instant::now() >= until {
            break Decision::Return;
        }
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(reply) if Instant::now() < until && run.accepts(source, event) => break reply,
            Err(RecvTimeoutError::Timeout) => {
                let _ = available(f)?;
            }
            _ => break Decision::Return,
        }
    };
    send(f, &decision.encode())?;
    if decision != Decision::Return {
        // Only remove a decided card after the client confirms receipt.
        let ack = receive(f, Instant::now() + HANDSHAKE)?;
        if ack["received"] != true {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
    }
    Ok(())
}

fn client(source: Source, event: &str) -> io::Result<()> {
    let path = name(&current_sid()?);
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .security_qos_flags(SECURITY_IDENTIFICATION.0);
    let deadline = Instant::now() + Duration::from_millis(750);
    let mut file = loop {
        match options.open(&path) {
            Ok(file) => break file,
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) && Instant::now() < deadline =>
            {
                // Several sessions can call the helper in one scheduler tick.
                // Bounded retry gives the listener time to post the next pipe.
                thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error),
        }
    };
    peer(&file, false)?;
    // A tool may retain its opt-in hook after the user disables that
    // source. Ask the UI before even consuming the caller's stdin.
    send(&mut file, &json!({"provider":source.slug(),"event":event}))?;
    let consent = receive(&mut file, Instant::now() + HANDSHAKE)?;
    if consent["accept"] != true {
        return Ok(());
    }
    let mut raw = Vec::new();
    io::stdin().take(512 * 1024 + 1).read_to_end(&mut raw)?;
    if raw.len() > 512 * 1024 {
        return Ok(());
    }
    let input: Value = serde_json::from_slice(&raw)?;
    if input["hook_event_name"] != event {
        return Ok(());
    }
    // Never forward the prompt, transcript path, tool response or agent
    // credential fields. Only requests awaiting a decision need tool input.
    let mut msg = json!({
        "session_id":input["session_id"],
        "turn_id":input["turn_id"], "cwd":input["cwd"], "tool_name":input["tool_name"],
        "notification_type":input["notification_type"]
    });
    if matches!(event, "PermissionRequest" | "PreToolUse") {
        msg["tool_input"] = input["tool_input"].clone();
    }
    send(&mut file, &msg)?;
    let answer = receive(&mut file, Instant::now() + TIMEOUT + HANDSHAKE)?;
    if let Some(reply) = approvals::reply(source, event, &input, &answer) {
        let mut output = io::stdout().lock();
        serde_json::to_writer(&mut output, &reply)?;
        output.write_all(b"\n")?;
        output.flush()?;
        let _ = send(&mut file, &json!({"received":true}));
    }
    Ok(())
}

/// Run before the single-instance mutex, diagnostics and UI initialization.
/// An unavailable host or malformed event always leaves normal approval in
/// the source client, with no output and no elevation or config changes.
pub(crate) fn run_hook_if_requested() -> bool {
    let mut args = std::env::args_os().skip(1);
    if !args.next().is_some_and(|a| a == HOOK_FLAG) {
        return false;
    }
    let source = args.next().and_then(|a| Source::from_slug(a.to_str()?));
    let event = args.next().and_then(|a| a.into_string().ok());
    if let (Some(source), Some(event), None) = (source, event, args.next()) {
        if hooks::supported(source, &event) {
            let _ = client(source, &event);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_windows_pipe_returns_only_the_selected_decision() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const OWNER: &str = "WINDOCK_TEST_PIPE_OWNER";
        // 子进程只执行本测试。输入来自父测试的固定样例，绝不读取真实客户端或启动桌面应用。
        if std::env::var_os(OWNER).is_some() {
            client(Source::Codex, "PermissionRequest").unwrap();
            return;
        }
        let mut transport = server(&current_sid().unwrap()).unwrap();
        let test = "island::agents::pipe::tests::isolated_windows_pipe_returns_only_the_selected_decision";
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture", "--test-threads=1"])
            .env(OWNER, std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0)
            .spawn()
            .unwrap();
        let input = json!({"session_id":"synthetic","hook_event_name":"PermissionRequest",
            "tool_name":"Read","tool_input":{"file_path":"fixture.txt"},"prompt":"not-forwarded"});
        serde_json::to_writer(child.stdin.take().unwrap(), &input).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < until, "test pipe was never connected");
            match unsafe { ConnectNamedPipe(raw(&transport), None) } {
                Err(err) if err.code() == ERROR_PIPE_CONNECTED.to_hresult() => break,
                Ok(()) => {}
                Err(err) if err.code() == ERROR_PIPE_LISTENING.to_hresult() => {}
                Err(err) => panic!("test pipe connection failed: {err}"),
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(peer(&transport, true).unwrap(), child.id());
        let hello = receive(&mut transport, until).unwrap();
        assert_eq!(hello["event"], "PermissionRequest");
        send(&mut transport, &json!({"accept":true})).unwrap();
        let msg = receive(&mut transport, until).unwrap();
        assert!(msg.get("prompt").is_none());
        assert_eq!(msg["tool_input"]["file_path"], "fixture.txt");
        let (events, _) = mpsc::sync_channel(1);
        let run = Run {
            stop: AtomicBool::new(false),
            permitted: AtomicU8::new(1 << Source::Codex as u8),
            active: AtomicUsize::new(0),
            events,
            host: 0,
        };
        let (tx, rx) = mpsc::channel();
        tx.send(Decision::Deny).unwrap();
        wait_for_reply(
            &mut transport,
            until,
            &rx,
            &run,
            Source::Codex,
            "PermissionRequest",
        )
        .unwrap();
        drop(transport);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let result = String::from_utf8(output.stdout).unwrap();
        assert!(result.contains(r#""behavior":"deny""#));
        assert!(!result.contains("not-forwarded"));
    }

    #[test]
    fn consent_is_specific_to_the_source_and_is_rechecked_on_shutdown() {
        let (events, _) = mpsc::sync_channel(1);
        let state = Run {
            stop: AtomicBool::new(false),
            permitted: AtomicU8::new(1 << Source::Codex as u8),
            active: AtomicUsize::new(0),
            events,
            host: 0,
        };
        assert!(state.accepts(Source::Codex, "PermissionRequest"));
        assert!(!state.accepts(Source::Claude, "PermissionRequest"));
        assert!(!state.accepts(Source::Codex, "PreToolUse"));
        assert!(!state.accepts(Source::Doubao, "PermissionRequest"));
        state.stop.store(true, Ordering::Release);
        assert!(!state.accepts(Source::Codex, "PermissionRequest"));
    }
}
