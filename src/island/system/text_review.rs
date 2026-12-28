//! Review editable OCR lines beside their source. Render approved text as
//! a reversible layer; it is never merged into the original pixels on disk.
use super::{
    image::{Area, Editor, Point},
    media::Outcome,
    ocr::Line,
    ui::{self, Event, Life, Window},
};
use crate::{gfx, i18n::t, shell::wide};
use tiny_skia::{IntSize, Pixmap};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::Gdi::*,
    },
};

const TOO_LONG: &str = "Text does not fit. Use fewer lines or edit the text.";
pub(super) struct Selection {
    pub value: String,
    pub boxes: Vec<Area>,
    pub action: u16,
}

struct Draft {
    lines: Vec<Line>,
    selected: Option<usize>,
}
impl Draft {
    fn value(&self) -> String {
        if let Some(i) = self.selected {
            self.lines[i].value.clone()
        } else {
            self.lines
                .iter()
                .map(|l| l.value.as_str())
                .collect::<Vec<_>>()
                .join("\r\n")
        }
    }
    fn boxes(&self) -> Vec<Area> {
        if let Some(i) = self.selected {
            vec![self.lines[i].bounds]
        } else {
            self.lines.iter().map(|l| l.bounds).collect()
        }
    }
    fn select(&mut self, current: &str, slot: Option<usize>) -> bool {
        if slot.is_some_and(|i| i >= self.lines.len()) {
            return false;
        }
        if let Some(i) = self.selected {
            if current.contains(['\r', '\n']) {
                return false;
            }
            self.lines[i].value = current.to_owned();
        } else {
            let values = current
                .split('\n')
                .map(|line| line.trim_end_matches('\r'))
                .collect::<Vec<_>>();
            if values.len() != self.lines.len() {
                return false;
            }
            for (line, value) in self.lines.iter_mut().zip(values) {
                line.value = value.into();
            }
        }
        self.selected = slot;
        true
    }
    fn hit(&self, point: Point) -> Option<usize> {
        self.lines.iter().position(|line| line.bounds.contains(point))
    }
}

/// Give a selected line a small context margin without moving its actual
/// landing coordinates. All reported regions remain in source pixels.
fn context(region: Area, image: &Pixmap) -> Area {
    let pad = (region.h as i32).clamp(10, 80);
    let x = (region.x - pad).max(0);
    let y = (region.y - pad).max(0);
    let right = (region.x + region.w as i32 + pad).min(image.width() as i32);
    let bottom = (region.y + region.h as i32 + pad).min(image.height() as i32);
    Area {
        x,
        y,
        w: (right - x).max(1) as u32,
        h: (bottom - y).max(1) as u32,
    }
}

fn highlight(dc: HDC, picture: Area, view: Area, bounds: Area) {
    let x = |v: i32| view.x + ((v - picture.x) as f32 * view.w as f32 / picture.w as f32).round() as i32;
    let y = |v: i32| view.y + ((v - picture.y) as f32 * view.h as f32 / picture.h as f32).round() as i32;
    let stroke = Area {
        x: x(bounds.x),
        y: y(bounds.y + bounds.h as i32) - 2,
        w: (x(bounds.x + bounds.w as i32) - x(bounds.x)).max(1) as u32,
        h: 2,
    };
    ui::fill(dc, stroke, ui::BLUE);
}

fn layout(win: &Window, field: HWND, nav: &[HWND], actions: &[HWND]) -> Area {
    let client = win.client();
    let pad = win.px(10);
    let preview_h = ((client.h as i32 * 2 / 5).min(client.h as i32 - win.px(200))).max(1);
    let field_y = win.row(nav, preview_h + win.px(42), 70) + win.px(3);
    let action_y = client.h as i32 - win.px(44);
    win.place(
        field,
        pad,
        field_y,
        client.w as i32 - pad * 2,
        action_y - field_y - win.px(6),
    );
    win.row(actions, action_y, 65);
    Area {
        x: pad,
        y: pad,
        w: (client.w as i32 - pad * 2).max(1) as u32,
        h: preview_h as u32,
    }
}

