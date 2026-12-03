use std::ops::Range;

use eframe::egui::{self, Key, Modifiers, Ui};
use uuid::Uuid;

use crate::app::browser::{Browser, Load};
use crate::app::editor::completion::{self, Context, Suggestion};
use crate::app::editor::{Draft, sql};
use crate::app::library::Snippet;

use crate::storage::Engine;

pub(super) struct Sources<'a> {
    pub engine: Engine,
    pub schema: &'a str,
    pub metadata: Option<&'a Browser>,
    pub snippets: &'a [Snippet],
}

#[derive(Default)]
pub(super) struct Popup {
    open: Option<Open>,
}

struct Open {
    draft: Uuid,
    cursor: usize,
    context: Context,
    items: Vec<Suggestion>,
    selected: usize,
    rect: Option<egui::Rect>,
}

impl Popup {
    pub fn close(&mut self) {
        self.open = None;
    }

    pub fn input(
        &mut self,
        ui: &Ui,
        draft: &mut Draft,
        cursor: usize,
        focused: bool,
    ) -> (bool, Option<Range<usize>>) {
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.draft != draft.id || open.cursor != cursor)
        {
            self.close();
        }
        if !focused {
            return (false, None);
        }
        ui.input_mut(|input| {
            let trigger = input.consume_key(Modifiers::CTRL, Key::Space);
            let Some(open) = &mut self.open else {
                return (trigger, None);
            };
            if input.consume_key(Modifiers::NONE, Key::Escape) {
                self.open = None;
            } else if !open.items.is_empty() {
                if input.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    open.selected = (open.selected + open.items.len() - 1) % open.items.len();
                } else if input.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    open.selected = (open.selected + 1) % open.items.len();
                } else if input.consume_key(Modifiers::NONE, Key::Tab)
                    || input.consume_key(Modifiers::NONE, Key::Enter)
                {
                    let change = replace(draft, open, open.selected);
                    self.open = None;
                    return (false, change);
                }
            }
            (trigger, None)
        })
    }

    pub fn show(
        &mut self,
        ui: &Ui,
        draft: &mut Draft,
        output: &egui::text_edit::TextEditOutput,
        sources: Sources<'_>,
        explicit: bool,
    ) -> (Option<Range<usize>>, Option<Load>) {
        let response = &output.response;
        let caret = output
            .cursor_range
            .or_else(|| output.state.cursor.char_range())
            .unwrap_or_default();
        let cursor = sql::char_byte(&draft.text, caret.primary.index.into());
        let schema = if draft.schema.is_empty() {
            sources.schema
        } else {
            &draft.schema
        };
        if let Some(metadata) = sources.metadata
            && self.open.is_none()
        {
            egui::Response::clone(response).on_hover_ui(|ui| {
                if let Some(pointer) = ui.ctx().pointer_hover_pos() {
                    let hovered = output.galley.cursor_from_pos(pointer - output.galley_pos);
                    let at = sql::char_byte(&draft.text, hovered.index.into());
                    if let Some((name, sql_type)) =
                        completion::column_hint(&draft.text, at, sources.engine, schema, metadata)
                    {
                        ui.strong(name);
                        ui.monospace(sql_type);
                    }
                }
            });
        }
        if !caret.is_empty() {
            self.close();
            return (None, None);
        }
        let mut load = None;
        if explicit || response.changed() {
            self.close();
            if let Some(context) = completion::context(&draft.text, cursor, sources.engine) {
                let found =
                    completion::suggestions(&context, schema, sources.metadata, sources.snippets);
                load = found.load;
                if explicit || context.automatic() {
                    self.open = Some(Open {
                        draft: draft.id,
                        cursor,
                        context,
                        items: found.items,
                        selected: 0,
                        rect: None,
                    });
                }
            }
        }
        let Some(open) = &mut self.open else {
            return (None, load);
        };
        if open.draft != draft.id || open.cursor != cursor {
            self.close();
            return (None, load);
        }
        let found =
            completion::suggestions(&open.context, schema, sources.metadata, sources.snippets);
        if !explicit
            && sources
                .metadata
                .is_some_and(|browser| browser.error.is_some())
        {
            load = None;
        } else {
            load = load.or(found.load);
        }
        if open
            .items
            .iter()
            .map(|item| &item.name)
            .ne(found.items.iter().map(|item| &item.name))
        {
            open.selected = 0;
        }
        open.items = found.items;
        if open.items.is_empty() && load.is_none() {
            self.close();
            return (None, None);
        }
        let hover_popup = open.rect.is_some_and(|rect| {
            ui.ctx()
                .pointer_hover_pos()
                .is_some_and(|pos| rect.contains(pos))
        });
        if !response.has_focus() && !hover_popup {
            self.close();
            return (None, load);
        }
        let cursor_rect = output
            .galley
            .pos_from_cursor(caret.primary)
            .translate(output.galley_pos.to_vec2());
        if !ui.clip_rect().intersects(cursor_rect.expand(2.0)) {
            self.close();
            return (None, load);
        }
        let viewport = ui.ctx().content_rect();
        let width = viewport.width().clamp(100.0, 340.0);
        let height = open.items.len().max(1) as f32 * 23.0 + 14.0;
        let y = if cursor_rect.bottom() + height > viewport.bottom() {
            (cursor_rect.top() - height).max(viewport.top())
        } else {
            cursor_rect.bottom()
        };
        let x = cursor_rect.left().min(viewport.right() - width);
        let area = egui::Area::new(response.id.with("sql-completion"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(x, y))
            .constrain(true)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style())
                    .show(ui, |ui| {
                        ui.set_width((width - 16.0).max(80.0));
                        if open.items.is_empty() {
                            ui.label("Loading SQL metadata…");
                        }
                        let mut accept = None;
                        for (i, item) in open.items.iter().enumerate() {
                            let text = format!("{}   {}", item.name, item.detail);
                            if ui
                                .add(egui::Button::selectable(i == open.selected, text).truncate())
                                .clicked()
                            {
                                accept = Some(i);
                            }
                        }
                        accept
                    })
                    .inner
            });
        if let Some(index) = area.inner {
            let change = replace(draft, open, index);
            self.close();
            return (change, None);
        }
        open.rect = Some(area.response.rect);
        (None, load)
    }
}

fn replace(draft: &mut Draft, open: &Open, index: usize) -> Option<Range<usize>> {
    let item = open.items.get(index)?;
    let range = open.context.replace.clone();
    draft.text.get(range.clone())?;
    draft.text.replace_range(range.clone(), &item.text);
    let at = range.start + item.text.len();
    Some(at..at)
}
