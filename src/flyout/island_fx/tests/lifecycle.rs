//! Exercise real layered-window submissions without ever showing a window.
//! The clock and the media are synthetic. No message loop, application
//! activation, desktop capture or recording device is involved.
use super::*;
use std::mem::size_of;
use windows::Win32::{
    Foundation::{FILETIME, HANDLE},
    System::Threading::{
        GetCurrentProcess, GetCurrentThread, GetGuiResources, GetProcessHandleCount, GetThreadTimes,
        GR_GDIOBJECTS, GR_USEROBJECTS,
    },
    System::WindowsProgramming::QueryThreadCycleTime,
    UI::Input::KeyboardAndMouse::{GetActiveWindow, GetFocus},
};

const CENTER: i32 = 780;
const ANCHOR: Anchor = Anchor {
    center: CENTER as f32,
    width: 174.,
};

fn thread_focus() -> (HWND, HWND) {
    // These refer solely to the calling test thread's input queue.
    unsafe { (GetActiveWindow(), GetFocus()) }
}

fn hidden(hwnd: HWND) {
    assert!(unsafe { IsWindow(hwnd).as_bool() && !IsWindowVisible(hwnd).as_bool() });
    let (active, focus) = thread_focus();
    assert!(active != hwnd && focus != hwnd);
}

fn released(hwnd: HWND) {
    assert!(
        !unsafe { IsWindow(hwnd).as_bool() },
        "Retiring window survived destruction"
    );
    // WM_SIZE can enqueue a restore. A test has no host loop to consume it.
    // Only discard events belonging to this exact destroyed test window.
    crate::EVENTS.with(|events| {
        events
            .borrow_mut()
            .retain(|e| !matches!(e, crate::Ev::Fly(id, _) if *id == hwnd.0 as isize))
    });
}

struct Panel {
    view: Rc<RefCell<View>>,
    window: Option<Flyout>,
}

impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(mut window) = self.window.take() {
            let hwnd = window.hwnd;
            window.close();
            if !std::thread::panicking() {
                released(hwnd);
            }
        }
    }
}

impl Panel {
    fn open(
        art: &Arc<Pixmap>,
        material: u8,
        detached: bool,
        now: Instant,
        old: Option<&mut Retiring>,
        timings: &mut Timings,
    ) -> Self {
        let view = view_for(Page::Music, art, material);
        if detached {
            let mut v = view.borrow_mut();
            v.detached = true;
            v.options["popout_position"] = serde_json::json!([50, 60]);
            v.options["popout_width"] = 496.into();
        }
        let reopening = old.is_some();
        let started = Instant::now();
        let window = with_time(now, || {
            if !detached {
                return opening(view.clone(), 1., ANCHOR, old);
            }
            let panel = IslandPanel::new(view.clone());
            let mut w =
                Flyout::prepare_island(Extra::IslandWindow, Box::new(panel), CENTER, 30, 1., None, old);
            w.start_island_animation(now);
            w
        });
        let mut panel = Self {
            view,
            window: Some(window),
        };
        let w = panel.window();
        if reopening {
            timings.reopen.push(started.elapsed())
        } else {
            timings.open.push(started.elapsed())
        }
        hidden(w.hwnd);
        assert!(w.island_ready());

        // The normal test path uses an instant solid fallback. Exercise the
        // actual material renderer as well, with a fixed synthetic workspace.
        // Time its synchronous test-only preparation separately from opening.
        let prep = Instant::now();
        w.dpi = 1.;
        w.screen_w_px = 1560;
        w.top_px = 30;
        w.notice_area = Some(RECT {
            left: 0,
            top: 0,
            right: 1560,
            bottom: 900,
        });
        let fx = w.island_fx.as_mut().unwrap();
        fx.synthetic = true;
        fx.style = None;
        fx.settle_layout = true;
        with_time(now, || w.render());
        timings.material.push(prep.elapsed());
        hidden(w.hwnd);
        assert!(w.island_ready() && w.island_sampled(now));
        panel
    }

    fn window(&mut self) -> &mut Flyout {
        self.window.as_mut().unwrap()
    }