pub(super) fn review(life: &Life, image: &Pixmap, lines: Vec<Line>) -> Outcome<Option<Selection>> {
    if lines.is_empty() {
        return Ok(None);
    }
    let mut draft = Draft {
        lines,
        selected: None,
    };
    let mut win = Window::panel("Recognized text", 710, 576, true)?;
    let field = win.edit(100, &draft.value(), true)?;
    let nav = [
        win.button(10, "Previous line")?,
        win.button(11, "All lines")?,
        win.button(12, "Next line")?,
    ];
    let actions = [
        win.button(1, "Copy text")?,
        win.button(2, "Translate")?,
        win.button(3, "Place on image")?,
        win.button(4, "Cancel")?,
    ];
    let mut pane = layout(&win, field, &nav, &actions);
    let mut warning = false;
    win.select(actions[0], true, None);
    win.select(nav[1], true, None);
    win.show(true);
    win.focus(field);
    loop {
        let event = win.next(life);
        let target = match event {
            Event::Resize => {
                pane = layout(&win, field, &nav, &actions);
                win.repaint();
                continue;
            }
            Event::Paint => {
                win.draw(|dc, _| {
                    let caption = if warning {
                        t("Keep the same line count to switch lines.").to_owned()
                    } else if let Some(i) = draft.selected {
                        let b = draft.lines[i].bounds;
                        format!(
                            "{} {} / {}     ·     x {}, y {}    ·    {} × {} px",
                            t("Line"),
                            i + 1,
                            draft.lines.len(),
                            b.x,
                            b.y,
                            b.w,
                            b.h
                        )
                    } else {
                        format!(
                            "{}  ·  {}",
                            draft.lines.len(),
                            t("Click a line to inspect and edit it")
                        )
                    };
                    ui::text(
                        dc,
                        Area {
                            x: pane.x,
                            y: pane.y + pane.h as i32,
                            w: pane.w,
                            h: win.px(30) as u32,
                        },
                        &caption,
                        if warning { ui::rgb(255, 181, 65) } else { ui::MUTED },
                        true,
                    );
                    if let Some(i) = draft.selected {
                        let bounds = draft.lines[i].bounds;
                        let src = context(bounds, image);
                        let dst = pane.fit(src.w, src.h, 3.);
                        if let Some(crop) = src.crop(image) {
                            ui::pixels(dc, &crop, dst);
                        }
                        highlight(dc, src, dst, bounds);
                    } else {
                        let src = Area {
                            x: 0,
                            y: 0,
                            w: image.width(),
                            h: image.height(),
                        };
                        let dst = pane.fit(src.w, src.h, 1.);
                        ui::pixels(dc, image, dst);
                        for line in draft.lines.iter().take(350) {
                            highlight(dc, src, dst, line.bounds);
                        }
                    }
                });
                continue;
            }
            Event::Close | Event::Click(4) | Event::Key(27, _) => return Ok(None),
            Event::Click(action @ 1..=3) => {
                let value = win.value(field);
                if value.trim().is_empty() {
                    continue;
                }
                return Ok(Some(Selection {
                    value,
                    boxes: draft.boxes(),
                    action,
                }));
            }
            Event::Click(10) => Some(draft.selected.unwrap_or(draft.lines.len()).saturating_sub(1)),
            Event::Click(11) => None,
            Event::Click(12) => Some(draft.selected.map_or(0, |i| (i + 1).min(draft.lines.len() - 1))),
            Event::Down(p) if draft.selected.is_none() => {
                let displayed = pane.fit(image.width(), image.height(), 1.);
                let Some(slot) = displayed.pixel(p, image, false).and_then(|hit| draft.hit(hit)) else {
                    continue;
                };
                Some(slot)
            }
            _ => continue,
        };
        warning = !draft.select(&win.value(field), target);
        if !warning {
            win.label(field, &draft.value());
            win.select(nav[1], target.is_none(), None);
            win.focus(field);
        }
        win.repaint();
    }
}

fn patches<'a>(boxes: &[Area], text: &'a str) -> Vec<(Area, &'a str)> {
    let values = text.lines().collect::<Vec<_>>();
    if values.len() == boxes.len() {
        return boxes.iter().copied().zip(values).collect();
    }
    boxes
        .iter()
        .copied()
        .reduce(Area::union)
        .map(|area| vec![(area, text)])
        .unwrap_or_default()
}

