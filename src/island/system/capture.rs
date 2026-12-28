//! Frozen virtual-desktop selection, native annotation, pinned images and
//! manual scroll capture. The module only starts through a user action.
use super::{
    files::{choose_file, copy_png_pixels, save_png},
    image::{self, Area, Editor, Point, Tool, COLORS},
    media::{Outcome, CANCELLED},
    ocr,
    scroll::{Failure, Scroll},
    selection,
    tools::{self, Notice, Port},
    ui::{self, Event, Life, Window},
};
use crate::{gfx, i18n::t, shell};
use std::sync::atomic::Ordering;
use tiny_skia::Pixmap;
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{COLORREF, HWND},
        Graphics::{Dwm::DwmFlush, Gdi::*},
        UI::{
            Input::KeyboardAndMouse::{EnableWindow, VK_ESCAPE, VK_RETURN},
            WindowsAndMessaging::*,
        },
    },
};

const FAILED: &str = "Unable to capture this area";
const LIMIT: &str = "Selection exceeds the image size limit";
const COPY_ERROR: &str = "Could not update the clipboard";
const SAVED: &str = "Screenshot saved";
const COPY_OK: &str = "Image copied";
const SAVE_ERROR: &str = "Could not save the screenshot";
const ESC: u16 = VK_ESCAPE.0;
const ENTER: u16 = VK_RETURN.0;

fn desktop() -> Outcome<Area> {
    unsafe {
        let (w, h) = (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        );
        if w <= 0 || h <= 0 || !image::fits(w as u32, h as u32) {
            return Err(LIMIT);
        }
        Ok(Area {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: w as u32,
            h: h as u32,
        })
    }
}

fn capture(r: Area) -> Outcome<Pixmap> {
    if !image::fits(r.w, r.h) {
        return Err(LIMIT);
    }
    unsafe {
        let _ = DwmFlush();
    }
    gfx::capture_screen(r.x, r.y, r.w, r.h).ok_or(FAILED)
}

fn border(dc: HDC, r: Area, thick: i32, ink: COLORREF) {
    unsafe {
        let pen = CreatePen(PS_SOLID, thick, ink);
        if pen.is_invalid() {
            return;
        }
        let old = SelectObject(dc, pen);
        let brush = SelectObject(dc, GetStockObject(HOLLOW_BRUSH));
        let _ = Rectangle(dc, r.x, r.y, r.x + r.w as i32, r.y + r.h as i32);
        SelectObject(dc, brush);
        SelectObject(dc, old);
        let _ = DeleteObject(pen);
    }
}