    fn tick(&mut self, now: Instant, timings: &mut Timings) {
        let w = self.window();
        assert!(w.animating(), "Animation stopped before the expected sample");
        let started = Instant::now();
        with_time(now, || w.anim_tick());
        timings.open_tick.push(started.elapsed());
        assert!(w.island_ready() && w.island_sampled(now));
        hidden(w.hwnd);
    }

    fn retire(mut self, now: Instant) -> Retiring {
        let w = self.window.take().unwrap();
        let before = w.island_fx.as_ref().unwrap().reveal.sample(now);
        let exit = with_time(now, || w.retire_island(now, true)).expect("Expected an animated exit");
        hidden(exit.hwnd);
        assert_eq!(exit.visual.reveal.sample(now), before);
        let flags = unsafe { GetWindowLongW(exit.hwnd, GWL_EXSTYLE) } as u32;
        let passive = WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
        assert_eq!(flags & passive.0, passive.0);
        exit
    }
}

fn close_tick(exit: &mut Retiring, now: Instant, timings: &mut Timings) {
    let start = Instant::now();
    let ok = with_time(now, || exit.tick(now));
    timings.close_tick.push(start.elapsed());
    assert!(ok);
    hidden(exit.hwnd);
}

fn finish(mut exit: Retiring, now: Instant) {
    let hwnd = exit.hwnd;
    assert!(!with_time(now, || exit.tick(now)));
    drop(exit);
    released(hwnd);
}

#[test]
fn hidden_material_switches_preserve_focus_and_main_and_detached_exits_are_independent() {
    let focus = thread_focus();
    let image = sample_artwork();
    let mut timing = Timings::default();
    let start = Instant::now();
    let mut main = Panel::open(&image, 0, false, start, None, &mut timing);
    let mut detached = Panel::open(&image, 1, true, start, None, &mut timing);
    assert_ne!(main.window().hwnd, detached.window().hwnd);
    for panel in [&mut main, &mut detached] {
        panel.tick(at(start, 520), &mut timing);
        let _ = with_time(at(start, 530), || panel.window().handle(FlyEv::Key(9)));
        let focus_spot = panel
            .window()
            .content
            .focus_spot()
            .expect("Missing logical keyboard target");
        for (step, material) in [2u8, 0, 1, 2].into_iter().enumerate() {
            let now = at(start, 600 + step as u64 * 900);
            panel.view.borrow_mut().options["panel_material"] = material.into();
            let window = panel.window();
            with_time(now, || window.render());
            let expected = [Material::Classic, Material::Frosted, Material::Liquid][material as usize];
            assert!(window.island_style.unwrap().material == expected);
            with_time(at(now, 700), || window.anim_tick());
            assert!(window.island_ready());
            assert_eq!(window.content.focus_spot(), Some(focus_spot));
            assert!(window.island_fx.as_ref().unwrap().previous.is_none());
            hidden(window.hwnd);
        }
    }
    let close = at(start, 4600);
    let mut first = main.retire(close);
    let mut second = detached.retire(at(close, 150));
    assert_eq!(exit_lane(first.kind), Lane::Exit);
    assert_eq!(exit_lane(second.kind), Lane::DetachedExit);
    close_tick(&mut first, at(close, 165), &mut timing);
    close_tick(&mut second, at(close, 165), &mut timing);
    assert!(first.progress(at(close, 165)) < second.progress(at(close, 165)));
    finish(first, at(close, 330));
    close_tick(&mut second, at(close, 330), &mut timing);
    finish(second, at(close, 500));
    assert!(thread_focus() == focus, "Hidden panels changed native focus");
}

#[derive(Default)]
struct Timings {
    open: Vec<Duration>,
    reopen: Vec<Duration>,
    material: Vec<Duration>,
    open_tick: Vec<Duration>,
    close_tick: Vec<Duration>,
}

fn distribution(label: &str, samples: &mut [Duration]) {
    assert!(!samples.is_empty());
    samples.sort_unstable();
    let us = |percent: usize| samples[(samples.len() * percent).div_ceil(100) - 1].as_secs_f64() * 1e6;
    eprintln!(
        "{label} n={} wall_us p50={:.1} p95={:.1} p99={:.1} max={:.1}",
        samples.len(),
        us(50),
        us(95),
        us(99),
        us(100)
    );
}

