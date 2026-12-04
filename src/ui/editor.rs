mod completion;
pub(super) mod layout;

use std::any::TypeId;
use std::ops::Range;

use eframe::egui;
use egui::text::{CCursor, CCursorRange, CharIndex};
use egui::{FontId, Key, Modifiers, TextBuffer, TextEdit, Ui};
use uuid::Uuid;

use crate::app::editor::{Draft, Run, edit, sql};
use crate::app::{App, Notice};

use super::{Dolphin, connections::show_notice, session};

#[derive(Default)]
pub(super) struct EditorView {
    search: Option<bool>,
    needle: String,
    replacement: String,
    rename: Option<Uuid>,
    layout: layout::Layout,
    completion: completion::Popup,
}

impl Dolphin {
    pub(super) fn query_review(&mut self, ctx: &egui::Context) {
        let Some(session) = self
            .app
            .sessions
            .iter()
            .find(|session| session.review.is_some())
        else {
            return;
        };
        let Some(review) = &session.review else {
            return;
        };
        let profile = session.profile.id;
        let modal = egui::Modal::new(egui::Id::unique(("confirm-unfiltered-sql", profile))).show(
            ctx,
            |ui| {
                ui.set_width((ctx.content_rect().width() - 32.0).clamp(170.0, 620.0));
                ui.heading("Run without a WHERE clause?");
                ui.label(format!(
                    "{} unfiltered UPDATE or DELETE statements on {}.",
                    review.count, session.profile.name
                ));
                egui::ScrollArea::vertical()
                    .max_height(280.0)
                    .show(ui, |ui| {
                        for statement in &review.statements {
                            ui.monospace(statement);
                        }
                        if review.count > review.statements.len() {
                            ui.label(format!(
                                "{} more unfiltered statements",
                                review.count - review.statements.len()
                            ));
                        }
                    });
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        Some(false)
                    } else if ui.button("Run anyway").clicked() {
                        Some(true)
                    } else {
                        None
                    }
                })
                .inner
            },
        );
        if let Some(approved) = modal
            .inner
            .or_else(|| modal.should_close().then_some(false))
        {
            self.app.answer_review(profile, approved);
        }
    }

    pub(super) fn open_workspace(&mut self, profile: Uuid) {
        self.diagram = None;
        self.welcome = false;
        self.app.active_inspector = None;
        self.app.selected = Some(profile);
        if self.app.editor_loaded {
            let active = self
                .app
                .editor
                .tabs
                .iter()
                .find(|tab| Some(tab.id) == self.app.editor.active && tab.profile == Some(profile))
                .or_else(|| {
                    self.app
                        .editor
                        .tabs
                        .iter()
                        .find(|tab| tab.profile == Some(profile))
                });
            if let Some(tab) = active {
                self.app.select_tab(tab.id);
            } else {
                self.app.new_tab(Some(profile));
            }
        }
    }

    pub(super) fn editor_panel(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        if let Some(error) = self.app.clipboard_notice {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if let Some(error) = &self.app.editor_notice {
            show_notice(
                ui,
                Some(&Notice {
                    text: error.clone(),
                    error: true,
                }),
            );
            if self.app.editor_loaded && ui.button("Retry draft save").clicked() {
                self.app.editor_changed();
            }
        }
        if !self.app.editor_loaded {
            if !self.app.ready {
                ui.spinner();
            }
            return;
        }
        show_notice(ui, self.app.format_notice.as_ref());
        self.editor_view.tabs(ui, &mut self.app);
        let Some(id) = self.app.editor.active else {
            return;
        };
        let Some(index) = self.app.editor.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let safe_updates = self.app.editor.skip_safe_updates;
        let mut skip_safe_updates = safe_updates;
        let tab = &mut self.app.editor.tabs[index];
        let before = tab.profile;
        let mut changed = false;
        let mut connect = None;
        let session = self
            .app
            .sessions
            .iter_mut()
            .find(|s| Some(s.profile.id) == tab.profile);
        let session_ready = session.as_deref().is_some_and(crate::app::Session::idle);
        let name = self.app.profiles.iter().find(|p| Some(p.id) == tab.profile);
        let mut action = None;
        let mut run_button = false;
        let mut all_button = false;
        let mut format = false;
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt(("editor-profile", id))
                .selected_text(name.map_or_else(
                    || {
                        if tab.profile.is_some() {
                            "Missing connection"
                        } else {
                            "Connection"
                        }
                    },
                    |p| &p.name,
                ))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut tab.profile, None, "No connection");
                    for profile in &self.app.profiles {
                        if ui
                            .selectable_value(&mut tab.profile, Some(profile.id), &profile.name)
                            .changed()
                        {
                            tab.schema.clone_from(&profile.schema);
                        }
                    }
                });
            if tab.profile.is_none() && before.is_some() {
                tab.schema.clear();
            }
            if !self.app.profiles.iter().any(|profile| {
                Some(profile.id) == tab.profile && profile.engine == crate::storage::Engine::Sqlite
            }) {
                changed |= ui
                    .add(
                        TextEdit::singleline(&mut tab.schema)
                            .hint_text("Session default schema")
                            .desired_width(140.0),
                    )
                    .on_hover_text("Default schema for queries in this tab")
                    .changed();
            }
            if session.is_none()
                && let Some(profile) = name
                && ui.button("Connect").clicked()
            {
                connect = Some(profile.clone());
            }
            let ready = session_ready && !tab.text.trim().is_empty();
            run_button = ui
                .add_enabled(ready, egui::Button::new("Run statement"))
                .on_hover_text("Ctrl+Enter")
                .clicked();
            all_button = ui
                .add_enabled(ready, egui::Button::new("Run script"))
                .on_hover_text("Ctrl+Shift+Enter or F5")
                .clicked();
            ui.menu_button("SQL tools", |ui| {
                format = ui
                    .add_enabled(
                        !tab.text.trim().is_empty() && self.app.format_pending.is_none(),
                        egui::Button::new("Format SQL"),
                    )
                    .clicked();
                if format {
                    ui.close();
                }
                let mut confirm = !skip_safe_updates;
                if ui
                    .checkbox(&mut confirm, "Confirm UPDATE/DELETE without WHERE")
                    .changed()
                {
                    skip_safe_updates = !confirm;
                }
            });
            if ui.button("Find").on_hover_text("Ctrl+F").clicked() {
                self.editor_view.search = Some(false);
            }
        });
        changed |= tab.profile != before;
        let next_profile = tab.profile;
        let editor_height = if session.is_some() {
            ui.available_height() * 0.43
        } else {
            ui.available_height()
        };
        let (edited, run, metadata) = self.editor_view.edit(
            ui,
            tab,
            editor_height,
            (run_button, all_button),
            self.dialog.is_none(),
            completion::Sources {
                engine: session
                    .as_deref()
                    .map(|session| &session.profile)
                    .or(name)
                    .map_or(crate::storage::Engine::MySql, |profile| profile.engine),
                schema: session.as_deref().map_or_else(
                    || name.map_or("", |profile| profile.schema.as_str()),
                    |session| session.schema.as_str(),
                ),
                metadata: session
                    .as_deref()
                    .filter(|session| session.status == crate::app::SessionStatus::Connected)
                    .map(|session| &session.browser),
                snippets: self.app.snippets.as_deref().unwrap_or_default(),
            },
        );
        changed |= edited;
        if let Some(session) = session {
            ui.separator();
            let (request, frame) = session::panel(
                ui,
                session,
                id,
                name.is_some(),
                self.app.export_pending,
                self.app.editor.preferences.row_limit,
            );
            self.grid_frame = frame;
            action = request.map(|action| (session.profile.id, action));
        }
        if next_profile != before {
            self.app.selected =
                next_profile.filter(|id| self.app.sessions.iter().any(|s| s.profile.id == *id));
        }
        if changed {
            self.app.draft_changed(id);
        }
        if safe_updates != skip_safe_updates {
            self.app.editor.skip_safe_updates = skip_safe_updates;
            self.app.editor_changed();
        }
        if format {
            self.editor_view.completion.close();
            self.app.format_sql(id);
        }
        if let Some(run) = run {
            self.app.execute(id, run);
        } else if let Some(profile) = next_profile
            && let Some(metadata) = metadata
        {
            self.app.load_metadata(profile, metadata);
        }
        if let Some((profile, action)) = action {
            match action {
                session::Action::Cancel => self.app.cancel(profile),
                session::Action::Disconnect => self.app.disconnect(profile),
                session::Action::Advance(drain) => self.app.advance_result(profile, drain),
                session::Action::Sort(set, sort) => self.app.sort_result(profile, set, sort),
                session::Action::EditCell(..)
                | session::Action::DeleteRow(_)
                | session::Action::UndoDelete(_) => {}
                session::Action::Copy(set, selection) => {
                    self.app.copy_rows(profile, set, selection)
                }
                session::Action::Export(set, columns, format) => self.app.export(
                    profile,
                    set,
                    columns,
                    format,
                    rfd::FileDialog::new().set_parent(frame),
                ),
                session::Action::Reconnect => {
                    connect = self.app.profiles.iter().find(|p| p.id == profile).cloned();
                }
            }
        }
        if let Some(profile) = connect {
            self.connect(profile);
        }
    }
}

