use std::time::Duration;

use eframe::egui::{self, Ui};
use uuid::Uuid;

use crate::app::browser::Table;
use crate::app::inspector::{Inspector, PageRequest, Pane, Request};
use crate::app::{Command, Session, SessionStatus};

use super::{Dolphin, editor::layout::Layout, edits, results, session};

const PANES: [(Pane, &str); 6] = [
    (Pane::Columns, "Columns"),
    (Pane::Indexes, "Indexes"),
    (Pane::ForeignKeys, "Foreign keys"),
    (Pane::Ddl, "DDL"),
    (Pane::Triggers, "Triggers"),
    (Pane::Data, "Data"),
];

impl Dolphin {
    pub(super) fn inspector_tabs(&mut self, ui: &mut Ui) {
        if self.app.inspectors.is_empty() {
            return;
        }
        let mut close = None;
        egui::ScrollArea::horizontal()
            .id_salt("workspace-tabs")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(self.app.active_inspector.is_none(), "SQL editor")
                        .clicked()
                    {
                        self.app.active_inspector = None;
                        self.app.selected = self
                            .app
                            .editor
                            .tabs
                            .iter()
                            .find(|tab| Some(tab.id) == self.app.editor.active)
                            .and_then(|tab| tab.profile);
                    }
                    for tab in &self.app.inspectors {
                        ui.separator();
                        let name = format!("{}.{}", tab.table.schema, tab.table.name);
                        let profile = self
                            .app
                            .profiles
                            .iter()
                            .find(|profile| profile.id == tab.profile);
                        if let Some(profile) = profile {
                            super::connection_tag(ui, profile);
                        }
                        let connection = profile.map_or("", |profile| profile.name.as_str());
                        if ui
                            .selectable_label(self.app.active_inspector == Some(tab.id), &name)
                            .on_hover_text(format!("{connection}\n{name}"))
                            .clicked()
                        {
                            self.app.active_inspector = Some(tab.id);
                            self.app.selected = Some(tab.profile);
                        }
                        if ui
                            .add_enabled(!tab.edits.pending(), egui::Button::new("×").small())
                            .on_hover_text(format!("Close {name}"))
                            .on_disabled_hover_text("Apply or discard staged changes first.")
                            .clicked()
                        {
                            close = Some(tab.id);
                        }
                    }
                });
            });
        if let Some(id) = close {
            self.app.inspectors.retain(|tab| tab.id != id);
            if self.app.active_inspector == Some(id) {
                self.app.active_inspector = None;
            }
        }
        ui.separator();
    }

    pub(super) fn inspector_panel(&mut self, ui: &mut Ui, id: Uuid) {
        let Some(tab) = self.app.inspectors.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        let profile_id = tab.profile;
        let session = self
            .app
            .sessions
            .iter()
            .find(|session| session.profile.id == profile_id);
        let idle = session.is_some_and(Session::idle);
        let profile = self.app.profiles.iter().find(|p| p.id == profile_id);
        let mut reconnect = false;
        if let Some(profile) = profile {
            ui.weak(&profile.name);
        }
        match session.map(|session| &session.status) {
            Some(SessionStatus::Connected) => {}
            Some(SessionStatus::Connecting) => {
                ui.label("Connecting…");
            }
            Some(SessionStatus::Closing) => {
                ui.label("Disconnecting…");
            }
            Some(SessionStatus::Lost(error)) => {
                let shown_below = tab.info_error.as_ref() == Some(error)
                    || (tab.pane == Pane::Data && tab.data_error.as_ref() == Some(error));
                if !shown_below {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                reconnect = profile.is_some() && ui.button("Reconnect").clicked();
            }
            None => {
                ui.label("Connection closed");
                reconnect = profile.is_some() && ui.button("Reconnect").clicked();
            }
        }

        let mut cancel = false;
        let mut request = None;
        ui.horizontal_wrapped(|ui| {
            for (pane, label) in PANES {
                ui.selectable_value(&mut tab.pane, pane, label);
            }
            ui.separator();
            if ui
                .add_enabled(
                    idle && !tab.edits.pending(),
                    egui::Button::new("Refresh structure"),
                )
                .clicked()
            {
                request = Some(Request::Info);
            }
        });
        if let Some(loading) = session.and_then(|session| session.inspector.as_ref()) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "{} ({:.1} s)",
                    if loading.applying {
                        "Applying changes"
                    } else if loading.data {
                        "Loading rows"
                    } else {
                        "Loading structure"
                    },
                    loading.started.elapsed().as_secs_f32()
                ));
                cancel = ui
                    .add_enabled(loading.cancel.is_some(), egui::Button::new("Cancel"))
                    .clicked();
            });
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        } else if session.is_some_and(|session| session.status == SessionStatus::Connected && !idle)
        {
            ui.weak("Waiting for the connection to become available");
        }

        if idle && tab.inspection.is_none() && tab.info_error.is_none() {
            request = Some(Request::Info);
        }
        if let Some(error) = &tab.info_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }

        let mut target = None;
        let mut copy = None;
        ui.push_id(id, |ui| {
            if tab.pane == Pane::Data {
                if let Some(error) = self.app.clipboard_notice {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                let (data, selection, frame) =
                    data_panel(ui, tab, idle && request.is_none(), &mut self.edit_dialog);
                if let Some(data) = data {
                    request = Some(data);
                }
                copy = selection;
                self.grid_frame = frame;
            } else if tab.inspection.is_some() {
                target = structure_panel(ui, tab, &mut self.ddl_layout);
            }
        });

        if reconnect && let Some(profile) = profile.cloned() {
            self.connect_profile(profile);
        }
        if cancel {
            self.app.cancel(profile_id);
        }
        if let Some(request) = request {
            self.app.load_inspector(id, request);
        }
        if let Some(target) = target {
            self.app.open_inspector(profile_id, target, false);
        }
        if let Some(copy) = copy {
            self.app.dispatch(Command::CopyRows(copy));
        }
    }
}

