//! Private tool windows communicate with the island through typed messages.
//! Controls can be paused/closed from the island without moving bitmaps between
//! windows. In-flight work never writes Dock state on a tool thread.
use super::{
    capture, files,
    image::Area,
    media::{self, Movie, Outcome, Trim, CANCELLED, CLOCK},
    record::{self, Control, Options},
    ui::{self, Event, Life, Window},
};
use crate::island::api::wake;
use crate::{i18n::t, shell};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tiny_skia::Pixmap;
use windows::Win32::{
    Graphics::Dwm::DwmFlush,
    System::Ole::{OleInitialize, OleUninitialize},
    UI::{
        Input::KeyboardAndMouse::{EnableWindow, VK_ESCAPE, VK_SPACE},
        WindowsAndMessaging::*,
    },
};

const START_ERROR: &str = "Could not start the selected tool";
const ESC: u16 = VK_ESCAPE.0;
const SPACE: u16 = VK_SPACE.0;

pub(super) enum Request {
    Screenshot,
    Record(Options),
    Pin(Pixmap),
    Review(Movie),
    Break(u32, bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Screenshot,
    Record,
    Pin,
    Review,
    Break,
}

pub(super) enum Notice {
    Message(&'static str),
    Saved(files::Output),
    Recorded(Movie),
    Translate(String, Sender<super::TranslationReply>),
    Return,
    Pin(Pixmap),
    BreakFinished(bool),
    Done,
}

pub(super) struct Port {
    pub life: Arc<Life>,
    pub writes: super::writes::Gate,
    sender: Sender<Notice>,
    host: isize,
}

impl Port {
    pub fn begin_write(&self) -> Outcome<super::writes::Permit> {
        if self.life.stopping.load(Ordering::Acquire) {
            return Err(CANCELLED);
        }
        self.writes.acquire(self.host).ok_or(CANCELLED)
    }

    pub fn send(&self, event: Notice) {
        if self.life.stopping.load(Ordering::Acquire) && !matches!(event, Notice::Done) {
            return;
        }
        if self.sender.send(event).is_ok() {
            wake(self.host);
        }
    }
}

pub(super) struct Task {
    pub kind: Kind,
    pub events: Receiver<Notice>,
    pub recording: Arc<Control>,
    life: Arc<Life>,
    handle: Option<JoinHandle<()>>,
}

impl Task {
    pub fn launch(request: Request, host: isize, writes: super::writes::Gate) -> Outcome<Self> {
        let kind = match request {
            Request::Screenshot => Kind::Screenshot,
            Request::Record(_) => Kind::Record,
            Request::Pin(_) => Kind::Pin,
            Request::Review(_) => Kind::Review,
            Request::Break(..) => Kind::Break,
        };
        let (sender, events) = mpsc::channel();
        let life = Arc::new(Life::default());
        let port = Port {
            host,
            writes,
            life: life.clone(),
            sender,
        };
        let recording = Arc::new(Control::default());
        let rec = recording.clone();
        let thread = thread::Builder::new()
            .name("island-window".into())
            .spawn(move || {
                port.life.start();
                let ole = unsafe { OleInitialize(None) }.is_ok();
                let result = if !port.life.stopping.load(Ordering::Acquire) {
                    match request {
                        Request::Screenshot => capture::screenshot(&port),
                        Request::Record(settings) => recorder(&port, rec, settings),
                        Request::Pin(image) => capture::pin(&port, image),
                        Request::Review(movie) => review(&port, movie),
                        Request::Break(seconds, all) => rest(&port, seconds, all),
                    }
                } else {
                    Ok(())
                };
                if let Err(msg) = result {
                    if msg != CANCELLED {
                        port.send(Notice::Message(msg));
                    }
                }
                if ole {
                    unsafe {
                        OleUninitialize();
                    }
                }
                port.life.done();
                port.send(Notice::Done);
            })
            .map_err(|_| START_ERROR)?;
        Ok(Self {
            kind,
            events,
            recording,
            life,
            handle: Some(thread),
        })
    }

    pub fn close(&self) {
        self.recording.stop.store(true, Ordering::Release);
        self.life.stop();
    }