impl EditorView {
    fn tabs(&mut self, ui: &mut Ui, app: &mut App) {
        let mut select = None;
        let mut close = None;
        ui.horizontal(|ui| {
            if ui.button("+ Tab").clicked() {
                app.new_tab(app.selected);
            }
            if ui
                .add_enabled(
                    !app.editor.closed.is_empty(),
                    egui::Button::new("Reopen tab"),
                )
                .clicked()
            {
                app.reopen_tab();
            }
            if ui
                .add_enabled(app.editor.active.is_some(), egui::Button::new("Rename tab"))
                .clicked()
            {
                self.rename = app.editor.active;
            }
            egui::ScrollArea::horizontal()
                .id_salt("sql-tab-strip")
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for tab in &app.editor.tabs {
                            let title = if app.draft_changes.contains_key(&tab.id) {
                                format!("{} *", tab.title)
                            } else {
                                tab.title.clone()
                            };
                            if let Some(profile) = app
                                .profiles
                                .iter()
                                .find(|profile| Some(profile.id) == tab.profile)
                            {
                                super::connection_tag(ui, profile);
                            }
                            let response =
                                ui.selectable_label(app.editor.active == Some(tab.id), title);
                            if response.clicked() {
                                select = Some(tab.id);
                            }
                            if response.double_clicked() {
                                self.rename = Some(tab.id);
                            }
                            response.context_menu(|ui| {
                                if ui.button("Rename").clicked() {
                                    self.rename = Some(tab.id);
                                    ui.close();
                                }
                                if ui.button("Close tab").clicked() {
                                    close = Some(tab.id);
                                    ui.close();
                                }
                            });
                            if ui
                                .small_button("x")
                                .on_hover_text(format!("Close {}", tab.title))
                                .clicked()
                            {
                                close = Some(tab.id);
                            }
                            ui.separator();
                        }
                    });
                });
        });
        if let Some(tab) = select
            && app.editor.active != Some(tab)
        {
            app.select_tab(tab);
        }
        if let Some(tab) = close {
            app.close_tab(tab);
            if let Some(active) = app.editor.active {
                app.select_tab(active);
            }
        }
        if let Some(id) = self.rename
            && let Some(tab) = app.editor.tabs.iter_mut().find(|tab| tab.id == id)
        {
            let (changed, done) = ui
                .horizontal(|ui| {
                    let input = ui.add(TextEdit::singleline(&mut tab.title).hint_text("Tab name"));
                    let done = ui.button("Done").clicked()
                        || (input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)));
                    (input.changed(), done)
                })
                .inner;
            if changed {
                app.draft_changed(id);
            }
            if done {
                self.rename = None;
            }
        }
        ui.separator();
    }

    fn edit(
        &mut self,
        ui: &mut Ui,
        draft: &mut Draft,
        height: f32,
        buttons: (bool, bool),
        shortcuts: bool,
        sources: completion::Sources<'_>,
    ) -> (bool, Option<Run>, Option<crate::app::browser::Load>) {
        let id = ui.make_persistent_id(("sql", draft.id));
        let ctx = ui.ctx().clone();
        let mut state = egui::text_edit::TextEditState::load(&ctx, id).unwrap_or_default();
        let previous = state.cursor.char_range().unwrap_or_default();
        let sorted = previous.as_sorted_char_range();
        let selection = sql::char_byte(&draft.text, sorted.start.into())
            ..sql::char_byte(&draft.text, sorted.end.into());
        let cursor = sql::char_byte(&draft.text, previous.primary.index.into());
        let (mut run, mut all, mut search_focus, mut comment) =
            (buttons.0, buttons.1, false, false);
        let focused = shortcuts && ctx.memory(|memory| memory.has_focus(id));
        let (complete, completed) = self.completion.input(ui, draft, cursor, focused);
        let mut changed = completed.is_some();
        let mut goto = completed;
        if shortcuts {
            ui.input_mut(|input| {
                all |= input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::Enter)
                    || input.consume_key(Modifiers::NONE, Key::F5);
                run |= input.consume_key(Modifiers::CTRL, Key::Enter);
                if input.consume_key(Modifiers::CTRL, Key::H) {
                    self.search = Some(true);
                    search_focus = true;
                } else if input.consume_key(Modifiers::CTRL, Key::F) {
                    self.search = Some(false);
                    search_focus = true;
                }
                if focused {
                    comment = input.consume_key(Modifiers::CTRL, Key::Slash);
                }
            });
        }
        if let Some(replacing) = self.search {
            let mut find = false;
            let mut replace = false;
            let mut replace_all = false;
            ui.horizontal_wrapped(|ui| {
                let input = ui.add(
                    TextEdit::singleline(&mut self.needle)
                        .hint_text("Find text")
                        .desired_width(135.0),
                );
                if search_focus {
                    input.request_focus();
                }
                find = ui.button("Find next").clicked()
                    || (input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)));
                if replacing {
                    ui.add(
                        TextEdit::singleline(&mut self.replacement)
                            .hint_text("Replace with")
                            .desired_width(135.0),
                    );
                    replace = ui.button("Replace").clicked();
                    replace_all = ui.button("Replace all").clicked();
                } else if ui.button("Replace…").clicked() {
                    self.search = Some(true);
                }
                if ui.button("Close find").clicked() {
                    self.search = None;
                }
            });
            if replace_all && !self.needle.is_empty() && draft.text.contains(&self.needle) {
                draft.text = draft.text.replace(&self.needle, &self.replacement);
                changed = true;
            } else if replace {
                let found = if !selection.is_empty() && draft.text[selection.clone()] == self.needle
                {
                    Some(selection.clone())
                } else {
                    edit::find(&draft.text, &self.needle, cursor)
                };
                if let Some(found) = found {
                    let end = found.start + self.replacement.len();
                    draft.text.replace_range(found.clone(), &self.replacement);
                    goto = Some(found.start..end);
                    changed = true;
                }
            } else if find {
                goto = edit::find(&draft.text, &self.needle, selection.end);
            }
        }
        if comment {
            goto = Some(edit::toggle_comment(&mut draft.text, selection.clone()));
            changed = true;
        }
        if let Some(range) = &goto {
            state
                .cursor
                .set_char_range(Some(cursor_range(&draft.text, range.clone())));
            state.store(&ctx, id);
            ctx.memory_mut(|mem| mem.request_focus(id));
        }

        if !shortcuts || run || all || search_focus || goto.is_some() {
            self.completion.close();
        }
        let mut metadata = None;
        egui::Frame::new()
            .fill(ui.visuals().extreme_bg_color)
            .show(ui, |ui| {
                egui::ScrollArea::both()
                    .id_salt(("editor-scroll", draft.id))
                    .max_height(height.max(85.0))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let mut layout = |ui: &Ui, buffer: &dyn egui::TextBuffer, _: f32| {
                            self.layout.shape(ui, buffer.as_str())
                        };
                        let font = egui::TextStyle::Monospace.resolve(ui.style());
                        let gutter = (font.size * 3.75).round() as i8;
                        let mut output = TextEdit::multiline(&mut SqlBuffer(&mut draft.text))
                            .id(id)
                            .code_editor()
                            .event_filter(egui::EventFilter {
                                tab: true,
                                horizontal_arrows: true,
                                vertical_arrows: true,
                                escape: true,
                            })
                            .frame(egui::Frame::NONE.inner_margin(egui::Margin {
                                left: gutter,
                                right: 6,
                                top: 4,
                                bottom: 4,
                            }))
                            .clip_text(false)
                            .desired_width(f32::INFINITY)
                            .desired_rows(5)
                            .layouter(&mut layout)
                            .show(ui);
                        changed |= output.response.changed();
                        let editor_selection = output
                            .cursor_range
                            .or_else(|| output.state.cursor.char_range())
                            .unwrap_or_default();
                        paint_guides(ui, &output, &draft.text, editor_selection.primary);
                        if shortcuts && !run && !all && !search_focus && goto.is_none() {
                            let (completed, load) =
                                self.completion.show(ui, draft, &output, sources, complete);
                            metadata = load;
                            if let Some(range) = completed {
                                output
                                    .state
                                    .cursor
                                    .set_char_range(Some(cursor_range(&draft.text, range)));
                                output.state.store(&ctx, id);
                                ctx.memory_mut(|mem| mem.request_focus(id));
                                changed = true;
                            }
                        }
                        if let Some(range) = &goto {
                            let caret = cursor_range(&draft.text, range.clone()).primary;
                            ui.scroll_to_rect(
                                output
                                    .galley
                                    .pos_from_cursor(caret)
                                    .translate(output.galley_pos.to_vec2()),
                                None,
                            );
                        }
                    });
            });
        let run = if all {
            let range = previous.as_sorted_char_range();
            let a = sql::char_byte(&draft.text, range.start.into());
            let b = sql::char_byte(&draft.text, range.end.into());
            Some(Run::Selection(if a == b {
                0..draft.text.len()
            } else {
                a..b
            }))
        } else if run {
            Some(Run::Statement(sql::char_byte(
                &draft.text,
                previous.primary.index.into(),
            )))
        } else {
            None
        };
        (changed, run, metadata)
    }
}