fn data_panel(
    ui: &mut Ui,
    tab: &mut Inspector,
    idle: bool,
    dialog: &mut Option<edits::Dialog>,
) -> (
    Option<Request>,
    Option<crate::app::results::CopyRows>,
    results::GridFrame,
) {
    let mut request = None;
    let mut copy = None;
    let browsing = idle && !tab.edits.pending();
    ui.horizontal_wrapped(|ui| {
        ui.label("Page size");
        ui.add(egui::DragValue::new(&mut tab.size).range(1..=1000));
        ui.label("WHERE");
        let filter = ui.add(
            egui::TextEdit::singleline(&mut tab.filter)
                .desired_width(270.0)
                .hint_text("e.g. id > 10")
                .interactive(browsing),
        );
        if ui
            .add_enabled(browsing, egui::Button::new("Apply filter"))
            .clicked()
            || (browsing
                && filter.lost_focus()
                && ui.input(|input| input.key_pressed(egui::Key::Enter)))
        {
            request = Some(tab.page_request());
        }
    });
    if let Some(error) = &tab.data_error {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }
    if let Some(apply) = edits::toolbar(ui, tab, idle, dialog) {
        return (Some(apply), copy, results::GridFrame::default());
    }
    let Some(page) = &tab.page else {
        if browsing && tab.data_error.is_none() {
            request.get_or_insert_with(|| tab.reload.clone().unwrap_or_else(|| tab.page_request()));
        }
        return (
            request.map(Request::Page),
            copy,
            results::GridFrame::default(),
        );
    };

    let size = page.request.limit;
    let offset = page.request.offset;
    ui.horizontal(|ui| {
        if ui
            .add_enabled(browsing && offset > 0, egui::Button::new("Previous"))
            .clicked()
        {
            request = Some(PageRequest {
                offset: offset.saturating_sub(size),
                ..page.request.clone()
            });
        }
        ui.label(format!("Page {}", offset / size + 1));
        if ui
            .add_enabled(browsing && page.more, egui::Button::new("Next"))
            .clicked()
        {
            request = Some(PageRequest {
                offset: offset.saturating_add(size),
                ..page.request.clone()
            });
        }
        if page.result.rows.len > 0 {
            ui.weak(format!(
                "Rows {}–{}",
                offset + 1,
                offset + page.result.rows.len
            ));
        }
    });
    let (action, frame) = results::grid(
        ui,
        ui.make_persistent_id(page.id),
        0,
        &page.result,
        browsing,
        None,
        tab.inspection.as_ref().map(|info| results::GridEdits {
            info,
            edits: &tab.edits,
            enabled: idle && tab.edit_blocker().is_none(),
        }),
    );
    match action {
        Some(session::Action::Sort(_, sort)) => {
            if let Some(column) = page.result.columns.get(sort.column) {
                request = Some(PageRequest {
                    offset: 0,
                    sort: Some((column.name.clone(), sort.descending)),
                    ..page.request.clone()
                });
            }
        }
        Some(session::Action::Copy(_, selection)) => copy = page.result.copy(selection),
        Some(session::Action::EditCell(row, column)) => {
            *dialog = edits::Dialog::edit_cell(tab, row, column)
        }
        Some(session::Action::DeleteRow(row)) => edits::stage_delete(tab, row),
        Some(session::Action::UndoDelete(row)) => {
            tab.edits.rows.remove(&row);
        }
        _ => {}
    }
    (request.map(Request::Page), copy, frame)
}