impl Timings {
    fn report(mut self) {
        distribution("prepare hidden", &mut self.open);
        distribution("prepare reverse", &mut self.reopen);
        distribution(
            "synthetic material redraw (synchronous fixture)",
            &mut self.material,
        );
        distribution("opening tick including hidden submit", &mut self.open_tick);
        distribution("closing tick including hidden submit", &mut self.close_tick);
    }
}

fn cycle(art: &Arc<Pixmap>, index: usize, t: Instant, timing: &mut Timings) {
    let detached = index % 2 != 0;
    let material = (index % 3) as u8;
    let mut panel = Panel::open(art, material, detached, t, None, timing);
    panel.tick(at(t, 55), timing);
    panel.tick(at(t, 155), timing);
    let mut exit = panel.retire(at(t, 155));
    let turn = at(t, 210);
    close_tick(&mut exit, turn, timing);
    let position = exit.visual.reveal.sample(turn);
    let mut resumed = Panel::open(art, material, detached, turn, Some(&mut exit), timing);
    assert_eq!(
        resumed.window().island_fx.as_ref().unwrap().reveal.sample(turn),
        position
    );
    let old = exit.hwnd;
    drop(exit);
    released(old);
    for ms in [265, 380, 660] {
        resumed.tick(at(t, ms), timing);
    }
    assert!(!resumed.window().animating());
    let mut exit = resumed.retire(at(t, 680));
    for ms in [706, 785, 864] {
        close_tick(&mut exit, at(t, ms), timing);
    }
    finish(exit, at(t, 1040));
}

fn thread_cpu() -> Option<Duration> {
    let mut f = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut f;
    unsafe { GetThreadTimes(GetCurrentThread(), created, exited, kernel, user) }.ok()?;
    let ticks = |f: &FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    Some(Duration::from_nanos((ticks(kernel) + ticks(user)) * 100))
}

fn thread_cycles() -> Option<u64> {
    let mut count = 0;
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut count) }.ok()?;
    Some(count)
}

fn measure_batch(label: &str, frames: &[Frame], mut run: impl FnMut(Frame)) {
    let mut elapsed = Vec::with_capacity(frames.len() * 3);
    let mut cycles = Vec::with_capacity(frames.len() * 3);
    let cpu = thread_cpu();
    for _ in 0..3 {
        for &f in frames {
            let from = thread_cycles();
            let begin = Instant::now();
            run(f);
            elapsed.push(begin.elapsed());
            if let Some(delta) = thread_cycles()
                .zip(from)
                .and_then(|(end, start)| end.checked_sub(start))
            {
                cycles.push(delta);
            }
        }
    }
    let delta = thread_cpu()
        .zip(cpu)
        .and_then(|(end, begin)| end.checked_sub(begin));
    // GetThreadTimes can round a short batch to zero. Keep native cycles as
    // a distinct counter and never infer CPU time from the display rate.
    if let Some(total) = delta.filter(|d| !d.is_zero()) {
        eprintln!(
            "{label} thread CPU mean_us={:.2} (coarse batch timer)",
            total.as_secs_f64() * 1e6 / elapsed.len() as f64
        );
    } else {
        eprintln!("{label} thread CPU time unavailable or below batch timer resolution");
    }
    if !cycles.is_empty() {
        cycles.sort_unstable();
        let percentile = |rank: usize| cycles[(cycles.len() * rank).div_ceil(100) - 1];
        eprintln!(
            "{label} thread cycles n={} p50={} p95={} p99={}",
            cycles.len(),
            percentile(50),
            percentile(95),
            percentile(99)
        );
    }
    distribution(label, &mut elapsed);
}