pub(super) fn select(life: &Life, recording: bool) -> Outcome<(Area, Pixmap)> {
    // The flyout may still be finishing its exit animation after AfterClose.
    std::thread::sleep(std::time::Duration::from_millis(200));
    if life.stopping.load(Ordering::Acquire) {
        return Err(CANCELLED);
    }
    let bounds = desktop()?;
    let image = capture(bounds)?;
    let mut dim = image.clone();
    for p in dim.data_mut().chunks_exact_mut(4) {
        for v in &mut p[..3] {
            *v = (*v as u16 * 5 / 9) as u8;
        }
    }
    let windows = selection::windows(bounds);
    let help = "Click a window or drag · W snap · M magnifier · Enter full screen · Esc cancel";
    let mut win = Window::popup(
        if recording {
            "Select recording area"
        } else {
            "Select screenshot area"
        },
        bounds,
    )?;
    let (work, _) = ui::monitor(ui::cursor());
    let mut drag: Option<(Point, Point)> = None;
    let mut pointer = bounds.relative(ui::cursor()).clamp(bounds.w, bounds.h);
    let mut snap = true;
    let mut magnify = true;
    win.show(true);
    let selected = loop {
        match win.next(life) {
            Event::Close | Event::Display | Event::Right | Event::Key(ESC, _) => return Err(CANCELLED),
            Event::Key(ENTER, _) => return Ok((bounds, image)),
            Event::Key(0x57, false) => {
                snap = !snap;
                win.repaint();
            }
            Event::Key(0x4d, false) => {
                magnify = !magnify;
                win.repaint();
            }
            Event::Down(p) | Event::Double(p) => {
                pointer = p.clamp(bounds.w, bounds.h);
                drag = Some((p, p));
                win.repaint();
            }
            Event::Move(p) => {
                unsafe {
                    let _ = SetCursor(LoadCursorW(None, IDC_CROSS).unwrap_or_default());
                }
                let next = p.clamp(bounds.w, bounds.h);
                if next != pointer {
                    pointer = next;
                    if let Some((_, b)) = &mut drag {
                        *b = pointer;
                    }
                    win.repaint();
                }
            }
            Event::LostCapture => {
                drag = None;
                win.repaint();
            }
            Event::Up(p) => {
                if let Some((a, _)) = drag.take() {
                    let r = Area::between(a.clamp(bounds.w, bounds.h), p.clamp(bounds.w, bounds.h));
                    if r.w >= 3 && r.h >= 3 {
                        break r;
                    }
                    if snap && r.w < 4 && r.h < 4 {
                        if let Some(area) = selection::snap(&windows, a) {
                            break area;
                        }
                    }
                    win.repaint();
                }
            }
            Event::Paint => win.draw(|dc, c| {
                ui::pixels(dc, &dim, c);
                let mut prompt = t(help).to_owned();
                let selected = drag.map(|(a, b)| Area::between(a, b)).or_else(|| {
                    if snap {
                        selection::snap(&windows, pointer)
                    } else {
                        None
                    }
                });
                if let Some(r) = selected {
                    unsafe {
                        let saved = SaveDC(dc);
                        IntersectClipRect(dc, r.x, r.y, r.x + r.w as i32, r.y + r.h as i32);
                        ui::pixels(dc, &image, c);
                        let _ = RestoreDC(dc, saved);
                    }
                    border(dc, r, win.px(2), ui::BLUE);
                    if drag.is_some() {
                        prompt = format!("{} × {} px", r.w, r.h);
                    }
                }
                let w = win
                    .px(if drag.is_none() { 630 } else { 185 })
                    .min(work.w as i32 - 12)
                    .max(1);
                let label = Area {
                    x: work.x - bounds.x + (work.w as i32 - w) / 2,
                    y: work.y - bounds.y + win.px(12),
                    w: w as u32,
                    h: win.px(34) as u32,
                };
                ui::fill(dc, label, ui::BACK);
                ui::text(dc, label, &prompt, ui::WHITE, true);
                if magnify {
                    selection::magnifier(dc, &image, pointer, bounds, win.dpi);
                }
            }),
            _ => {}
        }
    };
    drop(win);
    drop(dim);
    let frame = selected.crop(&image).ok_or(FAILED)?;
    Ok((
        Area {
            x: bounds.x + selected.x,
            y: bounds.y + selected.y,
            ..selected
        },
        frame,
    ))
}

struct Parent(HWND);
impl Parent {
    fn disable(h: HWND) -> Self {
        unsafe {
            let _ = EnableWindow(h, false);
        }
        Self(h)
    }
}
impl Drop for Parent {
    fn drop(&mut self) {
        unsafe {
            let _ = EnableWindow(self.0, true);
            let _ = SetForegroundWindow(self.0);
        }
    }
}

fn annotation(life: &Life, owner: HWND) -> Outcome<Option<String>> {
    let _disabled = Parent::disable(owner);
    let mut view = Window::panel("Text annotation", 468, 153, false)?;
    let field = view.edit(100, "", false)?;
    let actions = [view.button(1, "Insert")?, view.button(3, "Cancel")?];
    view.select(actions[0], true, None);
    view.show(true);
    view.focus(field);
    loop {
        match view.next(life) {
            Event::Click(3) | Event::Close | Event::Key(ESC, _) => return Ok(None),
            Event::Click(1) => {
                let value = view.value(field);
                if !value.trim().is_empty() {
                    return Ok(Some(value));
                }
            }
            Event::Resize => {
                let c = view.client();
                let y = c.h as i32 - view.px(44);
                view.place(
                    field,
                    view.px(12),
                    view.px(12),
                    c.w as i32 - view.px(24),
                    y - view.px(20),
                );
                view.row(&actions, y, 85);
            }
            Event::Paint => view.draw(|_, _| {}),
            _ => {}
        }
    }
}

