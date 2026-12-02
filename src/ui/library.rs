use eframe::egui;
use egui::{Button, ScrollArea, TextEdit, Ui};
use uuid::Uuid;

use crate::app::library::{MAX_HISTORY, Outcome, Snippet, SnippetChange};
use crate::app::{App, Command};

#[derive(Clone, Copy)]
pub(super) enum Page {
    History,
    Snippets,
}

#[derive(Default)]
pub(super) struct LibraryView {
    page: Option<Page>,
    history_filter: String,
    history_limit: Option<usize>,
    history_cache: Option<(String, Option<Uuid>, usize)>,
    history_matches: Vec<usize>,
    snippet_filter: String,
    editing: Option<Snippet>,
    snippet_action: bool,
}

impl LibraryView {
    pub fn open(&mut self, page: Page) {
        self.page = Some(page);
        self.history_limit = None;
    }

    pub fn show(&mut self, ctx: &egui::Context, app: &mut App) -> bool {
        let Some(page) = self.page else { return false };
        let title = match page {
            Page::History => "Query history",
            Page::Snippets => "Saved snippets",
        };
        let mut open = true;
        let mut opened_editor = false;
        egui::Window::new(title)
            .open(&mut open)
            .default_width(620.0)
            .show(ctx, |ui| {
                opened_editor = match page {
                    Page::History => self.history(ui, app),
                    Page::Snippets => self.snippets(ui, app),
                };
            });
        if !open || opened_editor {
            self.page = None;
        }
        opened_editor
    }