fn raster(bounds: Area, value: &str, image: &Pixmap, single: bool) -> Outcome<(Point, Pixmap)> {
    if value.chars().count() > 16_384 || value.contains('\0') {
        return Err(TOO_LONG);
    }
    let left = (bounds.x - 2).max(0);
    let top = (bounds.y - 2).max(0);
    let width = if single {
        (bounds.w + 12).max(120).min(image.width())
    } else {
        (bounds.w + 4).min(image.width())
    };
    let max_h = if single {
        (bounds.h + 6).max(120).min(image.height())
    } else {
        (bounds.h + 4).min(image.height())
    };
    let start_px = (bounds.h as i32).clamp(10, 38);
    let flags = DT_NOPREFIX | DT_WORDBREAK | DT_EDITCONTROL;
    let mut content: Vec<u16> = value.encode_utf16().collect();
    let measure = gfx::Surface::new(1, 1).ok_or(TOO_LONG)?;
    let mut wanted = None;
    unsafe {
        for px in (8..=start_px).rev() {
            let font = CreateFontW(
                -px,
                0,
                0,
                0,
                500,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                ANTIALIASED_QUALITY.0 as u32,
                0,
                PCWSTR(wide(gfx::ui_face()).as_ptr()),
            );
            if font.is_invalid() {
                continue;
            }
            let old = SelectObject(measure.dc(), font);
            let mut extent = RECT {
                left: 0,
                top: 0,
                right: width as i32 - 4,
                bottom: 0,
            };
            let height = DrawTextW(measure.dc(), &mut content, &mut extent, flags | DT_CALCRECT);
            SelectObject(measure.dc(), old);
            if height > 0 && extent.right + 4 <= width as i32 && height + 4 <= max_h as i32 {
                wanted = Some((font, (height + 4) as u32, (extent.right + 4) as u32));
                break;
            }
            let _ = DeleteObject(font);
        }
    }
    let (font, h, w) = wanted.ok_or(TOO_LONG)?;
    let h = h.max(bounds.h).min(image.height());
    let w = w.max(bounds.w).min(image.width());
    let top = top.min((image.height() - h) as i32);
    let left = left.min((image.width() - w) as i32);
    let rendered = (|| {
        let mut buf = gfx::Surface::new(w, h)?;
        let dc = buf.dc();
        let at = (top as usize * image.width() as usize + left as usize) * 4;
        let bg = &image.data()[at..at + 3];
        let light = bg[2] as u32 * 3 + bg[1] as u32 * 6 + bg[0] as u32 > 1370;
        ui::fill(
            dc,
            Area { x: 0, y: 0, w, h },
            if light { ui::WHITE } else { ui::BACK },
        );
        unsafe {
            let old = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, if light { ui::BACK } else { ui::WHITE });
            let mut target = RECT {
                left: 2,
                top: 2,
                right: w as i32 - 2,
                bottom: h as i32 - 2,
            };
            let n = DrawTextW(dc, &mut content, &mut target, flags);
            SelectObject(dc, old);
            let _ = GdiFlush();
            if n == 0 {
                return None;
            }
        }
        let mut bytes = buf.bytes().to_vec();
        for bgra in bytes.chunks_exact_mut(4) {
            bgra[3] = 255;
        }
        Pixmap::from_vec(bytes, IntSize::from_wh(w, h)?)
    })();
    unsafe {
        let _ = DeleteObject(font);
    }
    Ok((Point { x: left, y: top }, rendered.ok_or(TOO_LONG)?))
}

/// Commit every translated line in one undo step. If a line cannot be fitted,
/// leave the original image untouched.
pub(super) fn annotate(edit: &mut Editor, boxes: &[Area], text: &str) -> Outcome<()> {
    let parts = patches(boxes, text);
    let single = parts.len() == 1;
    let mut labels = Vec::new();
    let mut bytes = 0usize;
    for (bounds, line) in parts {
        if line.trim().is_empty() {
            continue;
        }
        if bounds.w as u64 * bounds.h as u64 > 6 * 1024 * 1024 {
            return Err(TOO_LONG);
        }
        let label = raster(bounds, line.trim(), &edit.image, single)?;
        bytes += label.1.data().len();
        if bytes > 24 * 1024 * 1024 {
            return Err(TOO_LONG);
        }
        labels.push(label);
    }
    if labels.is_empty() {
        return Err(TOO_LONG);
    }
    edit.overlay(labels);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Draft {
        Draft {
            selected: None,
            lines: vec![
                Line {
                    bounds: Area {
                        x: 10,
                        y: 9,
                        w: 80,
                        h: 20,
                    },
                    value: "示例".into(),
                },
                Line {
                    bounds: Area {
                        x: 12,
                        y: 2050,
                        w: 90,
                        h: 20,
                    },
                    value: "Text".into(),
                },
            ],
        }
    }
    #[test]
    fn line_edit_keeps_the_other_line_and_its_original_coordinates() {
        let mut doc = sample();
        assert_eq!(doc.hit(Point { x: 23, y: 2052 }), Some(1));
        assert!(doc.select("例子\r\nText", Some(1)));
        assert_eq!(doc.value(), "Text");
        assert_eq!(doc.boxes()[0].y, 2050);
        assert!(doc.select("Edited", None));
        assert_eq!(doc.value(), "例子\r\nEdited");
        assert!(!doc.select("Joined", Some(0)));
        assert_eq!(doc.value(), "例子\r\nEdited");
    }
    #[test]
    fn grouped_and_per_line_translations_have_deterministic_anchors() {
        let doc = sample();
        let boxes = doc.boxes();
        assert_eq!(patches(&boxes, "First\r\nSecond")[1].0.y, 2050);
        assert_eq!(
            patches(&boxes, "One paragraph")[0].0,
            Area {
                x: 10,
                y: 9,
                w: 92,
                h: 2061
            }
        );
    }
}
