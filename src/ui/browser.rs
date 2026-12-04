use eframe::egui;
use egui::{Button, Id, Ui};

use crate::app::Session;
use crate::app::browser::{Load, Object, ObjectKind, Table, TableColumn};

#[derive(Default)]
pub(super) struct BrowserView {
    filter: String,
}

pub(super) enum Action {
    Load(Load),
    Inspect(Table, bool),
    Diagram(String),
}

enum Row<'a> {
    Schema(&'a str),
    Group(&'a str, ObjectKind),
    Object(&'a str, &'a Object),
    Column(&'a TableColumn),
}

impl BrowserView {
    pub fn show(&mut self, ui: &mut Ui, session: &mut Session, reserve: f32) -> Option<Action> {
        let id = ui.make_persistent_id(("schema-browser", session.profile.id));
        let root = id.with("root");
        let mut open = expanded(ui, root, false);
        let available = session.idle();
        let browser = &mut session.browser;
        let mut action = None;
        ui.horizontal(|ui| {
            if tree_button(ui, "Schemas", open, true).clicked() {
                open = !open;
                set_expanded(ui, root, open);
                if open && available && browser.catalog.is_none() {
                    action = Some(Action::Load(Load::Catalog));
                }
            }
            if open && ui.add_enabled(available, Button::new("Refresh")).clicked() {
                action = Some(Action::Load(Load::Catalog));
            }
        });
        if !open {
            return action;
        }

        ui.add(
            egui::TextEdit::singleline(&mut self.filter).hint_text("Filter schemas and objects"),
        );
        if browser.loading() {
            ui.horizontal(|ui| {
                ui.spinner();
                if ui
                    .add_enabled(!browser.canceling, Button::new("Cancel"))
                    .clicked()
                {
                    browser.cancel();
                }
            });
        }
        if let Some(error) = &browser.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let Some(catalog) = &browser.catalog else {
            if available && browser.error.is_none() && action.is_none() {
                action = Some(Action::Load(Load::Catalog));
            }
            return action;
        };
        if catalog.limited {
            ui.label("Catalog limited to 50,000 entries.");
        }

        let filter = self.filter.trim().to_lowercase();
        let filtering = !filter.is_empty();
        let tree = id.with(filtering);
        let objects = id.with(browser.revision);
        let mut rows = Vec::new();
        for (schema, entries) in &catalog.schemas {
            let schema_matches = matches_filter(schema, &filter);
            let visible = |object: &Object| schema_matches || matches_filter(&object.name, &filter);
            if !schema_matches && !entries.iter().any(visible) {
                continue;
            }

            rows.push(Row::Schema(schema));
            if !expanded(ui, tree.with(schema), filtering) {
                continue;
            }

            for kind in ObjectKind::ALL {
                let mut matching = entries
                    .iter()
                    .filter(|o| o.kind == kind && visible(o))
                    .peekable();
                if matching.peek().is_none() {
                    continue;
                }
                rows.push(Row::Group(schema, kind));
                if !expanded(ui, tree.with((schema, kind)), filtering) {
                    continue;
                }
                for object in matching {
                    rows.push(Row::Object(schema, object));
                    if object.kind.has_columns()
                        && expanded(ui, objects.with((schema, &object.name)), false)
                    {
                        let table = Table {
                            schema: schema.clone(),
                            name: object.name.clone(),
                        };
                        if let Some(columns) = browser.columns.get(&table) {
                            rows.extend(columns.iter().map(Row::Column));
                        }
                    }
                }
            }
        }

        if rows.is_empty() {
            ui.label(if filtering {
                "No matches"
            } else {
                "No visible schemas"
            });
        }
        let height = ui.spacing().interact_size.y;
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt(id.with("rows"))
            .max_height((ui.available_height() - reserve).max(0.0));
        if ui.memory(|mem| mem.data.get_temp::<String>(id)).as_deref() != Some(filter.as_str()) {
            scroll = scroll.vertical_scroll_offset(0.0);
            ui.memory_mut(|mem| mem.data.insert_temp(id, filter));
        }
        scroll.show_rows(ui, height, rows.len(), |ui, range| {
            for row in &rows[range] {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), height),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| match row {
                        Row::Schema(schema) => {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .small_button("ER diagram")
                                        .on_hover_text("Explore foreign keys")
                                        .clicked()
                                    {
                                        action = Some(Action::Diagram((*schema).to_owned()));
                                    }
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            toggle(ui, tree.with(schema), schema, filtering);
                                        },
                                    );
                                },
                            );
                        }
                        Row::Group(schema, kind) => {
                            ui.add_space(12.0);
                            toggle(ui, tree.with((schema, kind)), group_name(*kind), filtering);
                        }
                        Row::Object(schema, object) => {
                            ui.add_space(24.0);
                            let row = objects.with((schema, &object.name));
                            let open = expanded(ui, row, false);
                            let table = Table {
                                schema: (*schema).into(),
                                name: object.name.clone(),
                            };
                            let cached = browser.columns.contains_key(&table);
                            let has_columns = object.kind.has_columns();
                            let label = match object.estimated_rows {
                                Some(rows) => format!("{}  (~{rows})", object.name),
                                None => object.name.clone(),
                            };
                            let response =
                                tree_button(ui, &label, open, has_columns).on_hover_text(&label);
                            if response.double_clicked() && has_columns {
                                action = Some(Action::Inspect(table.clone(), false));
                            } else if response.clicked()
                                && has_columns
                                && (open || cached || available)
                            {
                                set_expanded(ui, row, !open);
                                if !open && !cached {
                                    action = Some(Action::Load(Load::Columns(table.clone())));
                                }
                            }
                            response.context_menu(|ui| {
                                if has_columns && ui.button("Select Rows – Limit 1000").clicked()
                                {
                                    action = Some(Action::Inspect(table.clone(), true));
                                    ui.close();
                                }
                                if ui.button("Copy name").clicked() {
                                    ui.ctx().copy_text(object.name.clone());
                                    ui.close();
                                }
                                if has_columns && ui.button("Inspect").clicked() {
                                    action = Some(Action::Inspect(table, false));
                                    ui.close();
                                }
                            });
                        }
                        Row::Column(column) => {
                            ui.add_space(36.0);
                            for (present, icon, tooltip) in [
                                (column.primary, "PK", "Primary key"),
                                (column.foreign, "FK", "Foreign key"),
                                (column.indexed && !column.primary, "IDX", "Indexed column"),
                            ] {
                                if present {
                                    ui.weak(icon).on_hover_text(tooltip);
                                }
                            }
                            let label = format!("{}  {}", column.name, column.sql_type);
                            ui.add(egui::Label::new(&label).truncate())
                                .on_hover_text(label);
                        }
                    },
                );
            }
        });
        action
    }
}

