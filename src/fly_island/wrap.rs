//! Measure text once per width/DPI. Only byte ranges survive a frame, never the message itself.
use super::{identity::token, Ui};
use std::{collections::HashMap, ops::Range};

const FONT: f32 = 12.7;

struct Line {
    bytes: Range<usize>,
    y: f32,
}

pub(super) struct Layout {
    lines: Vec<Line>,
    pub height: f32,
    line_h: f32,
    used: bool,
}

impl Layout {
    pub fn visible<'a>(
        &'a self,
        ui: &Ui,
        top: f32,
        text: &'a str,
    ) -> impl Iterator<Item = (f32, &'a str)> + 'a {
        let (a, b) = ui.island_viewport();
        let low = self.lines.partition_point(|line| top + line.y + self.line_h <= a);
        self.lines[low..]
            .iter()
            .take_while(move |line| top + line.y < b)
            .filter_map(move |line| text.get(line.bytes.clone()).map(|s| (top + line.y, s)))
    }

    fn verbatim(ui: &Ui, text: &str, width: f32) -> Self {
        let mut begin = 0;
        let mut lines = Vec::new();
        for line in ui.exact_lines(text, width) {
            let end = begin + line.len();
            lines.push(Line {
                bytes: begin..end,
                y: lines.len() as f32 * 19.,
            });
            begin = end + usize::from(text.as_bytes().get(end) == Some(&b'\n'));
        }
        Self {
            height: lines.len() as f32 * 19.,
            line_h: 19.,
            lines,
            used: true,
        }
    }

    fn normal(ui: &Ui, text: &str, width: f32) -> Self {
        let line_h = ui.line_h(FONT, 400).max(1.);
        let mut lines = Vec::new();
        let mut top = 0.;
        let mut cursor = 0;
        let mut breaks = Vec::new();
        for line in text.split_inclusive('\n').take(160) {
            let plain = line.trim_end_matches(['\r', '\n']);
            let count = plain.char_indices().nth(8192).map_or(plain.len(), |(n, _)| n);
            let plain = &plain[..count];
            if plain.is_empty() {
                top += 8.;
                cursor += line.len();
                continue;
            }
            let mut start = 0;
            top += 3.;
            while start < plain.len() {
                let part = &plain[start..];
                breaks.clear();
                breaks.extend(part.char_indices().take(180).map(|(i, c)| i + c.len_utf8()));
                let len = breaks.partition_point(|&end| ui.text_w(&part[..end], FONT, 400) <= width);
                let mut end = breaks[len.max(1) - 1];
                if end < part.len() {
                    // Break at a nearby word boundary. Chinese text and long URLs use the
                    // furthest fitting character without measuring every prefix.
                    if let Some((space, c)) = part[..end]
                        .char_indices()
                        .rev()
                        .take(18)
                        .find(|(_, c)| c.is_whitespace())
                    {
                        if space > 0 {
                            end = space + c.len_utf8();
                        }
                    }
                }
                lines.push(Line {
                    bytes: cursor + start..cursor + start + end,
                    y: top,
                });
                top += line_h;
                start += end;
            }
            cursor += line.len();
        }
        Self {
            lines,
            height: top + 7.,
            line_h,
            used: true,
        }
    }
}

#[derive(Default)]
pub(super) struct WrapCache {
    entries: HashMap<(u64, u32, u32, bool), Layout>,
}

impl WrapCache {
    pub fn clear(&mut self) {
        self.entries.clear()
    }
    pub fn layout(&mut self, ui: &Ui, text: &str, width: f32, verbatim: bool) -> &Layout {
        let key = (
            token(text),
            width.to_bits(),
            ui.island_scale().to_bits(),
            verbatim,
        );
        let result = self.entries.entry(key).or_insert_with(|| {
            if verbatim {
                Layout::verbatim(ui, text, width)
            } else {
                Layout::normal(ui, text, width)
            }
        });
        result.used = true;
        result
    }
    pub fn finish(&mut self) {
        self.entries.retain(|_, layout| std::mem::take(&mut layout.used));
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}