fn structure_panel(ui: &mut Ui, tab: &Inspector, layout: &mut Layout) -> Option<Table> {
    let info = tab.inspection.as_ref()?;
    let mut target = None;
    if tab.pane == Pane::Ddl {
        match &info.ddl {
            Ok(ddl) => {
                if ui.button("Copy DDL").clicked() {
                    ui.ctx().copy_text(ddl.clone());
                }
                egui::ScrollArea::both().show(ui, |ui| {
                    let mut text = ddl.as_str();
                    let mut layouter = |ui: &Ui, buffer: &dyn egui::TextBuffer, _: f32| {
                        layout.shape(ui, buffer.as_str())
                    };
                    ui.add(
                        egui::TextEdit::multiline(&mut text)
                            .code_editor()
                            .layouter(&mut layouter),
                    );
                });
            }
            Err(error) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        }
        return None;
    }

    egui::ScrollArea::both()
        .id_salt("table-structure")
        .show(ui, |ui| {
            let (headers, empty): (&[_], _) = match tab.pane {
                Pane::Columns => (
                    &[
                        "Column",
                        "Type",
                        "Nullable",
                        "Default",
                        "Key",
                        "Extra",
                        "Comment",
                        "Expression",
                    ],
                    "No visible columns",
                ),
                Pane::Indexes => (
                    &[
                        "Index", "Unique", "Position", "Column", "Prefix", "Order", "Type",
                    ],
                    "No visible indexes",
                ),
                Pane::ForeignKeys => (
                    &[
                        "Constraint",
                        "Column",
                        "References",
                        "Target column",
                        "On update",
                        "On delete",
                    ],
                    "No visible foreign keys",
                ),
                Pane::Triggers => (&[], "No visible triggers"),
                _ => return,
            };
            let bool_label = |value| if value { "Yes" } else { "No" };
            if tab.pane == Pane::Triggers {
                if info.triggers.is_empty() {
                    ui.label(empty);
                }
                for trigger in &info.triggers {
                    ui.collapsing(
                        format!("{}  {} {}", trigger.name, trigger.timing, trigger.event),
                        |ui| {
                            ui.monospace(&trigger.body);
                        },
                    );
                }
                return;
            }
            let rows = match tab.pane {
                Pane::Columns => info.columns.len(),
                Pane::Indexes => info.indexes.len(),
                Pane::ForeignKeys => info.foreign_keys.len(),
                _ => 0,
            };
            if rows == 0 {
                ui.label(empty);
                return;
            }
            egui::Grid::new(headers[0]).striped(true).show(ui, |ui| {
                for header in headers {
                    ui.strong(*header);
                }
                ui.end_row();
                match tab.pane {
                    Pane::Columns => {
                        for column in &info.columns {
                            labels(
                                ui,
                                [
                                    &column.name,
                                    &column.sql_type,
                                    bool_label(column.nullable),
                                    column.default.as_deref().unwrap_or("—"),
                                    &column.key,
                                    &column.extra,
                                    &column.comment,
                                    &column.generation,
                                ],
                            );
                            ui.end_row();
                        }
                    }
                    Pane::Indexes => {
                        for part in &info.indexes {
                            let prefix =
                                part.prefix.map_or(String::new(), |value| value.to_string());
                            let order = match part.direction.as_deref() {
                                Some("A") => "ASC",
                                Some("D") => "DESC",
                                _ => "",
                            };
                            labels(
                                ui,
                                [
                                    &part.name,
                                    bool_label(part.unique),
                                    &part.position.to_string(),
                                    part.column.as_deref().unwrap_or("Expression (see DDL)"),
                                    &prefix,
                                    order,
                                    &part.kind,
                                ],
                            );
                            ui.end_row();
                        }
                    }
                    Pane::ForeignKeys => {
                        for key in &info.foreign_keys {
                            labels(ui, [&key.name, &key.column]);
                            if ui
                                .link(format!("{}.{}", key.target.schema, key.target.name))
                                .clicked()
                            {
                                target = Some(key.target.clone());
                            }
                            labels(ui, [&key.target_column, &key.on_update, &key.on_delete]);
                            ui.end_row();
                        }
                    }
                    _ => {}
                }
            });
        });
    target
}

fn labels<const N: usize>(ui: &mut Ui, values: [&str; N]) {
    for value in values {
        ui.label(value);
    }
}
