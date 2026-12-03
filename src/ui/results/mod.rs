mod format;

use std::ops::RangeInclusive;

use eframe::egui;
use egui::{Align, Button, Id, Label, RichText, Sense, Ui};
use egui_extras::{Column, TableBuilder};

use crate::app::Session;
use crate::app::edits::{Edits, MAX_STAGED, RowEdit};
use crate::app::export::ExportFormat;
use crate::app::inspector::Inspection;
use crate::app::results::{Cell, CopySelection, MAX_ROWS, ResultSet, Sort};

use super::connections::show_notice;
use super::session::Action;

#[derive(Clone, Default)]
struct GridState {
    columns: Vec<usize>,
    widths: Vec<f32>,
    revision: usize,
    restore_offset: Option<f32>,
    selected: Option<(usize, usize)>,
    detail: Option<(usize, usize)>,
    sort: Option<Sort>,
    export_table: String,
}

#[derive(Clone, Copy)]
struct ColumnDrag {
    grid: Id,
    index: usize,
}

#[derive(Default)]
pub(super) struct GridFrame {
    pub rows: usize,
    pub scrolled: bool,
}

pub(super) fn panel(
    ui: &mut Ui,
    session: &Session,
    export_pending: bool,
) -> (Option<Action>, GridFrame) {
    let output = &session.output;
    let id = ui.make_persistent_id(output.id);
    let mut tab = ui
        .data(|data| data.get_temp::<Option<usize>>(id))
        .unwrap_or_else(|| (!output.sets.is_empty()).then_some(0));
    let mut action = None;
    if let Some(limit) = output.limit {
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("Limited to {limit} rows"),
            );
            if session.paused {
                if ui
                    .add_enabled(limit < MAX_ROWS, Button::new("Load more"))
                    .clicked()
                {
                    action = Some(Action::Advance(false));
                }
                if ui
                    .button("Finish at limit")
                    .on_hover_text("Discard excess rows and finish the script")
                    .clicked()
                {
                    action = Some(Action::Advance(true));
                }
            }
        });
    }
    if output.notice.as_ref().is_some_and(|notice| notice.error) {
        show_notice(ui, output.notice.as_ref());
    }

    egui::ScrollArea::horizontal()
        .id_salt(id.with("result-tabs"))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                for index in 0..output.sets.len() {
                    if ui
                        .selectable_label(tab == Some(index), format!("Result {}", index + 1))
                        .clicked()
                    {
                        tab = Some(index);
                        ui.data_mut(|data| data.insert_temp(id, tab));
                    }
                }
                if ui.selectable_label(tab.is_none(), "Messages").clicked() {
                    tab = None;
                    ui.data_mut(|data| data.insert_temp(id, tab));
                }
            });
        });

    if let Some(index) = tab
        && let Some(set) = output.sets.get(index)
    {
        let (grid_action, frame) = grid(
            ui,
            id.with(index),
            index,
            set,
            session.paused || session.started.is_none(),
            Some(export_pending),
            None,
        );
        (action.or(grid_action), frame)
    } else {
        if output.notice.as_ref().is_some_and(|notice| !notice.error) {
            show_notice(ui, output.notice.as_ref());
        }
        ui.label(format!("Rows affected: {}", output.affected));
        ui.label(format!("Warnings: {}", output.warnings));
        if let Some(elapsed) = output.elapsed {
            ui.label(format!("Elapsed {:.1} ms", elapsed.as_secs_f64() * 1000.0));
        }
        (action, GridFrame::default())
    }
}

pub(super) struct GridEdits<'a> {
    pub info: &'a Inspection,
    pub edits: &'a Edits,
    pub enabled: bool,
}

