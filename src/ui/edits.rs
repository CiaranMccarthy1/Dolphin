use eframe::egui::{self, Ui};

use crate::app::Notice;
use crate::app::edits::{ColumnInfo, EditPlan, MAX_INPUT, MAX_STAGED, RowChanges, RowEdit};
use crate::app::inspector::{Inspector, Request};
use crate::app::results::{Cell, cell_text};
use crate::storage::Engine;

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputMode {
    Default,
    Value,
    Null,
}

struct Input {
    mode: InputMode,
    text: String,
}

impl Input {
    fn new(cell: Option<&Cell>) -> anyhow::Result<Self> {
        let (mode, text) = match cell {
            None => (InputMode::Default, String::new()),
            Some(Cell::Null) => (InputMode::Null, String::new()),
            Some(value) => (
                InputMode::Value,
                cell_text(value, MAX_INPUT)
                    .map_err(anyhow::Error::msg)?
                    .into_owned(),
            ),
        };
        Ok(Self { mode, text })
    }

    fn show(&mut self, ui: &mut Ui, column: &ColumnInfo, allow_default: bool) {
        ui.horizontal_wrapped(|ui| {
            if allow_default {
                ui.selectable_value(&mut self.mode, InputMode::Default, "Default");
            }
            ui.selectable_value(&mut self.mode, InputMode::Value, "Value");
            if column.nullable {
                ui.selectable_value(&mut self.mode, InputMode::Null, "NULL");
            }
        });
        if self.mode == InputMode::Value {
            ui.add(
                egui::TextEdit::multiline(&mut self.text)
                    .desired_rows(1)
                    .desired_width(420.0)
                    .hint_text(&column.sql_type),
            );
        }
    }

    fn parse(
        &self,
        column: &ColumnInfo,
        engine: Engine,
        original: Option<&Cell>,
    ) -> anyhow::Result<Option<Cell>> {
        match self.mode {
            InputMode::Value => {
                anyhow::ensure!(
                    self.text.len() <= MAX_INPUT,
                    "A staged value can contain up to 64 KiB of input."
                );
                let value = match engine {
                    Engine::MySql => column.parse_value(&self.text)?,
                    Engine::PostgreSql | Engine::Sqlite
                        if matches!(original, Some(Cell::Bytes(_)))
                            || column.sql_type.eq_ignore_ascii_case("blob")
                            || column.sql_type.eq_ignore_ascii_case("bytea") =>
                    {
                        let hex = self.text.trim();
                        let normalized = hex
                            .strip_prefix("0X")
                            .or_else(|| hex.strip_prefix(r"\x"))
                            .unwrap_or(hex);
                        let hex = if normalized.len() == hex.len() {
                            hex.to_owned()
                        } else {
                            format!("0x{normalized}")
                        };
                        let mut binary = column.clone();
                        binary.sql_type = "blob".into();
                        binary.parse_value(&hex)?
                    }
                    Engine::PostgreSql => Cell::Text(self.text.clone()),
                    Engine::Sqlite if matches!(original, Some(Cell::Int(_))) => {
                        Cell::Int(self.text.trim().parse()?)
                    }
                    Engine::Sqlite if matches!(original, Some(Cell::Float(_))) => {
                        let value: f64 = self.text.trim().parse()?;
                        anyhow::ensure!(value.is_finite(), "Enter a finite number.");
                        Cell::Float(value)
                    }
                    Engine::Sqlite => Cell::Text(self.text.clone()),
                };
                Ok(Some(value))
            }
            InputMode::Null => {
                anyhow::ensure!(column.nullable, "This column requires a value.");
                Ok(Some(Cell::Null))
            }
            InputMode::Default => Ok(None),
        }
    }
}

pub(super) struct Dialog {
    body: Body,
    error: Option<String>,
}

enum Body {
    Cell {
        row: usize,
        column: usize,
        input: Input,
    },
    Insert {
        index: Option<usize>,
        inputs: Vec<Input>,
    },
    Preview {
        sql: String,
        plan: Option<EditPlan>,
    },
}

impl Dialog {
    pub fn edit_cell(tab: &mut Inspector, row: usize, column: usize) -> Option<Self> {
        let page = tab.page.as_ref()?;
        let cell = tab
            .edits
            .cell(row, column)
            .unwrap_or(&page.result.rows.get(row)[column]);
        match Input::new(Some(cell)) {
            Ok(input) => Some(Self {
                body: Body::Cell { row, column, input },
                error: None,
            }),
            Err(error) => {
                tab.edits.notice = Some(Notice {
                    text: error.to_string(),
                    error: true,
                });
                None
            }
        }
    }

    fn insert(tab: &mut Inspector, index: Option<usize>) -> Option<Self> {
        let info = tab.inspection.as_ref()?;
        let staged = index.and_then(|index| tab.edits.inserts.get(index));
        let inputs = info
            .columns
            .iter()
            .enumerate()
            .map(|(index, _)| Input::new(staged.and_then(|values| values.get(&index))))
            .collect::<anyhow::Result<Vec<_>>>();
        match inputs {
            Ok(inputs) => Some(Self {
                body: Body::Insert { index, inputs },
                error: None,
            }),
            Err(error) => {
                tab.edits.notice = Some(Notice {
                    text: error.to_string(),
                    error: true,
                });
                None
            }
        }
    }

    fn preview(tab: &mut Inspector) -> Option<Self> {
        match tab.edit_plan().and_then(|plan| Ok((plan.preview()?, plan))) {
            Ok((sql, plan)) => Some(Self {
                body: Body::Preview {
                    sql,
                    plan: Some(plan),
                },
                error: None,
            }),
            Err(error) => {
                tab.edits.notice = Some(Notice {
                    text: error.to_string(),
                    error: true,
                });
                None
            }
        }
    }