fn request_translation(win: &mut Window, port: &Port, source: String) -> Option<String> {
    use super::TranslationReply;
    let (sender, receiver) = std::sync::mpsc::channel();
    port.send(Notice::Translate(source, sender));
    unsafe {
        let _ = ShowWindow(win.h, SW_MINIMIZE);
    }
    win.timer(180);
    let response = loop {
        if port.life.stopping.load(Ordering::Acquire) {
            break None;
        }
        match win.next(&port.life) {
            Event::Tick => {
                match receiver.try_recv() {
                    Ok(value) => break Some(value),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => break None,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
                if !unsafe { IsIconic(win.h).as_bool() } {
                    break None;
                }
            }
            Event::Close | Event::Display | Event::Key(ESC, _) => break None,
            _ => {}
        }
    };
    win.timer(0);
    port.send(Notice::Return);
    if port.life.stopping.load(Ordering::Acquire) {
        return None;
    }
    unsafe {
        if matches!(response, None | Some(TranslationReply::Cancel)) {
            // The user switched away. Preserve their new foreground window.
            let _ = SetWindowPos(
                win.h,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(win.h, SW_SHOWNOACTIVATE);
        } else {
            let _ = ShowWindow(win.h, SW_RESTORE);
            let _ = SetForegroundWindow(win.h);
        }
    }
    win.repaint();
    match response {
        Some(TranslationReply::Apply(value)) => Some(value),
        _ => None,
    }
}

fn recognize(win: &mut Window, port: &Port, edit: &mut Editor) -> Outcome<()> {
    let review = {
        let _disabled = Parent::disable(win.h);
        let img = edit.image.clone();
        let lines = tools::progress(&port.life, "Recognizing text", None, move |stop| {
            ocr::read(&img, stop)
        })?;
        super::text_review::review(&port.life, &edit.image, lines)?
    };
    let Some(review) = review else {
        return Err(CANCELLED);
    };
    match review.action {
        1 => {
            let _permit = port.begin_write()?;
            if !shell::copy_text_owned(win.h, &review.value) {
                return Err(COPY_ERROR);
            }
        }
        2 => {
            let translated = request_translation(win, port, review.value).ok_or(CANCELLED)?;
            super::text_review::annotate(edit, &review.boxes, &translated)?;
        }
        3 => super::text_review::annotate(edit, &review.boxes, &review.value)?,
        _ => return Err(CANCELLED),
    }
    Ok(())
}

fn save(win: &Window, img: &Pixmap, port: &Port) -> Outcome<Option<&'static str>> {
    let Some(path) = choose_file(win.h, false) else {
        return Ok(None);
    };
    let _permit = port.begin_write()?;
    let output = save_png(&path, img).ok_or(SAVE_ERROR)?;
    port.writes.completed(&output.path, output.redirected, None);
    let label = if output.redirected {
        super::files::REDIRECTED
    } else {
        SAVED
    };
    port.send(Notice::Saved(output));
    Ok(Some(label))
}

const TOOLS: [(Tool, &str); 7] = [
    (Tool::Box, "Rectangle"),
    (Tool::Ellipse, "Ellipse"),
    (Tool::Arrow, "Arrow"),
    (Tool::Pen, "Pen"),
    (Tool::Text, "Text"),
    (Tool::Mosaic, "Pixelate"),
    (Tool::Blur, "Blur"),
];
const INK: u16 = 10;
const STROKE: u16 = 11;
const UNDO: u16 = 12;
const REDO: u16 = 13;
const MORE: u16 = 14;
const READ: u16 = 15;
const PIN: u16 = 16;
const SAVE: u16 = 17;
const COPY: u16 = 18;
const DONE: u16 = 19;

struct Toolbar {
    draw: Vec<HWND>,
    output: Vec<HWND>,
    body: Area,
}
impl Toolbar {
    fn create(win: &mut Window) -> Outcome<Self> {
        let mut draw = Vec::new();
        for (i, (_, name)) in TOOLS.iter().enumerate() {
            draw.push(win.button(i as u16 + 1, name)?);
        }
        draw.push(win.button(INK, "Color")?);
        draw.push(win.button(STROKE, "Stroke")?);
        let mut output = Vec::new();
        for (id, name) in [
            (UNDO, "Undo"),
            (REDO, "Redo"),
            (MORE, "Scroll capture"),
            (READ, "Read text"),
            (PIN, "Pin"),
            (SAVE, "Save PNG"),
            (COPY, "Copy"),
            (DONE, "Close"),
        ] {
            let button = win.button(id, name)?;
            win.select(button, id == COPY, None);
            output.push(button);
        }
        let mut buttons = Self {
            draw,
            output,
            body: win.client(),
        };
        buttons.layout(win);
        Ok(buttons)
    }
    fn layout(&mut self, win: &Window) {
        let top = win.row(&self.draw, win.px(10), 85);
        let top = win.row(&self.output, top, 96) + win.px(5);
        self.body = Area {
            x: win.px(10),
            y: top,
            w: (win.client().w as i32 - win.px(20)).max(1) as u32,
            h: (win.client().h as i32 - top - win.px(39)).max(1) as u32,
        };
        win.repaint();
    }
    fn active(&self, win: &Window, edit: &Editor) {
        for (i, (tool, _)) in TOOLS.iter().enumerate() {
            win.select(self.draw[i], *tool == edit.tool, None);
        }
        let (r, g, b) = COLORS[edit.color];
        win.select(self.draw[TOOLS.len()], false, Some(ui::rgb(r, g, b)));
        win.label(self.draw[TOOLS.len() + 1], &format!("{} px", edit.thickness));
    }
}

enum Next {
    Close,
    Scroll(Pixmap),
}

fn editor(port: &Port, image: Pixmap, can_scroll: bool) -> Outcome<Next> {
    let mut edit = Editor::new(image);
    let mut win = Window::panel("Edit screenshot", 920, 695, true)?;
    let mut bar = Toolbar::create(&mut win)?;
    edit.thickness = win.px(3).clamp(1, 16) as u32;
    bar.active(&win, &edit);
    let mut status = String::new();
    win.show(true);
    loop {
        let display = bar.body.fit(edit.image.width(), edit.image.height(), 1.);
        let event = win.next(&port.life);
        let action = match event {
            Event::Close | Event::Click(DONE) => return Ok(Next::Close),
            Event::Key(ESC, _) => {
                if edit.draft.take().is_none() {
                    return Ok(Next::Close);
                }
                win.repaint();
                continue;
            }
            Event::Click(id) => id,
            Event::Key(0x53, true) => SAVE,
            Event::Key(0x43, true) => COPY,
            Event::Key(0x5a, true) => UNDO,
            Event::Key(0x59, true) => REDO,
            Event::Paint => {
                win.draw(|dc, c| {
                    let overlay = edit.preview(display);
                    ui::pixels(dc, overlay.as_ref().unwrap_or(&edit.image), display);
                    let hint = if status.is_empty() {
                        format!(
                            "{} × {} px     ·     {}",
                            edit.image.width(),
                            edit.image.height(),
                            t("Drag to draw · Ctrl+Z undo · Ctrl+C copy · Ctrl+S save")
                        )
                    } else {
                        status.clone()
                    };
                    ui::text(
                        dc,
                        Area {
                            x: win.px(12),
                            y: c.h as i32 - win.px(34),
                            w: c.w.saturating_sub(win.px(24) as u32),
                            h: win.px(31) as u32,
                        },
                        &hint,
                        ui::MUTED,
                        true,
                    );
                });
                continue;
            }
            Event::Resize => {
                bar.layout(&win);
                continue;
            }
            Event::Down(p) | Event::Double(p) => {
                if let Some(pixel) = display.pixel(p, &edit.image, false) {
                    status.clear();
                    edit.begin(pixel);
                    if edit.tool == Tool::Text {
                        if let Some(s) = annotation(&port.life, win.h)? {
                            if let Some(mark) = edit.draft.as_mut() {
                                mark.text = s;
                            }
                            edit.apply();
                        } else {
                            edit.draft = None;
                        }
                    }
                    win.repaint();
                }
                continue;
            }
            Event::Move(p) | Event::Up(p) => {
                if let Some(mark) = &mut edit.draft {
                    if let Some(pixel) = display.pixel(p, &edit.image, true) {
                        mark.extend(pixel);
                    }
                    if matches!(event, Event::Up(_)) {
                        edit.apply();
                    }
                    win.repaint();
                }
                continue;
            }
            Event::LostCapture | Event::Right => {
                edit.draft = None;
                win.repaint();
                continue;
            }
            _ => continue,
        };
        status.clear();
        match action {
            1..=7 => edit.tool = TOOLS[action as usize - 1].0,
            INK => edit.color = (edit.color + 1) % COLORS.len(),
            STROKE => {
                edit.thickness = match edit.thickness {
                    0..=2 => 4,
                    3..=4 => 7,
                    5..=7 => 11,
                    8..=11 => 16,
                    _ => 2,
                }
            }
            UNDO => edit.undo(),
            REDO => edit.redo(),
            MORE if !can_scroll => status = t("The scrolling image is already joined").to_owned(),
            MORE if !edit.clean() => status = t("Undo annotations before scrolling").to_owned(),
            MORE => return Ok(Next::Scroll(edit.image)),
            READ => match recognize(&mut win, port, &mut edit) {
                Ok(()) => status = t("Text action completed").to_owned(),
                Err(msg) if msg != CANCELLED => status = t(msg).to_owned(),
                _ => {}
            },
            PIN => {
                port.send(Notice::Pin(edit.image));
                return Ok(Next::Close);
            }
            SAVE => match save(&win, &edit.image, port) {
                Ok(Some(message)) => status = t(message).to_owned(),
                Err(msg) => status = t(msg).to_owned(),
                _ => {}
            },
            COPY => {
                let _permit = port.begin_write()?;
                status = t(if copy_png_pixels(win.h, &edit.image) {
                    COPY_OK
                } else {
                    COPY_ERROR
                })
                .to_owned();
            }
            _ => {}
        }
        bar.active(&win, &edit);
        win.repaint();
    }
}

fn scrolling(
    port: &Port,
    bounds: Area,
    image: Pixmap,
    target: Option<super::auto_scroll::Target>,
) -> Outcome<Pixmap> {
    let mut state = Scroll::new(image);
    let mut win = Window::panel("Scroll down, then add a frame", 606, 180, false)?;
    let buttons = [
        win.button(1, "Add frame")?,
        win.button(5, "Auto scroll")?,
        win.button(2, "Undo")?,
        win.button(3, "Join")?,
        win.button(4, "Cancel")?,
    ];
    win.select(buttons[0], true, None);
    let screen = desktop()?;
    // Keep the stop button on screen and away from the wheel target.
    let middle = Point {
        x: bounds.x + bounds.w as i32 / 2,
        y: bounds.y + bounds.h as i32 / 2,
    };
    let work = ui::monitor(middle).0;
    let panel = win.rect();
    let top = if middle.y > work.y + work.h as i32 / 2 {
        work.y
    } else {
        work.y + work.h.saturating_sub(panel.h) as i32
    };
    win.move_to(Area {
        x: work.x + work.w.saturating_sub(panel.w) as i32 / 2,
        y: top,
        ..panel
    });
    let excluded = unsafe { SetWindowDisplayAffinity(win.h, WDA_EXCLUDEFROMCAPTURE) }.is_ok();
    let mut note = "Scroll the same window by less than a page.";
    let mut auto = super::auto_scroll::Sequence::default();
    win.show(false);
    loop {
        let event = win.next(&port.life);
        let mut stop = None;
        let append = match event {
            Event::Click(5) if auto.active() => {
                stop = Some("Auto scroll stopped");
                false
            }
            Event::Click(5) => {
                if !excluded {
                    note = "Use Add frame when capture exclusion is unavailable";
                } else if target.is_none_or(|v| !v.ready(win.h)) {
                    note = "Keep the original window visible and the selection centre unobstructed.";
                } else {
                    auto.start();
                    note = "Scrolling · click Stop or press Esc";
                    win.label(buttons[1], t("Stop"));
                    win.select(buttons[1], true, None);
                    win.timer(220);
                }
                win.repaint();
                false
            }
            Event::Tick if auto.active() => {
                if screen != desktop()? {
                    return Err("The display layout changed");
                }
                // The only captured window is the one the user selected. If
                // another application comes to the front, leave it untouched.
                if target.is_none_or(|v| !v.ready(win.h)) {
                    stop = Some("Auto scroll interrupted. Review the last frame.");
                    false
                } else if auto.advance() {
                    if auto.steps > 80 || target.is_none_or(|v| !v.scroll(win.h)) {
                        stop = Some("Auto scroll stopped");
                    } else {
                        win.timer(470);
                    }
                    false
                } else {
                    true
                }
            }
            Event::Key(ESC, _) if auto.active() => {
                stop = Some("Auto scroll stopped");
                false
            }
            Event::Click(1) | Event::Key(ENTER, _) if !auto.active() => true,
            Event::Click(2) if !auto.active() => {
                if state.can_undo() {
                    state.undo();
                    note = "Last frame removed";
                }
                win.repaint();
                false
            }
            Event::Click(3) => {
                win.timer(0);
                if let Some(source) = target {
                    source.restore_if_ours(win.h);
                }
                return state.finish().ok_or(FAILED);
            }
            Event::Close | Event::Click(4) | Event::Key(ESC, _) => {
                win.timer(0);
                if let Some(source) = target {
                    source.restore_if_ours(win.h);
                }
                return Err(CANCELLED);
            }
            Event::Display => return Err("The display layout changed"),
            Event::Resize => {
                win.row(&buttons, win.px(78), 90);
                false
            }
            Event::Paint => {
                win.draw(|dc, c| {
                    ui::text(
                        dc,
                        Area {
                            y: win.px(5),
                            h: win.px(31) as u32,
                            ..c
                        },
                        &format!(
                            "{} {}   ·   {} × {} px",
                            state.pages,
                            t("frames"),
                            bounds.w,
                            state.height()
                        ),
                        ui::WHITE,
                        true,
                    );
                    ui::text(
                        dc,
                        Area {
                            y: win.px(36),
                            h: win.px(30) as u32,
                            ..c
                        },
                        t(note),
                        ui::MUTED,
                        true,
                    );
                });
                false
            }
            _ => false,
        };
        if append {
            if screen != desktop()? {
                return Err("The display layout changed");
            }
            if !auto.active() {
                unsafe {
                    let _ = ShowWindow(win.h, SW_HIDE);
                }
            }
            let result = capture(bounds);
            if !auto.active() {
                win.show(false);
            }
            if auto.active() && target.is_none_or(|v| !v.ready(win.h)) {
                stop = Some("Auto scroll interrupted. Review the last frame.");
            } else {
                let message = match result.map(|img| state.append(img)) {
                    Ok(Ok(())) => None,
                    Ok(Err(Failure::NoOverlap)) => Some("No reliable overlap. Scroll back a little."),
                    Ok(Err(Failure::Unchanged)) => Some("This frame has not changed"),
                    Ok(Err(Failure::TooLarge)) => Some("The image has reached its limit. Join it now."),
                    Err(reason) => Some(reason),
                };
                if auto.active() {
                    if message.is_some() {
                        stop = message;
                    } else {
                        win.timer(220);
                    }
                } else {
                    note = message.unwrap_or("Frame added");
                }
            }
            win.repaint();
        }
        if let Some(reason) = stop {
            win.timer(0);
            auto.stop();
            note = reason;
            win.label(buttons[1], t("Auto scroll"));
            win.select(buttons[1], false, None);
            win.repaint();
            if let Some(source) = target {
                source.restore_if_ours(win.h);
            }
        }
    }
}

pub(super) fn screenshot(port: &Port) -> Outcome<()> {
    let (bounds, image) = select(&port.life, false)?;
    let target = super::auto_scroll::Target::find(bounds);
    if let Next::Scroll(first) = editor(port, image, true)? {
        let joined = scrolling(port, bounds, first, target)?;
        let _ = editor(port, joined, false)?;
    }
    Ok(())
}

fn pin_menu(win: &Window) -> u16 {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        for (id, label) in [(1, "Copy"), (2, "Save PNG"), (3, "Actual size"), (4, "Close")] {
            let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(shell::wide(t(label)).as_ptr()));
        }
        let p = ui::cursor();
        let id = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, win.h, None).0;
        let _ = DestroyMenu(menu);
        id as u16
    }
}

