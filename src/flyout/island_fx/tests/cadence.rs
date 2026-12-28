//! Opt-in, real elapsed time for the cached 200% player. All pixels are
//! synthetic. Hidden HWND completion measures submission, never scanout.
use super::*;
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::Threading::CreateEventW,
    UI::Input::KeyboardAndMouse::{GetActiveWindow, GetFocus},
};

struct Wake(HANDLE);
impl Drop for Wake {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Hidden(Flyout);
impl Drop for Hidden {
    fn drop(&mut self) {
        let hwnd = self.0.hwnd;
        self.0.close();
        crate::EVENTS.with(|q| {
            q.borrow_mut()
                .retain(|e| !matches!(e,crate::Ev::Fly(id,_) if *id==hwnd.0 as isize))
        });
    }
}

fn prepare(image: &Arc<Pixmap>, start: Instant) -> Hidden {
    // The initial hidden layout uses no backdrop. Fix its coordinates before
    // building the only liquid plate, regardless of the test machine's DPI.
    let view = view_for(Page::Music, image, 0);
    let anchor = Anchor {
        center: 1560.,
        width: 348.,
    };
    let mut panel = Hidden(with_time(start, || opening(view.clone(), 2., anchor, None)));
    let w = &mut panel.0;
    view.borrow_mut().options["panel_material"] = 2.into();
    w.dpi = 2.;
    w.screen_w_px = 3120;
    w.top_px = 60;
    w.notice_area = Some(RECT {
        left: 0,
        top: 0,
        right: 3120,
        bottom: 1800,
    });
    w.glass = None;
    let fx = w.island_fx.as_mut().unwrap();
    fx.synthetic = true;
    fx.style = None;
    fx.measure = true;
    fx.settle_layout = true;
    with_time(start, || w.render());
    assert!(w.island_ready() && !unsafe { IsWindowVisible(w.hwnd).as_bool() });
    assert!(w.island_style.unwrap().material == Material::Liquid);
    let sf = w.surface.as_ref().unwrap();
    let plate = w.glass.as_ref().unwrap();
    assert_eq!((sf.w, sf.h), (plate.width(), plate.height()));
    // A failed material render can leave an otherwise valid solid fallback.
    // Ensure this run includes the varying synthetic liquid background.
    let mid = sf.h / 2;
    let reference = plate.pixel(sf.w / 4, mid);
    assert!(
        (sf.w / 4..3 * sf.w / 4).any(|x| plate.pixel(x, mid) != reference),
        "Expected synthetic glass, received a solid fallback"
    );
    assert!(w.island_fx.as_ref().unwrap().previous.is_none());
    panel
}

struct Run {
    first: Duration,
    gaps: Vec<Duration>,
    work: Vec<Work>,
    missed: u64,
}

struct Work {
    late: Duration,
    paint: Duration,
    submit: Duration,
    slot: u64,
}

fn expand(w: &mut Flyout, event: HANDLE, hz: u64, cold_start: Option<Instant>) -> Run {
    let fx = w.island_fx.as_mut().unwrap();
    let sf = w.surface.as_mut().unwrap();
    let plate = w.glass.as_ref().unwrap();
    let fg = fx.foreground.as_ref().unwrap();
    let (x, y) = w.pos;
    // The first layout already submitted the initial transparent surface.
    // A later transparent reset belongs to neither neighbouring expansion.
    if cold_start.is_none() {
        sf.bytes().fill(0);
        assert!(sf.try_present_alpha(w.hwnd, x, y, 255));
    }
    let mut gaps = Vec::with_capacity(hz as usize);
    let mut work = Vec::with_capacity(hz as usize);
    let mut last = None;
    let mut first = None;
    let mut attempted = 0;
    let mut slot = 1;
    let start = Instant::now();
    fx.reveal.jump(0.);
    fx.reveal.retarget(1., OPEN_MS, true, start);
    loop {
        // A never-signalled local event lets the native one-shot timer wait
        // without pumping a desktop queue. Skip expired slots, never spin.
        let due = start + Duration::from_nanos(slot * 1_000_000_000 / hz);
        crate::frame_pacing::wait_signal(event, due.saturating_duration_since(Instant::now()));
        let now = Instant::now();
        attempted += 1;
        let frame = fx.geometry(w.pos, (sf.w, sf.h), w.dpi, now);
        if composite::paint(&mut sf.pixmap(), plate, None, Some(fg), frame) {
            let composed = Instant::now();
            let ok = sf.try_present_alpha(w.hwnd, x, y, 255);
            let submitted = Instant::now();
            assert!(ok, "Hidden frame submission failed");
            work.push(Work {
                late: now.saturating_duration_since(due),
                paint: composed - now,
                submit: submitted - composed,
                slot,
            });
            if let Some(prior) = last.replace(submitted) {
                gaps.push(submitted.duration_since(prior));
            } else {
                first = Some(submitted.duration_since(cold_start.unwrap_or(start)));
            }
        } else {
            assert!(frame.alpha <= 0.001, "A visible frame failed to compose");
        }
        if !fx.reveal.running(now) {
            break;
        }
        let next = 1 + (start.elapsed().as_nanos() * u128::from(hz) / 1_000_000_000) as u64;
        slot = next.max(slot + 1);
    }
    assert!(!unsafe { IsWindowVisible(w.hwnd).as_bool() });
    let slots = (OPEN_MS as f64 * hz as f64 / 1000.).ceil() as u64;
    Run {
        first: first.expect("No nontransparent submit"),
        gaps,
        work,
        missed: slots.saturating_sub(attempted),
    }
}

fn stats(label: &str, values: &mut [Duration], hz: u64) {
    if values.is_empty() {
        eprintln!("{label}: no intervals available");
        return;
    }
    values.sort_unstable();
    let us = |p: usize| values[(values.len() * p).div_ceil(100) - 1].as_secs_f64() * 1e6;
    let late = values
        .iter()
        .filter(|d| d.as_nanos() * u128::from(hz) > 1_500_000_000)
        .count();
    eprintln!(
        "{label} n={} p50={:.0}us p95={:.0}us p99={:.0}us >1.5T={late}/{} ({:.2}%)",
        values.len(),
        us(50),
        us(95),
        us(99),
        values.len(),
        100. * late as f64 / values.len() as f64
    );
}

/// Production can present its tinted fallback without waiting for the optical
/// worker. This isolates that path from generation of the synthetic wallpaper.
#[test]
#[ignore = "Release only, WINDOCK_ISLAND_CADENCE=1. Creates hidden synthetic panels without screen capture."]
fn first_submit_while_the_material_is_pending() {
    assert!(!cfg!(debug_assertions));
    assert_eq!(std::env::var("WINDOCK_ISLAND_CADENCE").as_deref(), Ok("1"));
    assert!(std::env::var_os("WINDOCK_ISLAND_PREVIEW").is_none());
    assert!(!crate::backdrop::PANEL_LIVE.load(std::sync::atomic::Ordering::Relaxed));
    let timer = Wake(unsafe { CreateEventW(None, false, false, None) }.unwrap());
    let cover = sample_artwork();
    let anchor = Anchor {
        center: 1560.,
        width: 348.,
    };
    let period = Duration::from_secs_f64(1. / 120.);
    let mut totals = Vec::with_capacity(33);
    let mut setup = Vec::with_capacity(33);
    for _ in 0..33 {
        let start = Instant::now();
        let view = view_for(Page::Music, &cover, 2);
        let mut panel = Hidden(with_time(start, || opening(view, 2., anchor, None)));
        let w = &mut panel.0;
        assert_eq!(w.dpi, 2.);
        assert!(!w.island_fx.as_ref().unwrap().first_submit);
        let visible = Instant::now();
        w.start_island_animation(visible);
        setup.push(visible - start);
        for _ in 0..4 {
            crate::frame_pacing::wait_signal(timer.0, period);
            with_time(Instant::now(), || w.anim_tick());
            if w.island_fx.as_ref().unwrap().first_submit {
                break;
            }
        }
        totals.push(start.elapsed());
        assert!(w.island_fx.as_ref().unwrap().first_submit && w.island_ready());
        assert!(!unsafe { IsWindowVisible(w.hwnd).as_bool() });
    }
    eprintln!("200% hidden player with pending material, no background worker or live source, one cold and two warmup openings.");
    eprintln!(
        "Cold preparation {}us, cold first submit {}us",
        setup[0].as_micros(),
        totals[0].as_micros()
    );
    stats("Warm fresh window preparation", &mut setup[3..], 120);
    stats("Warm fresh window first submit", &mut totals[3..], 120);
}

#[test]
#[ignore = "Release only. Set WINDOCK_ISLAND_CADENCE=1 and WINDOCK_ISLAND_HZ=60, 120 or 144. Synthetic hidden window only."]
fn timed_hidden_music_openings() {
    assert!(
        !cfg!(debug_assertions),
        "Run this timing check with the Release profile"
    );
    assert!(
        std::env::var("WINDOCK_ISLAND_CADENCE").as_deref() == Ok("1"),
        "Set WINDOCK_ISLAND_CADENCE=1"
    );
    let hz = match std::env::var("WINDOCK_ISLAND_HZ").as_deref() {
        Ok("60") => 60,
        Ok("120") => 120,
        Ok("144") => 144,
        _ => panic!("Choose 60, 120 or 144 Hz"),
    };
    let event =
        Wake(unsafe { CreateEventW(None, false, false, None) }.expect("Cannot allocate a timer wait event"));
    let focus = || unsafe { (GetFocus(), GetActiveWindow()) };
    let before = focus();
    let image = sample_artwork();
    let cold_start = Instant::now();
    let mut panel = prepare(&image, cold_start);
    let prepared = cold_start.elapsed();
    let mut cold = expand(&mut panel.0, event.0, hz, Some(cold_start));
    for _ in 0..2 {
        let _ = expand(&mut panel.0, event.0, hz, None);
    }
    let runs = (0..30)
        .map(|_| expand(&mut panel.0, event.0, hz, None))
        .collect::<Vec<_>>();
    let sf = panel.0.surface.as_ref().unwrap();
    let (w, h) = (sf.w, sf.h);
    drop(panel);
    assert!(
        focus() == before,
        "Hidden timing test changed the test thread's focus"
    );

    // Print after sampling to keep console and pipe costs out of the trace.
    if std::env::var("WINDOCK_ISLAND_CADENCE_RAW").as_deref() == Ok("1") {
        println!();
        for (n, run) in runs.iter().enumerate() {
            let id = n + 1;
            println!("{id} island_panel_first_submit {}us", run.first.as_micros());
            for gap in &run.gaps {
                println!("{id} island_panel_submit_gap {}us", gap.as_micros());
            }
        }
    }
    eprintln!(
        "200% main music panel, {w}x{h} px, synthetic plate, hidden HWND. No physical refresh measurement."
    );
    eprintln!("Requested {hz}Hz. One cold run including {}us of preparation, two discarded warmups, 30 timed cached expansions.",prepared.as_micros());
    eprintln!(
        "Cold first nontransparent submit {}us, missed slots {}",
        cold.first.as_micros(),
        cold.missed
    );
    stats("Cold gap", &mut cold.gaps, hz);
    let mut first = runs.iter().map(|r| r.first).collect::<Vec<_>>();
    let mut gaps = runs
        .iter()
        .flat_map(|r| r.gaps.iter().copied())
        .collect::<Vec<_>>();
    stats("Warm first submit", &mut first, hz);
    stats("Warm gap", &mut gaps, hz);
    // Attribute only the measured phases. A long gap can include a skipped
    // slot as well as scheduler lateness or a slow compositor submission.
    let frames: Vec<_> = runs.iter().flat_map(|r| &r.work).collect();
    let mut delayed = Vec::new();
    let mut skipped = 0;
    for run in &runs {
        assert_eq!(run.work.len(), run.gaps.len() + 1);
        for (gap, pair) in run.gaps.iter().zip(run.work.windows(2)) {
            if gap.as_nanos() * u128::from(hz) > 1_500_000_000 {
                skipped += usize::from(pair[1].slot > pair[0].slot + 1);
                delayed.push(&pair[1]);
            }
        }
    }
    eprintln!(
        "Long intervals following one or more skipped slots: {skipped}/{}",
        delayed.len()
    );
    for (name, group) in [("Warm", &frames), ("Long interval", &delayed)] {
        let mut late = group.iter().map(|s| s.late).collect::<Vec<_>>();
        let mut paint = group.iter().map(|s| s.paint).collect::<Vec<_>>();
        let mut submit = group.iter().map(|s| s.submit).collect::<Vec<_>>();
        stats(&format!("{name} timer lateness"), &mut late, hz);
        stats(&format!("{name} composition"), &mut paint, hz);
        stats(&format!("{name} hidden submit"), &mut submit, hz);
    }
    eprintln!(
        "Warm submissions {}. Missed slots {}. Submissions per run {:?}",
        gaps.len() + runs.len(),
        runs.iter().map(|r| r.missed).sum::<u64>(),
        runs.iter().map(|r| r.gaps.len() + 1).collect::<Vec<_>>()
    );
}