fn matches_filter(name: &str, filter: &str) -> bool {
    filter.is_empty() || name.to_lowercase().contains(filter)
}

fn group_name(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Table => "Tables",
        ObjectKind::View => "Views",
        ObjectKind::Routine => "Routines",
        ObjectKind::Trigger => "Triggers",
        ObjectKind::Event => "Events",
    }
}

fn expanded(ui: &Ui, id: Id, default: bool) -> bool {
    ui.memory(|mem| mem.data.get_temp(id).unwrap_or(default))
}

fn set_expanded(ui: &Ui, id: Id, open: bool) {
    ui.memory_mut(|mem| mem.data.insert_temp(id, open));
}

fn toggle(ui: &mut Ui, id: Id, name: &str, default: bool) {
    let open = expanded(ui, id, default);
    if tree_button(ui, name, open, true)
        .on_hover_text(name)
        .clicked()
    {
        set_expanded(ui, id, !open);
    }
}

fn tree_button(ui: &mut Ui, label: &str, open: bool, branch: bool) -> egui::Response {
    let prefix = match (branch, open) {
        (true, true) => "- ",
        (true, false) => "+ ",
        (false, _) => "",
    };
    ui.add(
        Button::new(format!("{prefix}{label}"))
            .frame(false)
            .truncate(),
    )
}