pub(super) fn pin(port: &Port, img: Pixmap) -> Outcome<()> {
    let (work, _) = ui::monitor(ui::cursor());
    let mut win = Window::popup("Pinned screenshot", work.fit(img.width(), img.height(), 1.))?;
    win.show(true);
    let mut anchor = None;
    let mut zoom = win.client().w as f64 / img.width() as f64;
    loop {
        let event = win.next(&port.life);
        let command = match event {
            Event::Down(p) => {
                anchor = Some(p);
                continue;
            }
            Event::Up(_) | Event::LostCapture => {
                anchor = None;
                continue;
            }
            Event::Move(_) => {
                if let Some(start) = anchor {
                    let p = ui::cursor();
                    let bounds = win.rect();
                    win.move_to(Area {
                        x: p.x - start.x,
                        y: p.y - start.y,
                        ..bounds
                    });
                }
                continue;
            }
            Event::Wheel(delta) => {
                zoom = (zoom * 1.15f64.powf(delta as f64 / 120.)).clamp(0.025, 6.);
                5
            }
            Event::Key(0x43, true) => 1,
            Event::Key(0x53, true) => 2,
            Event::Right => pin_menu(&win),
            Event::Close | Event::Double(_) | Event::Key(ESC, _) => 4,
            Event::Resize => {
                win.repaint();
                continue;
            }
            Event::Paint => {
                win.draw(|dc, c| ui::pixels(dc, &img, c));
                continue;
            }
            Event::Display => {
                let (work, _) = ui::monitor(ui::cursor());
                win.move_to(work.fit(img.width(), img.height(), zoom));
                continue;
            }
            _ => continue,
        };
        match command {
            1 => {
                let _permit = port.begin_write()?;
                port.send(Notice::Message(if copy_png_pixels(win.h, &img) {
                    COPY_OK
                } else {
                    COPY_ERROR
                }));
            }
            2 => {
                if let Err(msg) = save(&win, &img, port) {
                    port.send(Notice::Message(msg));
                }
            }
            3 | 5 => {
                if command == 3 {
                    zoom = 1.;
                }
                let old = win.rect();
                let (work, _) = ui::monitor(Point {
                    x: old.x + old.w as i32 / 2,
                    y: old.y + old.h as i32 / 2,
                });
                let area = work.fit(img.width(), img.height(), zoom);
                zoom = area.w as f64 / img.width() as f64;
                win.move_to(Area {
                    x: (old.x + (old.w as i32 - area.w as i32) / 2)
                        .clamp(work.x, work.x + (work.w - area.w) as i32),
                    y: (old.y + (old.h as i32 - area.h as i32) / 2)
                        .clamp(work.y, work.y + (work.h - area.h) as i32),
                    ..area
                });
            }
            4 => break,
            _ => {}
        }
    }
    Ok(())
}
