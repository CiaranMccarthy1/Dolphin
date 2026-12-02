use eframe::egui;

use crate::app::{Cell, Session, SessionStatus};

use super::connections::show_notice;

pub(super) enum Action {
    Run,
    Cancel,
    Disconnect,
    Reconnect,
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

pub(super) fn panel(ui: &mut egui::Ui, session: &mut Session, saved: bool) -> Option<Action> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.heading(&session.profile.name);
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

    ui.separator();
    ui.heading("SQL debug panel");
    ui.add(
        egui::TextEdit::multiline(&mut session.sql)
            .code_editor()
            .desired_rows(3)
            .desired_width(f32::INFINITY),
    );
    ui.horizontal_wrapped(|ui| {
        let ready = session.status == SessionStatus::Connected
            && session.started.is_none()
            && !session.browser.loading();
        if ui
            .add_enabled(
                ready && !session.sql.trim().is_empty(),
                egui::Button::new("Run"),
            )
            .clicked()
        {
            action = Some(Action::Run);
        }
        ui.label("Row limit");
        ui.add_enabled(
            session.started.is_none(),
            egui::DragValue::new(&mut session.row_limit).range(1..=1_000_000),
        );
        if let Some(started) = session.started {
            ui.spinner();
            ui.label(format!(
                "Running ({:.1} s)",
                started.elapsed().as_secs_f32()
            ));
            if ui.button("Cancel query").clicked() {
                action = Some(Action::Cancel);
            }
        } else if let Some(elapsed) = session.output.elapsed {
            ui.label(format!("Elapsed {:.1} ms", elapsed.as_secs_f64() * 1000.0));
        }
    });
    show_notice(ui, session.output.notice.as_ref());

    if let Some(limit) = session.output.limit {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!("Limited to {limit} rows"),
        );
    }
    if session.output.affected > 0 {
        ui.label(format!("Rows affected: {}", session.output.affected));
    }
    if session.output.warnings > 0 {
        ui.label(format!("Warnings: {}", session.output.warnings));
    }
    if !session.output.columns.is_empty() {
        let count = session.output.rows.len();
        ui.label(format!("Latest result · {count} rows"));
        egui::ScrollArea::both().show(ui, |ui| {
            let columns = session
                .output
                .columns
                .iter()
                .take(12)
                .map(|column| clip(&column.name))
                .collect::<Vec<_>>()
                .join(" | ");
            ui.strong(columns);
            for row in session.output.rows.iter().take(24) {
                ui.monospace(
                    row.iter()
                        .take(12)
                        .map(cell)
                        .collect::<Vec<_>>()
                        .join(" | "),
                );
            }
            if count > 24 || session.output.columns.len() > 12 {
                ui.label("Preview shows up to 24 rows and 12 columns");
            }
        });
    }
    action
}

fn cell(cell: &Cell) -> String {
    match cell {
        Cell::Null => "NULL".into(),
        Cell::Int(value) => value.to_string(),
        Cell::UInt(value) => value.to_string(),
        Cell::Float(value) => value.to_string(),
        Cell::Bytes(bytes) => format!("[{} bytes]", bytes.len()),
        Cell::Decimal(text)
        | Cell::Text(text)
        | Cell::Date(text)
        | Cell::DateTime(text)
        | Cell::Time(text)
        | Cell::Json(text) => clip(text),
    }
}

fn clip(text: &str) -> String {
    if let Some((end, _)) = text.char_indices().nth(80) {
        format!("{}…", &text[..end])
    } else {
        text.into()
    }
}
