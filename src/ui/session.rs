use eframe::egui;

use crate::app::export::ExportFormat;
use crate::app::results::{CopySelection, MAX_ROWS, Sort};
use crate::app::{Session, SessionStatus};

use super::results::{self, GridFrame};

pub(super) enum Action {
    Cancel,
    Disconnect,
    Reconnect,
    Advance(bool),
    Sort(usize, Sort),
    Copy(usize, CopySelection),
    EditCell(usize, usize),
    DeleteRow(usize),
    UndoDelete(usize),
    Export(usize, Vec<usize>, ExportFormat),
}

pub(super) fn sidebar(ui: &mut egui::Ui, session: &Session, selected: bool) -> bool {
    let (color, label) = match session.status {
        SessionStatus::Connecting => (egui::Color32::YELLOW, "Connecting"),
        SessionStatus::Connected => (egui::Color32::LIGHT_GREEN, "Connected"),
        SessionStatus::Lost(_) => (ui.visuals().error_fg_color, "Connection lost"),
        SessionStatus::Closing => (egui::Color32::GRAY, "Disconnecting"),
    };
    ui.horizontal(|ui| {
        let (dot, response) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
        ui.painter().circle_filled(dot.center(), 3.0, color);
        response.on_hover_text(label);
        ui.selectable_label(selected, &session.profile.name)
            .on_hover_text(label)
            .clicked()
    })
    .inner
}

pub(super) fn panel(
    ui: &mut egui::Ui,
    session: &mut Session,
    tab: uuid::Uuid,
    saved: bool,
    export_pending: bool,
    default_limit: usize,
) -> (Option<Action>, GridFrame) {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.label(&session.profile.name);
        let label = if matches!(session.status, SessionStatus::Lost(_)) {
            "Close"
        } else {
            "Disconnect"
        };
        if ui
            .add_enabled(
                session.status != SessionStatus::Closing,
                egui::Button::new(label),
            )
            .clicked()
        {
            action = Some(Action::Disconnect);
        }
    });
    match &session.status {
        SessionStatus::Connecting => {
            ui.spinner();
            ui.label("Connecting…");
        }
        SessionStatus::Closing => {
            ui.label("Disconnecting…");
        }
        SessionStatus::Lost(error) => {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Connection lost or unavailable. {error}"),
            );
            if saved && ui.button("Reconnect").clicked() {
                action = Some(Action::Reconnect);
            }
        }
        SessionStatus::Connected => {}
    }

    ui.horizontal_wrapped(|ui| {
        ui.label("Row limit");
        let mut limit = session.row_limit.unwrap_or(default_limit);
        if ui
            .add_enabled(
                session.started.is_none(),
                egui::DragValue::new(&mut limit).range(1..=MAX_ROWS),
            )
            .changed()
        {
            session.row_limit = Some(limit);
        }
        if session.row_limit.is_some()
            && ui
                .add_enabled(
                    session.started.is_none(),
                    egui::Button::new("Use default cap"),
                )
                .clicked()
        {
            session.row_limit = None;
        }
        if let Some(started) = session.started {
            let status = if session.review.is_some() {
                "Awaiting confirmation"
            } else if session.paused {
                "Paused"
            } else {
                ui.spinner();
                "Running"
            };
            ui.label(format!(
                "{status} ({:.1} s)",
                started.elapsed().as_secs_f32()
            ));
            if ui.button("Cancel query").clicked() {
                action = Some(Action::Cancel);
            }
        } else if let Some(loading) = &session.inspector {
            ui.spinner();
            ui.label(format!(
                "{} ({:.1} s)",
                if loading.applying {
                    "Applying changes"
                } else {
                    "Inspecting table"
                },
                loading.started.elapsed().as_secs_f32()
            ));
            if ui
                .add_enabled(loading.cancel.is_some(), egui::Button::new("Cancel"))
                .clicked()
            {
                action = Some(Action::Cancel);
            }
        } else if session.browser.loading() {
            ui.spinner();
            ui.label("Loading schema metadata");
            if ui
                .add_enabled(!session.browser.canceling, egui::Button::new("Cancel"))
                .clicked()
            {
                action = Some(Action::Cancel);
            }
        } else if session.output_tab == Some(tab)
            && let Some(elapsed) = session.output.elapsed
        {
            ui.label(format!("Elapsed {:.1} ms", elapsed.as_secs_f64() * 1000.0));
        }
    });
    if session.output_tab == Some(tab) {
        let (grid_action, frame) = results::panel(ui, session, export_pending);
        (action.or(grid_action), frame)
    } else {
        if session.idle() {
            ui.weak("Run a SQL statement to see its results.");
        }
        (action, GridFrame::default())
    }
}