pub(super) fn grid(
    ui: &mut Ui,
    id: Id,
    set_index: usize,
    set: &ResultSet,
    can_sort: bool,
    export_pending: Option<bool>,
    editing: Option<GridEdits<'_>>,
) -> (Option<Action>, GridFrame) {
    let mut state = ui
        .data(|data| data.get_temp::<GridState>(id))
        .unwrap_or_else(|| GridState {
            columns: (0..set.columns.len()).collect(),
            widths: vec![125.0; set.columns.len()],
            export_table: "exported_rows".into(),
            ..GridState::default()
        });
    if state.sort != set.sort {
        state.sort = set.sort;
        state.selected = None;
    }
    let selection = |(a, b): (usize, usize)| a.min(b)..=a.max(b);
    let mut action = None;
    ui.horizontal(|ui| {
        ui.label(format!("{} rows", set.rows.len));
        if set.sorting {
            ui.spinner();
        }
        if let Some(export_pending) = export_pending {
            ui.add_enabled_ui(!export_pending, |ui| {
                ui.menu_button("Export", |ui| {
                    for (title, format) in [
                        ("CSV…", ExportFormat::Csv),
                        ("TSV…", ExportFormat::Tsv),
                        ("JSON…", ExportFormat::Json),
                    ] {
                        if ui.button(title).clicked() {
                            action = Some(Action::Export(set_index, state.columns.clone(), format));
                            ui.close();
                        }
                    }
                    ui.separator();
                    ui.add(
                        egui::TextEdit::singleline(&mut state.export_table)
                            .hint_text("SQL table name")
                            .desired_width(140.0),
                    );
                    if ui
                        .add_enabled(
                            !state.export_table.trim().is_empty(),
                            Button::new("SQL inserts…"),
                        )
                        .clicked()
                    {
                        action = Some(Action::Export(
                            set_index,
                            state.columns.clone(),
                            ExportFormat::Sql(state.export_table.trim().to_owned()),
                        ));
                        ui.close();
                    }
                });
            });
        }
        if ui
            .add_enabled(state.selected.is_some(), Button::new("Copy selection"))
            .clicked()
            && let Some(span) = state.selected
        {
            action = Some(copy(
                set_index,
                selection(span),
                state.columns.clone(),
                false,
            ));
        }
    });

    let mut reorder = None;
    let mut copied_cell = None;
    let height = ui.available_height().max(80.0);
    let old_offset = ui
        .data(|data| data.get_temp::<f32>(id.with("offset")))
        .unwrap_or_default();
    let scr = egui::ScrollArea::horizontal()
        .id_salt(id.with("columns"))
        .show(ui, |ui| {
            ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
            let mut table = TableBuilder::new(ui)
                .id_salt((id, state.revision))
                .striped(true)
                .resizable(true)
                .min_scrolled_height(0.0)
                .max_scroll_height((height - 28.0).max(56.0))
                .auto_shrink([true, false])
                .column(Column::exact(60.0).resizable(false).clip(true));
            if let Some(offset) = state.restore_offset.take() {
                table = table.vertical_scroll_offset(offset);
            }
            for &column in &state.columns {
                table = table.column(
                    Column::initial(state.widths[column])
                        .range(55.0..=700.0)
                        .clip(true),
                );
            }
            table
                .header(25.0, |mut header| {
                    header.col(|ui| {
                        ui.strong("#");
                    });
                    for (index, &column) in state.columns.iter().enumerate() {
                        let col = &set.columns[column];
                        let sort = set.sort.filter(|mode| mode.column == column);
                        let name = match sort {
                            Some(sort) if sort.descending => format!("{}  v", col.name),
                            Some(_) => format!("{}  ^", col.name),
                            None => col.name.clone(),
                        };
                        header.col(|ui| {
                            let response = ui
                                .add(
                                    Button::new(RichText::new(name).strong())
                                        .frame(false)
                                        .truncate()
                                        .sense(Sense::click_and_drag()),
                                )
                                .on_hover_text(format!(
                                    "{} ({})\nClick to sort. Drag to move.",
                                    col.name, col.type_name
                                ));
                            response.dnd_set_drag_payload(ColumnDrag { grid: id, index });
                            if let Some(payload) = response.dnd_release_payload::<ColumnDrag>()
                                && payload.grid == id
                                && payload.index != index
                            {
                                reorder = Some((payload.index, index));
                            }
                            if response.clicked() && can_sort && !set.sorting {
                                action = Some(Action::Sort(
                                    set_index,
                                    Sort {
                                        column,
                                        descending: sort.is_some_and(|sort| !sort.descending),
                                    },
                                ));
                            }
                        });
                    }
                })
                .body(|body| {
                    for (&column, &width) in state.columns.iter().zip(&body.widths()[1..]) {
                        state.widths[column] = width;
                    }
                    body.rows(23.0, set.rows.len, |mut row| {
                        let index = row.index();
                        let source = set.source_row(index);
                        let cells = set.rows.get(source);
                        let deleted = editing.as_ref().is_some_and(|edit| {
                            matches!(edit.edits.rows.get(&source), Some(RowEdit::Delete))
                        });
                        let eligible = editing
                            .as_ref()
                            .is_some_and(|edit| edit.enabled && edit.info.row_key(cells).is_some());
                        let room = editing.as_ref().is_some_and(|edit| {
                            edit.edits.len() < MAX_STAGED || edit.edits.rows.contains_key(&source)
                        });
                        row.set_selected(
                            state
                                .selected
                                .is_some_and(|span| selection(span).contains(&index)),
                        );
                        row.col(|ui| {
                            let mut label = RichText::new((index + 1).to_string());
                            if deleted {
                                label = label.strikethrough().color(ui.visuals().warn_fg_color);
                            }
                            let response =
                                ui.add(Button::new(label).frame(false))
                                    .on_hover_text(if deleted {
                                        "Staged for deletion"
                                    } else if eligible {
                                        "Right-click for row actions"
                                    } else {
                                        "Click to select. Shift-click to extend."
                                    });
                            if response.clicked() {
                                let shift = ui.input(|input| input.modifiers.shift);
                                let anchor = state
                                    .selected
                                    .filter(|_| shift)
                                    .map_or(index, |(anchor, _)| anchor);
                                state.selected = Some((anchor, index));
                            }
                            response.context_menu(|ui| {
                                if eligible && room {
                                    let label = if deleted {
                                        "Undo staged delete"
                                    } else {
                                        "Stage delete"
                                    };
                                    if ui.button(label).clicked() {
                                        action = Some(if deleted {
                                            Action::UndoDelete(source)
                                        } else {
                                            Action::DeleteRow(source)
                                        });
                                        ui.close();
                                    }
                                } else if editing.as_ref().is_some_and(|edit| edit.enabled)
                                    && !eligible
                                {
                                    ui.weak("This row has no non-NULL unique key.");
                                }
                                if ui.button("Copy row").clicked() {
                                    action = Some(copy(
                                        set_index,
                                        index..=index,
                                        state.columns.clone(),
                                        false,
                                    ));
                                    ui.close();
                                }
                                if let Some(span) = state.selected
                                    && ui.button("Copy selection").clicked()
                                {
                                    action = Some(copy(
                                        set_index,
                                        selection(span),
                                        state.columns.clone(),
                                        false,
                                    ));
                                    ui.close();
                                }
                            });
                        });
                        for &column in &state.columns {
                            let staged = (!deleted)
                                .then(|| editing.as_ref()?.edits.cell(source, column))
                                .flatten();
                            let cell = staged.unwrap_or(&cells[column]);
                            let can_edit = eligible
                                && room
                                && !deleted
                                && editing
                                    .as_ref()
                                    .and_then(|edit| edit.info.columns.get(column))
                                    .is_some_and(|meta| meta.writable());
                            row.col(|ui| {
                                let (value, expandable) = format::preview(cell);
                                let expandable = expandable && staged.is_none();
                                let numeric = matches!(
                                    cell,
                                    Cell::Int(_)
                                        | Cell::UInt(_)
                                        | Cell::Float(_)
                                        | Cell::Decimal(_)
                                );
                                let layout = if numeric {
                                    egui::Layout::right_to_left(Align::Center)
                                } else {
                                    egui::Layout::left_to_right(Align::Center)
                                };
                                ui.with_layout(layout, |ui| {
                                    let text = RichText::new(value.as_ref());
                                    let text = if matches!(cell, Cell::Null) {
                                        text.weak().italics()
                                    } else {
                                        text
                                    };
                                    let text = if deleted {
                                        text.strikethrough().color(ui.visuals().warn_fg_color)
                                    } else if staged.is_some() {
                                        text.color(ui.visuals().warn_fg_color).strong()
                                    } else {
                                        text
                                    };
                                    let response =
                                        ui.add(Label::new(text).truncate().sense(Sense::click()));
                                    if can_edit && response.double_clicked() {
                                        state.detail = None;
                                        action = Some(Action::EditCell(source, column));
                                    } else if expandable && response.clicked() && !can_edit {
                                        state.detail = Some((source, column));
                                    }
                                    response.context_menu(|ui| {
                                        if can_edit && ui.button("Edit cell").clicked() {
                                            action = Some(Action::EditCell(source, column));
                                            ui.close();
                                        }
                                        let label = if staged.is_some() {
                                            "Copy saved cell"
                                        } else {
                                            "Copy cell"
                                        };
                                        if ui.button(label).clicked() {
                                            copied_cell = Some((index, column));
                                            ui.close();
                                        }
                                        if ui.button("Copy row").clicked() {
                                            action = Some(copy(
                                                set_index,
                                                index..=index,
                                                state.columns.clone(),
                                                false,
                                            ));
                                            ui.close();
                                        }
                                        if expandable && ui.button("View value").clicked() {
                                            state.detail = Some((source, column));
                                            ui.close();
                                        }
                                    });
                                });
                            });
                        }
                    });
                })
                .state
                .clamped_offset()
                .y
        });
    let offset = scr.inner;
    ui.data_mut(|data| data.insert_temp(id.with("offset"), offset));
    if let Some((from, to)) = reorder {
        let moved = state.columns.remove(from);
        state.columns.insert(to, moved);
        state.revision += 1;
        state.restore_offset = Some(offset);
    }
    if let Some((source, column)) = state.detail {
        let mut open = true;
        let cell = &set.rows.get(source)[column];
        egui::Window::new(&set.columns[column].name)
            .id(id.with("cell-value"))
            .open(&mut open)
            .default_width(430.0)
            .show(ui.ctx(), |ui| {
                let (value, truncated) = format::detail(cell);
                if truncated {
                    ui.label("Preview limited to 16 KiB.");
                }
                egui::ScrollArea::both().max_height(280.0).show(ui, |ui| {
                    let mut text = value.as_str();
                    ui.add(
                        egui::TextEdit::multiline(&mut text)
                            .code_editor()
                            .desired_width(f32::INFINITY),
                    );
                });
                if ui.button("Copy cell").clicked() {
                    // The popup follows the source row even if the display order changes.
                    let index = set
                        .order
                        .as_ref()
                        .and_then(|order| order.iter().position(|&i| i == source))
                        .unwrap_or(source);
                    copied_cell = Some((index, column));
                }
            });
        if !open {
            state.detail = None;
        }
    }
    if let Some((index, column)) = copied_cell {
        action = Some(copy(set_index, index..=index, vec![column], true));
    }
    ui.data_mut(|data| data.insert_temp(id, state));
    (
        action,
        GridFrame {
            rows: set.rows.len,
            scrolled: (offset - old_offset).abs() > 0.01,
        },
    )
}

fn copy(set: usize, rows: RangeInclusive<usize>, columns: Vec<usize>, verbatim: bool) -> Action {
    Action::Copy(
        set,
        CopySelection {
            rows,
            columns,
            verbatim,
        },
    )
}
