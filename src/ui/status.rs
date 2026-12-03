use std::time::Duration;

use eframe::egui::{self, Ui};

use crate::app::{App, SessionStatus};

pub(super) fn bar(ui: &mut Ui, app: &App) {
    let selected = app
        .selected
        .and_then(|id| app.sessions.iter().find(|session| session.profile.id == id));
    ui.horizontal_wrapped(|ui| {
        if let Some(session) = selected {
            super::connection_tag(ui, &session.profile);
            ui.strong(&session.profile.name);
            ui.separator();
            match &session.status {
                SessionStatus::Connected => {
                    ui.label(if session.schema.is_empty() {
                        "No schema"
                    } else {
                        &session.schema
                    });
                    if let Some(version) = &session.version {
                        let label = if session.profile.engine == crate::storage::Engine::MySql
                            && !version.contains("MariaDB")
                        {
                            format!("MySQL {version}")
                        } else {
                            version.clone()
                        };
                        ui.separator();
                        ui.label(label);
                    }
                }
                SessionStatus::Connecting => {
                    ui.label("Connecting…");
                }
                SessionStatus::Closing => {
                    ui.label("Disconnecting…");
                }
                SessionStatus::Lost(error) => {
                    ui.colored_label(ui.visuals().error_fg_color, "Connection lost")
                        .on_hover_text(error);
                }
            }
            if let Some(started) = session.started {
                let state = if session.review.is_some() {
                    "Awaiting confirmation"
                } else if session.paused {
                    "Paused"
                } else {
                    "Running"
                };
                ui.separator();
                ui.label(format!(
                    "{state} · {:.1} s",
                    started.elapsed().as_secs_f32()
                ));
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            } else if let Some(elapsed) = session.output.elapsed {
                let loaded: usize = session.output.sets.iter().map(|set| set.rows.len).sum();
                ui.separator();
                ui.label(format!(
                    "Last query {:.1} ms",
                    elapsed.as_secs_f64() * 1_000.0
                ));
                if !session.output.sets.is_empty() {
                    ui.separator();
                    ui.label(format!("{loaded} rows"));
                }
                if session.output.affected != 0 || session.output.sets.is_empty() {
                    ui.separator();
                    ui.label(format!("{} affected", session.output.affected));
                }
            }
        } else {
            let count = app
                .sessions
                .iter()
                .filter(|session| session.status == SessionStatus::Connected)
                .count();
            if count == 0 {
                ui.label("Disconnected");
            } else {
                ui.label(format!("{count} connected"));
            }
        }
        if app.export_pending {
            ui.separator();
            ui.spinner();
            ui.label("Export in progress");
        }
        if let Some(notice) = &app.export_notice {
            ui.separator();
            let color = if notice.error {
                ui.visuals().error_fg_color
            } else {
                ui.visuals().text_color()
            };
            ui.add(egui::Label::new(egui::RichText::new(&notice.text).color(color)).truncate())
                .on_hover_text(&notice.text);
        }
    });
}
