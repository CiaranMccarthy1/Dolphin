use eframe::egui::{self, Ui};

use crate::app::library::MAX_HISTORY;
use crate::app::results::MAX_ROWS;
use crate::app::{App, Command, EditorFont, FONT_SIZES, Preferences, Theme};

const SHORTCUTS: &[(&str, &str)] = &[
    ("Ctrl+,", "Open Settings"),
    ("Ctrl+Enter", "Run the statement at the caret"),
    ("Ctrl+Shift+Enter / F5", "Run the selection or script"),
    ("Ctrl+Space", "Open SQL completion"),
    ("↑ / ↓", "Move through suggestions"),
    ("Tab / Enter", "Accept a suggestion"),
    ("Esc", "Close the suggestion list"),
    ("Ctrl+F", "Find in the editor"),
    ("Ctrl+H", "Find and replace"),
    ("Ctrl+/", "Toggle line comments"),
    ("Shift+Click", "Extend a result row selection"),
];

#[derive(Default)]
pub(super) struct SettingsView {
    pub open: bool,
    about: bool,
    history_limit: Option<usize>,
    applied: Option<Preferences>,
}

impl SettingsView {
    pub fn apply_style(&mut self, ctx: &egui::Context, prefs: Preferences) {
        if self.applied == Some(prefs) {
            return;
        }
        ctx.set_theme(match prefs.theme {
            Theme::System => egui::ThemePreference::System,
            Theme::Light => egui::ThemePreference::Light,
            Theme::Dark => egui::ThemePreference::Dark,
        });
        let family = match prefs.font {
            EditorFont::Monospace => egui::FontFamily::Monospace,
            EditorFont::Proportional => egui::FontFamily::Proportional,
        };
        let font = egui::FontId::new(f32::from(prefs.font_size), family);
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            ctx.style_mut_of(theme, |style| {
                style
                    .text_styles
                    .insert(egui::TextStyle::Monospace, font.clone());
            });
        }
        self.applied = Some(prefs);
        ctx.request_repaint();
    }

    pub fn show(&mut self, ctx: &egui::Context, app: &mut App) {
        if self.open {
            let previous = app.editor.preferences;
            let previous_safety = app.editor.skip_safe_updates;
            let mut about_clicked = false;
            let mut history_apply = None;
            egui::Window::new("Settings")
                .id(egui::Id::unique("dolphin-settings"))
                .open(&mut self.open)
                .default_width(430.0)
                .resizable(false)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height((ctx.content_rect().height() - 115.0).max(125.0))
                        .show(ui, |ui| {
                            ui.heading("Appearance");
                            appearance(ui, &mut app.editor.preferences);
                            ui.separator();
                            ui.heading("Queries");
                            history_apply = queries(ui, app, &mut self.history_limit);
                            ui.separator();
                            ui.collapsing("Keyboard shortcuts", |ui| {
                                egui::Grid::new("keyboard-shortcuts").striped(true).show(
                                    ui,
                                    |ui| {
                                        for (key, action) in SHORTCUTS {
                                            ui.monospace(*key);
                                            ui.label(*action);
                                            ui.end_row();
                                        }
                                    },
                                );
                            });
                            about_clicked = ui.button("About Dolphin").clicked();
                        });
                });
            if app.editor.preferences != previous || app.editor.skip_safe_updates != previous_safety
            {
                app.editor_changed();
                self.apply_style(ctx, app.editor.preferences);
            }
            if let Some(limit) = history_apply {
                app.dispatch(Command::HistoryLimit(limit));
            }
            if about_clicked {
                self.open = false;
                self.about = true;
            }
        }
        if !self.open {
            self.history_limit = None;
        }
        if self.about {
            let response = egui::Modal::new(egui::Id::unique("dolphin-about")).show(ctx, |ui| {
                ui.set_min_width(315.0);
                ui.heading("Dolphin SQL");
                ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
                ui.label("A native MySQL and MariaDB client for Linux.");
                ui.label("MIT license");
                ui.hyperlink_to("Source and issues", env!("CARGO_PKG_REPOSITORY"));
                ui.button("Close").clicked()
            });
            if response.inner || response.should_close() {
                self.about = false;
            }
        }
    }
}

fn appearance(ui: &mut Ui, prefs: &mut Preferences) {
    egui::Grid::new("appearance").show(ui, |ui| {
        ui.label("Theme");
        ui.horizontal(|ui| {
            ui.selectable_value(&mut prefs.theme, Theme::System, "System");
            ui.selectable_value(&mut prefs.theme, Theme::Light, "Light");
            ui.selectable_value(&mut prefs.theme, Theme::Dark, "Dark");
        });
        ui.end_row();
        ui.label("Editor font");
        ui.horizontal(|ui| {
            ui.selectable_value(&mut prefs.font, EditorFont::Monospace, "Monospace");
            ui.selectable_value(&mut prefs.font, EditorFont::Proportional, "Proportional");
        });
        ui.end_row();
        ui.label("Editor font size");
        ui.add(
            egui::DragValue::new(&mut prefs.font_size)
                .range(FONT_SIZES)
                .suffix(" pt"),
        );
        ui.end_row();
    });
}

fn queries(ui: &mut Ui, app: &mut App, history_limit: &mut Option<usize>) -> Option<usize> {
    let mut apply = None;
    egui::Grid::new("query-settings").show(ui, |ui| {
        ui.label("Default row cap").on_hover_text(
            "Initial rows retained for a query. An open connection can override this cap.",
        );
        ui.add(egui::DragValue::new(&mut app.editor.preferences.row_limit).range(1..=MAX_ROWS));
        ui.end_row();
        ui.label("History limit");
        if let Some(history) = &app.history {
            let limit = history_limit.get_or_insert(history.limit);
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(limit).range(1..=MAX_HISTORY));
                if ui
                    .add_enabled(*limit != history.limit, egui::Button::new("Apply limit"))
                    .clicked()
                {
                    apply = Some(*limit);
                }
            });
        } else {
            ui.weak("History unavailable");
        }
        ui.end_row();
    });
    if let Some(error) = &app.history_notice {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }
    let mut safe = !app.editor.skip_safe_updates;
    if ui
        .checkbox(&mut safe, "Confirm UPDATE/DELETE without WHERE")
        .changed()
    {
        app.editor.skip_safe_updates = !safe;
    }
    apply
}
