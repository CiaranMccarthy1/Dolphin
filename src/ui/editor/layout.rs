use std::sync::Arc;

use eframe::egui;
use egui::text::{ByteIndex, LayoutJob, LayoutSection, TextFormat};
use egui::{Color32, FontId, Galley, Ui};

use crate::app::editor::sql::{self, Continuation, Token};

#[derive(Default)]
pub(in crate::ui) struct Layout {
    theme: Option<Theme>,
    full: Option<Arc<Galley>>,
    blocks: Vec<Block>,
}

#[derive(PartialEq)]
struct Theme {
    font: FontId,
    light: bool,
    normal: Color32,
    scale: f32,
}

#[derive(Clone)]
struct Block {
    start: Option<Continuation>,
    end: Option<Continuation>,
    galley: Arc<Galley>,
}

impl Layout {
    pub fn shape(&mut self, ui: &Ui, text: &str) -> Arc<Galley> {
        let theme = Theme {
            font: egui::TextStyle::Monospace.resolve(ui.style()),
            light: !ui.visuals().dark_mode,
            normal: ui.visuals().text_color(),
            scale: ui.ctx().pixels_per_point(),
        };
        if self.theme.as_ref() != Some(&theme) {
            self.full = None;
            self.blocks.clear();
        }
        if let Some(full) = &self.full
            && full.job.text == text
        {
            return full.clone();
        }

        if text.len() <= 32 * 1024 {
            self.blocks.clear();
            let galley = theme.block(ui, text, None).galley;
            self.full = Some(galley.clone());
            self.theme = Some(theme);
            return galley;
        }

        // Match whole blocks at either end so adding a newline doesn't reflow the suffix.
        let previous = std::mem::take(&mut self.blocks);
        let mut middle = text;
        let mut first = 0;
        while let Some(block) = previous.get(first)
            && let Some(rest) = middle
                .strip_prefix(block.galley.job.text.as_str())
                .and_then(|s| s.strip_prefix('\n'))
        {
            middle = rest;
            first += 1;
        }
        let mut last = previous.len();
        while last > first
            && let Some(rest) = middle
                .strip_suffix(previous[last - 1].galley.job.text.as_str())
                .and_then(|s| s.strip_suffix('\n'))
        {
            middle = rest;
            last -= 1;
        }

        let mut next = None;
        self.blocks.extend(previous[..first].iter().cloned());
        if let Some(block) = self.blocks.last() {
            next = block.end;
        }
        for chunk in chunks(middle) {
            let block = theme.block(ui, chunk, next);
            next = block.end;
            self.blocks.push(block);
        }
        for block in &previous[last..] {
            let block = if block.start == next {
                block.clone()
            } else {
                theme.block(ui, &block.galley.job.text, next)
            };
            next = block.end;
            self.blocks.push(block);
        }

        let full = if let [block] = self.blocks.as_slice() {
            block.galley.clone()
        } else {
            let job = Arc::new(LayoutJob::simple(
                text.to_owned(),
                theme.font.clone(),
                theme.normal,
                f32::INFINITY,
            ));
            let galleys: Vec<_> = self.blocks.iter().map(|b| b.galley.clone()).collect();
            Arc::new(Galley::concat(job, &galleys, theme.scale))
        };
        self.theme = Some(theme);
        self.full = Some(full.clone());
        full
    }
}

fn chunks(text: &str) -> impl Iterator<Item = &str> {
    let boundaries = text
        .match_indices('\n')
        .skip(127)
        .step_by(128)
        .map(|(at, _)| at);
    let mut start = 0;
    boundaries
        .chain(std::iter::once(text.len()))
        .map(move |end| {
            let chunk = &text[start..end];
            start = end + 1;
            chunk
        })
}

impl Theme {
    fn block(&self, ui: &Ui, text: &str, start: Option<Continuation>) -> Block {
        let mut job = LayoutJob {
            text: text.to_owned(),
            keep_trailing_whitespace: true,
            ..LayoutJob::default()
        };
        let bytes = text.as_bytes();
        let mut at = 0;
        let mut continuation = start;
        while at < text.len() {
            let (token, mut end, next) = sql::token(bytes, at, continuation);
            continuation = next;
            if matches!(token, Token::Word | Token::Number) {
                while bytes
                    .get(end)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b >= 128)
                {
                    end += 1;
                }
            }
            let color = match token {
                Token::Comment | Token::ExecutableComment => {
                    self.color([77, 116, 88], [132, 168, 139])
                }
                Token::String => self.color([152, 74, 35], [230, 160, 113]),
                Token::Identifier => self.color([117, 70, 125], [204, 160, 213]),
                Token::Number => self.color([32, 112, 115], [130, 195, 199]),
                Token::Word if sql::keyword(&text[at..end]) => {
                    self.color([32, 83, 153], [135, 178, 245])
                }
                _ => self.normal,
            };
            if let Some(section) = job.sections.last_mut()
                && section.format.color == color
            {
                section.byte_range.end = ByteIndex(end);
            } else {
                job.sections.push(LayoutSection {
                    leading_space: 0.0,
                    byte_range: ByteIndex(at)..ByteIndex(end),
                    wrap_indent: 0.0,
                    format: TextFormat::simple(self.font.clone(), color),
                });
            }
            at = end;
        }
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        Block {
            start,
            end: continuation,
            galley,
        }
    }

    fn color(&self, light: [u8; 3], dark: [u8; 3]) -> Color32 {
        let [r, g, b] = if self.light { light } else { dark };
        Color32::from_rgb(r, g, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuses_unchanged_layout_after_line_insertion() {
        let ctx = egui::Context::default();
        let mut layout = Layout::default();
        let text = "SELECT 1234567890 FROM scripts WHERE enabled = true;\n".repeat(700);
        let mut previous = ctx.run_ui(Default::default(), |ui| {
            let galley = layout.shape(ui, &text);
            assert_eq!(galley.rows.len(), 701);
            assert!(!galley.is_empty());
        });
        previous.textures_delta.clear();
        let suffix = layout.blocks.last().unwrap().galley.clone();
        let edited = format!("-- new line\n{text}");
        let mut frame = ctx.run_ui(Default::default(), |ui| {
            let galley = layout.shape(ui, &edited);
            assert_eq!(galley.job.text, edited);
            assert_eq!(galley.rows.len(), 702);
            assert!(Arc::ptr_eq(&suffix, &layout.blocks.last().unwrap().galley));
        });
        frame.textures_delta.clear();
    }
}