fn cursor_range(text: &str, range: Range<usize>) -> CCursorRange {
    CCursorRange::two(
        CCursor::new(text[..range.start].chars().count()),
        CCursor::new(text[..range.end].chars().count()),
    )
}

fn paint_guides(ui: &Ui, output: &egui::text_edit::TextEditOutput, text: &str, cursor: CCursor) {
    let galley = &output.galley;
    let origin = output.galley_pos.to_vec2();
    let clip = ui.clip_rect();
    let top = galley
        .rows
        .partition_point(|row| row.rect().bottom() + origin.y < clip.top());
    let bottom = galley
        .rows
        .partition_point(|row| row.rect().top() + origin.y <= clip.bottom());
    let font: FontId = egui::TextStyle::Monospace.resolve(ui.style());
    let caret = galley.pos_from_cursor(cursor).translate(origin);
    let painter = ui.painter();
    painter.rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(output.galley_pos.x - font.size * 3.2, caret.top()),
            egui::pos2(clip.right(), caret.bottom()),
        ),
        0.0,
        ui.visuals().selection.bg_fill.gamma_multiply(0.14),
    );
    for (index, row) in galley.rows[top..bottom.max(top)].iter().enumerate() {
        painter.text(
            egui::pos2(output.galley_pos.x - 9.0, row.pos.y + origin.y),
            egui::Align2::RIGHT_TOP,
            (top + index + 1).to_string(),
            font.clone(),
            ui.visuals().weak_text_color(),
        );
    }
    if let Some((open, close)) = sql::bracket_pair(text, sql::char_byte(text, cursor.index.into()))
    {
        for at in [open, close] {
            let c = text[..at].chars().count();
            let a = galley.pos_from_cursor(CCursor::new(c)).translate(origin);
            let b = galley
                .pos_from_cursor(CCursor::new(c + 1))
                .translate(origin);
            painter.rect_stroke(
                egui::Rect::from_min_max(a.min, egui::pos2(b.left(), a.bottom())),
                1.0,
                (1.0, ui.visuals().selection.stroke.color),
                egui::StrokeKind::Inside,
            );
        }
    }
}

struct SqlBuffer<'a>(&'a mut String);

impl TextBuffer for SqlBuffer<'_> {
    fn is_mutable(&self) -> bool {
        true
    }

    fn as_str(&self) -> &str {
        self.0.as_str()
    }

    fn insert_text(&mut self, text: &str, index: CharIndex) -> usize {
        if text == "\n" {
            let at = self.0.byte_index_from_char_index(index).into();
            let text = format!("\n{}", edit::indentation(self.0, at));
            self.0.insert_text(&text, index)
        } else {
            self.0.insert_text(text, index)
        }
    }

    fn delete_char_range(&mut self, range: Range<CharIndex>) {
        self.0.delete_char_range(range);
    }

    fn replace_with(&mut self, text: &str) {
        self.0.replace_with(text);
    }

    fn type_id(&self) -> TypeId {
        TypeId::of::<SqlBuffer<'static>>()
    }
}