/// These are injected clock samples, not hardware display refresh or DWM latency.
/// Replay the same geometry separately for render-only and submit-only costs.
fn cadence(art: &Arc<Pixmap>, hz: u32, t: Instant) -> Vec<(f32, f32, f32)> {
    let mut common = Vec::new();
    let mut timing = Timings::default();
    let mut panel = Panel::open(art, 2, false, t, None, &mut timing);
    let n = (hz * OPEN_MS as u32).div_ceil(1000);
    let mut frames = Vec::with_capacity(n as usize);
    for i in 1..=n {
        let now = t + Duration::from_nanos(i as u64 * 1_000_000_000 / hz as u64);
        panel.tick(now, &mut timing);
        let w = panel.window();
        let fx = w.island_fx.as_ref().unwrap();
        assert!(fx.frame.alpha.is_finite() && (0.0..=1.).contains(&fx.frame.alpha));
        assert!(fx.frame.width > 0. && fx.frame.height > 0. && fx.frame.radius <= fx.frame.height * 0.5);
        // All three rates share exact instants at multiples of 1/12 second.
        if (i * 12) % hz == 0 {
            common.push((fx.frame.width, fx.frame.height, fx.frame.body_alpha));
        }
        if fx.frame.alpha > 0.001 {
            frames.push(fx.frame);
        }
    }
    let w = panel.window();
    assert!(!w.animating());
    let settled = w.island_fx.as_ref().unwrap().sampled;
    assert_eq!(w.island_progress(at(t, 500)), 1.);
    assert!(w.island_fx.as_ref().unwrap().first_submit);
    let idle = Instant::now();
    for i in 0..hz * 60 {
        let now = at(t, 500) + Duration::from_nanos(i as u64 * 1_000_000_000 / hz as u64);
        with_time(now, || w.anim_tick());
    }
    let idle_cost = idle.elapsed();
    assert_eq!(w.island_fx.as_ref().unwrap().sampled, settled);
    assert!(!w.animating());
    eprintln!("Synthetic {hz} Hz, {n} scheduled frames, {} visible geometry samples. 60 virtual idle seconds: 0 repaints, {} guard checks in {:?}.",
        frames.len(),hz*60,idle_cost);
    distribution("fixed-clock tick including hidden submit", &mut timing.open_tick);
    let fx = w.island_fx.as_ref().unwrap();
    let plate = w.glass.as_ref().unwrap();
    let sf = w.surface.as_mut().unwrap();
    measure_batch("cached composition only", &frames, |frame| {
        assert!(composite::paint(
            &mut sf.pixmap(),
            plate,
            None,
            fx.foreground.as_ref(),
            frame
        ));
    });
    let hwnd = w.hwnd;
    let pos = w.pos;
    measure_batch("submit same settled DIB to hidden HWND only", &frames, |_| {
        assert!(sf.try_present_alpha(hwnd, pos.0, pos.1, 255));
    });
    hidden(hwnd);
    common
}

// Query only this test process. The project does not enable the ProcessStatus
// and ProcessSnapshotting bindings. These small Win32 declarations avoid a
// production dependency or any system-wide enumeration of processes/threads.
#[repr(C)]
#[derive(Default)]
struct ProcessMemory {
    cb: u32,
    faults: u32,
    working_set_quota_and_page_file: [usize; 8],
    private_bytes: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn K32GetProcessMemoryInfo(process: HANDLE, data: *mut ProcessMemory, size: u32) -> i32;
    fn PssCaptureSnapshot(process: HANDLE, flags: u32, context: u32, snapshot: *mut HANDLE) -> u32;
    fn PssQuerySnapshot(snapshot: HANDLE, class: i32, info: *mut [u32; 2], size: u32) -> u32;
    fn PssFreeSnapshot(process: HANDLE, snapshot: HANDLE) -> u32;
}

fn threads(process: HANDLE) -> Option<u32> {
    const PSS_CAPTURE_THREADS: u32 = 128;
    const PSS_QUERY_THREAD_INFORMATION: i32 = 5;
    let mut snapshot = HANDLE::default();
    unsafe {
        if PssCaptureSnapshot(process, PSS_CAPTURE_THREADS, 0, &mut snapshot) != 0 {
            return None;
        }
        // PSS_THREAD_INFORMATION only contains a thread count and context size.
        let mut info = [0u32; 2];
        let result = PssQuerySnapshot(
            snapshot,
            PSS_QUERY_THREAD_INFORMATION,
            &mut info,
            size_of::<[u32; 2]>() as u32,
        );
        assert_eq!(
            PssFreeSnapshot(process, snapshot),
            0,
            "PSS snapshot was not released"
        );
        (result == 0).then_some(info[0])
    }
}