    pub fn running(&self) -> bool {
        self.handle.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub fn show(&self) {
        self.life.show();
    }

    pub fn cancelled(&self) -> bool {
        self.life.stopping.load(Ordering::Acquire)
    }

    pub fn reap(&mut self) {
        if !self.running() {
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }
}
impl Drop for Task {
    fn drop(&mut self) {
        self.close();
        self.reap();
    }
}

pub(super) fn progress<T, F>(
    life: &Life,
    title: &'static str,
    permit: Option<super::writes::Permit>,
    run: F,
) -> Outcome<T>
where
    T: Send + 'static,
    F: FnOnce(&AtomicBool) -> Outcome<T> + Send + 'static,
{
    let mut win = Window::panel(title, 335, 110, false)?;
    let cancel = win.button(1, "Cancel")?;
    let (tx, rx) = mpsc::channel();
    let flag = Arc::new(AtomicBool::new(false));
    let stop = flag.clone();
    let saving = permit.is_some();
    thread::Builder::new()
        .name("island-export".into())
        .spawn(move || {
            // The worker, not the dialog, owns write completion. A dismissed
            // progress window cannot make an encoder appear complete.
            let _permit = permit;
            let result = run(&stop);
            let _ = tx.send(result);
        })
        .map_err(|_| START_ERROR)?;
    win.timer(100);
    win.show(true);
    loop {
        match win.next(life) {
            Event::Tick => match rx.try_recv() {
                Ok(result) => return result,
                Err(TryRecvError::Disconnected) => return Err(START_ERROR),
                Err(TryRecvError::Empty) => {}
            },
            Event::Resize => {
                win.row(&[cancel], win.px(12), 80);
            }
            Event::Paint => win.draw(|_, _| {}),
            Event::Close if saving && life.stopping.load(Ordering::Acquire) => {
                // An explicit file export was already accepted. Let its
                // worker finish while the host waits on the permit.
                return Err(CANCELLED);
            }
            Event::Key(ESC, _) | Event::Close | Event::Click(1) => {
                flag.store(true, Ordering::Release);
                return Err(CANCELLED);
            }
            _ => {}
        }
    }
}

fn recorder(port: &Port, control: Arc<Control>, opt: Options) -> Outcome<()> {
    let (area, image) = capture::select(&port.life, true)?;
    drop(image);
    let mut bar = Window::panel("Screen recording", 480, 172, false)?;
    let start = bar.button(1, "Start recording")?;
    let stop = bar.button(2, "Cancel")?;
    bar.select(start, true, None);
    let mut note = match (opt.system, opt.mic) {
        (true, true) => "System audio and microphone",
        (true, false) => "System audio only",
        (false, true) => "Microphone only",
        (false, false) => "Video only",
    };
    let mut worker: Option<JoinHandle<Outcome<Movie>>> = None;
    let mut paused = false;
    let mut stopping = false;
    // Prevent this toolbar from being recorded, even for full-screen capture.
    let excluded = unsafe { SetWindowDisplayAffinity(bar.h, WDA_EXCLUDEFROMCAPTURE) }.is_ok();
    bar.show(true);
    loop {
        let ev = bar.next(&port.life);
        match ev {
            Event::Resize => {
                bar.row(&[start, stop], bar.px(74), 120);
            }
            Event::Paint => bar.draw(|dc, c| {
                let header = if worker.is_none() {
                    format!("{} × {} px", area.w, area.h)
                } else {
                    let sec = control.elapsed_ms.load(Ordering::Acquire) / 1000;
                    format!(
                        "{}    {:02}:{:02}:{:02}",
                        t(if paused { "Paused" } else { "Recording" }),
                        sec / 3600,
                        sec / 60 % 60,
                        sec % 60
                    )
                };
                ui::text(
                    dc,
                    Area {
                        y: bar.px(5),
                        h: bar.px(31) as u32,
                        ..c
                    },
                    &header,
                    ui::WHITE,
                    true,
                );
                ui::text(
                    dc,
                    Area {
                        y: bar.px(36),
                        h: bar.px(27) as u32,
                        ..c
                    },
                    t(note),
                    ui::MUTED,
                    true,
                );
            }),
            Event::Click(1) if worker.is_none() => {
                if !excluded {
                    return Err("The recording controls cannot be hidden from capture");
                }
                let Some(path) = files::choose_file(bar.h, true) else {
                    continue;
                };
                let permit = port.begin_write()?;
                let life = port.life.clone();
                let results = port.writes.clone();
                let rec = control.clone();
                bar.label(start, t("Pause"));
                bar.label(stop, t("Stop and save"));
                unsafe {
                    let _ = DwmFlush();
                }
                worker = Some(
                    thread::Builder::new()
                        .name("island-recorder".into())
                        .spawn(move || {
                            let _permit = permit;
                            let movie = record::run(area, path, opt, &rec, &life.stopping)?;
                            results.completed(&movie.path, movie.redirected, Some(&movie));
                            Ok(movie)
                        })
                        .map_err(|_| START_ERROR)?,
                );
                bar.timer(180);
                bar.repaint();
            }
            Event::Click(1) | Event::Key(SPACE, _) if worker.is_some() && !stopping => {
                control.pause.fetch_xor(true, Ordering::AcqRel);
                paused = control.pause.load(Ordering::Acquire);
                bar.label(start, t(if paused { "Resume" } else { "Pause" }));
                bar.repaint();
            }
            Event::Tick => {
                if worker.as_ref().is_some_and(|handle| handle.is_finished()) {
                    break;
                }
                if control.stop.load(Ordering::Acquire) {
                    break;
                }
                let was = paused;
                paused = control.pause.load(Ordering::Acquire);
                if was != paused {
                    bar.label(start, t(if paused { "Resume" } else { "Pause" }));
                }
                bar.repaint();
            }
            Event::Click(2) | Event::Close | Event::Display | Event::Key(ESC, _) => {
                if worker.is_none() {
                    return Err(CANCELLED);
                }
                if matches!(ev, Event::Display) {
                    control.interrupted.store(true, Ordering::Release);
                }
                control.stop.store(true, Ordering::Release);
                if port.life.stopping.load(Ordering::Acquire) {
                    break;
                }
                stopping = true;
                note = "Saving recording…";
                unsafe {
                    let _ = EnableWindow(stop, false);
                    let _ = EnableWindow(start, false);
                }
                bar.repaint();
            }
            _ => {}
        }
    }
    control.stop.store(true, Ordering::Release);
    let result = worker.ok_or(CANCELLED)?.join().map_err(|_| START_ERROR)??;
    port.send(Notice::Recorded(result));
    Ok(())
}

fn preview(port: &Port, clip: &Movie, range: Trim) -> Outcome<()> {
    let width = 760i32
        .min((600.0 * clip.w as f32 / clip.h as f32) as i32)
        .max(230);
    let height = (width as f32 * clip.h as f32 / clip.w as f32).round() as i32 + 40;
    let mut view = Window::panel("Clip preview · Space to pause", width, height, true)?;
    view.show(true);
    let player = media::Preview::open(view.h, &clip.path, range)?;
    loop {
        match view.next(&port.life) {
            Event::Close | Event::Key(ESC, _) => break,
            Event::Paint | Event::Resize => player.refresh(),
            Event::Key(SPACE, _) | Event::Down(_) => player.toggle(),
            _ => {}
        }
    }
    Ok(())
}

fn review(port: &Port, clip: Movie) -> Outcome<()> {
    let mut win = Window::panel("Trim recording", 640, 255, false)?;
    let length = clip.duration as f64 / CLOCK as f64;
    let begin = win.edit(10, "0", false)?;
    let end = win.edit(11, &format!("{length:.3}"), false)?;
    let buttons = [
        win.button(1, "Preview")?,
        win.button(2, "Export clip")?,
        win.button(5, "GIF ≤ 15 s")?,
        win.button(3, "Show file")?,
        win.button(4, "Close")?,
    ];
    win.select(buttons[1], true, None);
    let mut status = if clip.interrupted {
        t(record::INTERRUPTED).to_owned()
    } else {
        format!("{} × {}    ·    {length:.2} s", clip.w, clip.h)
    };
    win.show(true);
    loop {
        match win.next(&port.life) {
            Event::Close | Event::Key(ESC, _) | Event::Click(4) => break,
            Event::Resize => {
                let c = win.client().w as i32;
                for (i, field) in [begin, end].into_iter().enumerate() {
                    win.place(
                        field,
                        win.px(12) + i as i32 * (c / 2),
                        win.px(85),
                        c / 2 - win.px(24),
                        win.px(31),
                    );
                }
                win.row(&buttons, win.px(132), 95);
            }
            Event::Paint => win.draw(|dc, c| {
                let line = |y| Area {
                    y: win.px(y),
                    h: win.px(27) as u32,
                    ..c
                };
                ui::text(dc, line(8), &status, ui::WHITE, true);
                for (i, label) in ["Start (seconds)", "End (seconds)"].iter().enumerate() {
                    ui::text(
                        dc,
                        Area {
                            x: i as i32 * (c.w as i32 / 2) + win.px(12),
                            w: c.w / 2,
                            ..line(51)
                        },
                        t(label),
                        ui::MUTED,
                        false,
                    );
                }
                ui::text(
                    dc,
                    line(170),
                    t("Export creates a new file and keeps the original."),
                    ui::MUTED,
                    true,
                );
            }),
            Event::Click(3) => shell::show_in_explorer(&clip.path.to_string_lossy()),
            Event::Click(action @ (1 | 2 | 5)) => {
                let Some(range) = Trim::parse(&win.value(begin), &win.value(end), clip.duration) else {
                    status = t("Enter a valid time range").to_owned();
                    win.repaint();
                    continue;
                };
                if action == 5 && !media::gif_allowed(range) {
                    status = t(media::GIF_DURATION).to_owned();
                    win.repaint();
                    continue;
                }
                let result = if action == 1 {
                    unsafe {
                        let _ = EnableWindow(win.h, false);
                    }
                    preview(port, &clip, range)
                } else {
                    let path = if action == 5 {
                        files::choose_extension(win.h, "GIF", "gif")
                    } else {
                        files::choose_file(win.h, true)
                    };
                    if let Some(path) = path {
                        unsafe {
                            let _ = EnableWindow(win.h, false);
                        }
                        let original = clip.clone();
                        let target = path.clone();
                        let permit = port.begin_write()?;
                        let results = port.writes.clone();
                        let result = progress(&port.life, "Exporting clip", Some(permit), move |cancel| {
                            let outcome = if action == 5 {
                                media::export_gif(&original, range, &target, cancel)
                            } else {
                                media::export(&original, range, &target, cancel)
                            };
                            if let Ok(saved) = &outcome {
                                results.completed(&saved.path, saved.redirected, None);
                            }
                            outcome
                        });
                        result.map(|output| {
                            status = t(if output.redirected {
                                files::REDIRECTED
                            } else {
                                "Clip exported"
                            })
                            .to_owned();
                            port.send(Notice::Saved(output));
                        })
                    } else {
                        Ok(())
                    }
                };
                unsafe {
                    let _ = EnableWindow(win.h, true);
                    let _ = SetForegroundWindow(win.h);
                }
                if let Err(e) = result {
                    status = t(e).to_owned();
                }
                win.repaint();
            }
            _ => {}
        }
    }
    Ok(())
}

fn rest(port: &Port, seconds: u32, all: bool) -> Outcome<()> {
    let deadline = Instant::now() + Duration::from_secs(seconds as u64);
    let mut left = seconds;
    let mut panels = Vec::new();
    let mut buttons = Vec::new();
    let centres = if all {
        ui::monitor_centres()
    } else {
        vec![ui::cursor()]
    };
    for center in centres {
        let mut window = Window::panel_at("Eye break", 384, 192, false, center)?;
        buttons.push(window.button(1, "End break")?);
        window.show(false);
        panels.push(window);
    }
    panels[0].timer(300);
    loop {
        let (first, others) = panels.split_at_mut(1);
        match first[0].next_group(&port.life, others) {
            Event::Tick => {
                let remaining = deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64()
                    .ceil() as u32;
                if remaining == 0 {
                    port.send(Notice::BreakFinished(true));
                    break;
                }
                if remaining != left {
                    left = remaining;
                    for panel in &panels {
                        panel.repaint();
                    }
                }
            }
            Event::Close | Event::Key(ESC, _) | Event::Click(1) | Event::Display => {
                port.send(Notice::BreakFinished(false));
                break;
            }
            Event::Resize => {
                for (panel, &button) in panels.iter().zip(&buttons) {
                    panel.row(&[button], panel.px(98), 82);
                }
            }
            Event::Paint => {
                for window in &panels {
                    window.draw(|dc, c| {
                        ui::text(
                            dc,
                            Area {
                                y: window.px(14),
                                h: window.px(32) as u32,
                                ..c
                            },
                            t("Relax your eyes and look into the distance."),
                            ui::WHITE,
                            true,
                        );
                        ui::text(
                            dc,
                            Area {
                                y: window.px(54),
                                h: window.px(32) as u32,
                                ..c
                            },
                            &format!("{:02}:{:02}", left / 60, left % 60),
                            ui::MUTED,
                            true,
                        );
                    });
                }
            }
            _ => {}
        }
    }
    Ok(())
}