    fn show(&mut self, ui: &mut Ui, tab: &mut Inspector, idle: bool) -> (bool, Option<Request>) {
        let Some(info) = &tab.inspection else {
            return (true, None);
        };
        let Some(page) = &tab.page else {
            return (true, None);
        };
        let modal = egui::Modal::new(ui.make_persistent_id("edit-data")).show(ui.ctx(), |ui| {
            let mut staged = false;
            let mut request = None;
            match &mut self.body {
                Body::Cell { row, column, input } => {
                    let meta = &info.columns[*column];
                    ui.heading(format!("Edit {}", meta.name));
                    input.show(ui, meta, false);
                    if ui.button("Stage change").clicked() {
                        let result = input.parse(meta, info.engine_kind, Some(&page.result.rows.get(*row)[*column])).and_then(|value| {
                            if let Some(value) = value {
                                tab.edits.stage_cell(*row, *column, value, &page.result.rows.get(*row)[*column])?;
                            }
                            Ok(())
                        });
                        match result {
                            Ok(()) => staged = true,
                            Err(error) => self.error = Some(error.to_string()),
                        }
                    }
                }
                Body::Insert { index, inputs } => {
                    ui.heading("Insert row");
                    egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                        for (column_index, (meta, input)) in info.columns.iter().zip(inputs.iter_mut()).enumerate() {
                            if !meta.writable() {
                                continue;
                            }
                            ui.push_id(column_index, |ui| {
                                ui.strong(&meta.name);
                                ui.weak(&meta.sql_type);
                                input.show(ui, meta, true);
                                ui.separator();
                            });
                        }
                    });
                    if ui.button("Stage insert").clicked() {
                        let values = inputs.iter().zip(&info.columns).enumerate()
                            .filter(|(_, (_, meta))| meta.writable())
                            .try_fold(RowChanges::new(), |mut values, (i, (input, meta))| {
                                if let Some(value) = input.parse(meta, info.engine_kind, None)? {
                                    values.insert(i, value);
                                }
                                Ok::<_, anyhow::Error>(values)
                            });
                        match values.and_then(|values| tab.edits.stage_insert(*index, values)) {
                            Ok(()) => staged = true,
                            Err(error) => self.error = Some(error.to_string()),
                        }
                    }
                }
                Body::Preview { sql, plan } => {
                    let width = (ui.ctx().content_rect().width() - 32.0).clamp(170.0, 740.0);
                    ui.set_width(width);
                    ui.heading("Review staged SQL");
                    ui.label("The server receives the listed parameters separately. Long values are abbreviated.");
                    egui::ScrollArea::both().max_height(330.0).max_width(740.0).show(ui, |ui| {
                        let mut text = sql.as_str();
                        ui.add(egui::TextEdit::multiline(&mut text).code_editor().desired_width(f32::INFINITY));
                    });
                    if ui.add_enabled(idle, egui::Button::new("Confirm apply")).clicked() {
                        request = plan.take().map(Request::Apply);
                    }
                }
            }
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            (staged || request.is_some() || ui.button("Cancel").clicked(), request)
        });
        let close = modal.should_close();
        (close || modal.inner.0, modal.inner.1)
    }
}

pub(super) fn toolbar(
    ui: &mut Ui,
    tab: &mut Inspector,
    idle: bool,
    dialog: &mut Option<Dialog>,
) -> Option<Request> {
    let blocker = tab.edit_blocker();
    if let Some(reason) = blocker {
        ui.weak(reason);
    }
    let pending = tab.edits.pending();
    let ready = idle && tab.page.is_some() && blocker.is_none();
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(
                ready && tab.edits.len() < MAX_STAGED,
                egui::Button::new("Insert row"),
            )
            .clicked()
        {
            *dialog = Dialog::insert(tab, None);
        }
        if pending {
            ui.label(format!("{} staged rows", tab.edits.len()));
            if ui
                .add_enabled(ready, egui::Button::new("Review & apply"))
                .clicked()
            {
                *dialog = Dialog::preview(tab);
            }
            if ui
                .add_enabled(idle, egui::Button::new("Discard all"))
                .clicked()
            {
                tab.edits.discard();
            }
        }
    });
    let count = tab.edits.inserts.len();
    let mut remove = None;
    if count > 0 {
        egui::ScrollArea::horizontal()
            .id_salt("pending-inserts")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for index in 0..count {
                        if ui
                            .add_enabled(
                                ready,
                                egui::Button::new(
                                    egui::RichText::new(format!("Insert {}", index + 1))
                                        .color(ui.visuals().warn_fg_color),
                                ),
                            )
                            .clicked()
                        {
                            *dialog = Dialog::insert(tab, Some(index));
                        }
                        if ui
                            .add_enabled(ready, egui::Button::new("×"))
                            .on_hover_text("Remove staged insert")
                            .clicked()
                        {
                            remove = Some(index);
                        }
                    }
                });
            });
    }
    if let Some(index) = remove {
        tab.edits.inserts.remove(index);
    }
    if let Some(notice) = &tab.edits.notice {
        super::connections::show_notice(ui, Some(notice));
    }

    if let Some(open) = dialog {
        let (close, request) = open.show(ui, tab, idle);
        if close {
            *dialog = None;
        }
        return request;
    }
    None
}

pub(super) fn stage_delete(tab: &mut Inspector, row: usize) {
    tab.edits.rows.insert(row, RowEdit::Delete);
    tab.edits.notice = None;
}