struct Usage {
    gdi: u32,
    user: u32,
    handles: Option<u32>,
    threads: Option<u32>,
    private: Option<usize>,
}

impl Usage {
    fn measure(round: usize) -> Self {
        unsafe {
            let process = GetCurrentProcess();
            let threads = threads(process);
            let mut handles = 0;
            let handles = GetProcessHandleCount(process, &mut handles).ok().map(|_| handles);
            let cb = size_of::<ProcessMemory>() as u32;
            let mut counters = ProcessMemory {
                cb,
                ..Default::default()
            };
            let private =
                (K32GetProcessMemoryInfo(process, &mut counters, cb) != 0).then_some(counters.private_bytes);
            let gdi = GetGuiResources(process, GR_GDIOBJECTS);
            let user = GetGuiResources(process, GR_USEROBJECTS);
            eprintln!("After {round} measured rounds: GDI={gdi} USER={user} handles={handles:?} threads={threads:?} private_bytes={private:?}");
            Self {
                gdi,
                user,
                handles,
                threads,
                private,
            }
        }
    }

    fn verify(&self, before: &Self) {
        assert!(
            self.gdi <= before.gdi + 1 && self.user <= before.user + 1,
            "GDI or USER objects accumulated"
        );
        if let Some((start, end)) = before.handles.zip(self.handles) {
            assert!(end <= start + 4, "Process handles accumulated");
        }
        if let Some((start, end)) = before.threads.zip(self.threads) {
            assert!(end <= start + 1, "Threads accumulated");
        }
        if let Some((start, end)) = before.private.zip(self.private) {
            eprintln!(
                "Private byte delta after warmup: {} (includes allocator caches)",
                end as i64 - start as i64
            );
        }
    }
}

#[test]
#[ignore = "Requires WINDOCK_ISLAND_STRESS=1, synthetic hidden only, run this one release test in isolation."]
fn stress_hidden_windows_and_compare_fixed_clock_cadence() {
    assert!(
        std::env::var("WINDOCK_ISLAND_STRESS").as_deref() == Ok("1"),
        "Explicit opt-in required: WINDOCK_ISLAND_STRESS=1"
    );
    let focus = thread_focus();
    let art = sample_artwork();
    let base = Instant::now();
    // Two short passes touch every material and both window classes before
    // baseline sampling. Measured allocations do not include vector growth.
    let mut warm = Timings::default();
    let warm_start = Instant::now();
    for n in 0..6 {
        cycle(&art, n, at(base, n as u64 * 1100), &mut warm);
    }
    eprintln!("6 warmup cycles, elapsed {:?}", warm_start.elapsed());
    drop(warm);
    let mut timing = Timings {
        open: Vec::with_capacity(300),
        reopen: Vec::with_capacity(300),
        material: Vec::with_capacity(600),
        open_tick: Vec::with_capacity(1500),
        close_tick: Vec::with_capacity(1200),
    };
    let before = Usage::measure(0);
    for round in 0..100 {
        for material in 0..3 {
            let n = round * 3 + material;
            cycle(&art, n, at(base, (6 + n) as u64 * 1100), &mut timing);
        }
        if (round + 1) % 25 == 0 {
            let usage = Usage::measure(round + 1);
            if round == 99 {
                usage.verify(&before);
            }
        }
    }
    assert_eq!(timing.open.len(), 300);
    assert_eq!(timing.reopen.len(), 300);
    assert!(thread_focus() == focus);
    timing.report();
    let reference = cadence(&art, 60, at(base, 400_000));
    // 410 ms lands between samples. All three clocks include a fifth
    // common step at 5/12 s, the first frame after the spring has settled.
    assert_eq!(reference.len(), 5);
    assert_eq!(reference.last().unwrap().2, 1.);
    for hz in [120, 144] {
        let actual = cadence(&art, hz, at(base, 400_000 + hz as u64 * 1000));
        assert_eq!(
            actual, reference,
            "Geometry diverged across synthetic frame rates"
        );
    }
    assert!(thread_focus() == focus);
    eprintln!("Hidden window test only. No physical display cadence or scanout latency was measured.");
}