    fn history(&mut self, ui: &mut Ui, app: &mut App) -> bool {
        if let Some(error) = &app.history_notice {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let Some(history) = &app.history else {
            return false;
        };
        let limit = self.history_limit.get_or_insert(history.limit);
        let mut apply = false;
        ui.horizontal_wrapped(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.history_filter)
                    .hint_text("Search SQL, connection, or error"),
            );
            ui.label("History limit");
            ui.add(egui::DragValue::new(limit).range(1..=MAX_HISTORY));
            apply = ui
                .add_enabled(*limit != history.limit, Button::new("Apply limit"))
                .clicked();
        });
        let needle = self.history_filter.trim().to_lowercase();
        let key = (
            needle,
            history.entries.first().map(|entry| entry.id),
            history.entries.len(),
        );
        if self.history_cache.as_ref() != Some(&key) {
            let needle = &key.0;
            self.history_matches = history
                .entries
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| {
                    let (status, error) = history_status(&entry.outcome);
                    (needle.is_empty()
                        || entry.connection.to_lowercase().contains(needle)
                        || entry.schema.to_lowercase().contains(needle)
                        || status.to_lowercase().contains(needle)
                        || entry
                            .sql
                            .as_ref()
                            .is_some_and(|sql| sql.to_lowercase().contains(needle))
                        || error.is_some_and(|error| error.to_lowercase().contains(needle)))
                    .then_some(index)
                })
                .collect();
            self.history_cache = Some(key);
        }
        let mut opened = None;
        if self.history_matches.is_empty() {
            ui.label(if self.history_filter.trim().is_empty() {
                "No queries recorded"
            } else {
                "No matching queries"
            });
        }
        ScrollArea::vertical().max_height(380.0).show_rows(
            ui,
            64.0,
            self.history_matches.len(),
            |ui, range| {
                for &index in &self.history_matches[range] {
                    let entry = &history.entries[index];
                    let (status, error) = history_status(&entry.outcome);
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), 64.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(
                                        app.editor_loaded && entry.sql.is_some(),
                                        Button::new("Open in editor"),
                                    )
                                    .clicked()
                                {
                                    opened = Some(entry.clone());
                                }
                                ui.strong(&entry.connection);
                                ui.label(format!(
                                    "{}  ·  {} ms  ·  {} rows  ·  {status}",
                                    entry.timestamp, entry.elapsed_ms, entry.rows
                                ));
                            });
                            if let Some(sql) = &entry.sql {
                                let display: String = sql
                                    .trim()
                                    .chars()
                                    .take(180)
                                    .map(|c| if c.is_control() { ' ' } else { c })
                                    .collect();
                                ui.add(
                                    egui::Label::new(egui::RichText::new(display).monospace())
                                        .truncate(),
                                );
                            } else {
                                ui.weak("SQL exceeded the history size limit.");
                            }
                            if let Some(error) = error {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(error)
                                            .color(ui.visuals().error_fg_color),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(error);
                            }
                        },
                    );
                }
            },
        );
        if apply {
            app.dispatch(Command::HistoryLimit(*limit));
        }
        if let Some(entry) = opened {
            app.open_history(&entry);
            return true;
        }
        false
    }

    fn snippets(&mut self, ui: &mut Ui, app: &mut App) -> bool {
        if let Some(error) = &app.snippet_notice {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let Some(snippets) = &app.snippets else {
            return false;
        };
        if self.snippet_action && !app.snippet_pending {
            self.snippet_action = false;
            if app.snippet_notice.is_none() {
                self.editing = None;
            }
        }
        let busy = app.snippet_pending;
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut self.snippet_filter).hint_text("Search snippets"));
            if ui.add_enabled(!busy, Button::new("New snippet")).clicked() {
                let sql = app
                    .editor
                    .tabs
                    .iter()
                    .find(|tab| Some(tab.id) == app.editor.active)
                    .map_or_else(String::new, |tab| tab.text.clone());
                self.editing = Some(Snippet {
                    id: Uuid::new_v4(),
                    name: String::new(),
                    folder: String::new(),
                    sql,
                });
            }
        });
        if let Some(editing) = &mut self.editing {
            let exists = snippets.iter().any(|snippet| snippet.id == editing.id);
            let mut save = false;
            let mut delete = false;
            let mut cancel = false;
            ui.add_enabled_ui(!busy, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut editing.name)
                            .hint_text("Snippet name")
                            .desired_width(140.0),
                    );
                    ui.add(
                        TextEdit::singleline(&mut editing.folder)
                            .hint_text("Folder (optional)")
                            .desired_width(130.0),
                    );
                    save = ui
                        .add_enabled(
                            !editing.name.trim().is_empty() && !editing.sql.trim().is_empty(),
                            Button::new("Save snippet"),
                        )
                        .clicked();
                    cancel = ui.button("Cancel").clicked();
                    delete = exists && ui.button("Delete snippet").clicked();
                });
                ScrollArea::both()
                    .id_salt("snippet-edit")
                    .max_height(250.0)
                    .show(ui, |ui| {
                        ui.add(
                            TextEdit::multiline(&mut editing.sql)
                                .hint_text("SQL")
                                .code_editor()
                                .desired_rows(5)
                                .desired_width(f32::INFINITY),
                        );
                    });
            });
            if busy {
                ui.spinner();
            }
            if save {
                app.change_snippet(SnippetChange::Save(editing.clone()));
                self.snippet_action = true;
            } else if delete {
                app.change_snippet(SnippetChange::Delete(editing.id));
                self.snippet_action = true;
            }
            if cancel {
                self.editing = None;
            }
            return false;
        }
        let needle = self.snippet_filter.trim().to_lowercase();
        let mut filtered: Vec<_> = snippets
            .iter()
            .filter(|snippet| {
                needle.is_empty()
                    || snippet.name.to_lowercase().contains(&needle)
                    || snippet.folder.to_lowercase().contains(&needle)
                    || snippet.sql.to_lowercase().contains(&needle)
            })
            .collect();
        filtered.sort_by(|a, b| (&a.folder, &a.name).cmp(&(&b.folder, &b.name)));
        let mut opened = None;
        ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
            let mut folder = None;
            for snippet in &filtered {
                if folder != Some(snippet.folder.as_str()) {
                    ui.separator();
                    folder = Some(snippet.folder.as_str());
                    ui.strong(if snippet.folder.is_empty() {
                        "Unfiled"
                    } else {
                        &snippet.folder
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label(&snippet.name);
                    if ui
                        .add_enabled(app.editor_loaded, Button::new("Open in editor"))
                        .clicked()
                    {
                        opened = Some((*snippet).clone());
                    }
                    if ui.button("Edit").clicked() {
                        self.editing = Some((*snippet).clone());
                    }
                });
            }
            if filtered.is_empty() {
                ui.label(if needle.is_empty() {
                    "No saved snippets"
                } else {
                    "No matching snippets"
                });
            }
        });
        if let Some(snippet) = opened {
            app.open_snippet(&snippet);
            return true;
        }
        false
    }
}

fn history_status(outcome: &Outcome) -> (&'static str, Option<&str>) {
    match outcome {
        Outcome::Success => ("Success", None),
        Outcome::Error(error) => ("Error", Some(error)),
        Outcome::Canceled(error) => ("Canceled", Some(error)),
    }
}
