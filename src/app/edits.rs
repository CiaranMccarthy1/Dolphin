use std::collections::BTreeMap;

use anyhow::{Result, anyhow, ensure};

pub(crate) use crate::db::{ColumnInfo, EditPlan, RowChanges};

use crate::db::{Cell, Mutation};

use super::Notice;
use super::inspector::Inspector;

pub(crate) const MAX_STAGED: usize = 100;
pub(crate) const MAX_INPUT: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct Edits {
    pub rows: BTreeMap<usize, RowEdit>,
    pub inserts: Vec<RowChanges>,
    pub notice: Option<Notice>,
}

pub(crate) enum RowEdit {
    Update(RowChanges),
    Delete,
}

impl Edits {
    pub fn len(&self) -> usize {
        self.rows.len() + self.inserts.len()
    }

    pub fn pending(&self) -> bool {
        self.len() > 0
    }

    pub fn discard(&mut self) {
        *self = Self::default();
    }

    pub fn cell(&self, row: usize, column: usize) -> Option<&Cell> {
        match self.rows.get(&row) {
            Some(RowEdit::Update(values)) => values.get(&column),
            _ => None,
        }
    }

    pub fn stage_cell(
        &mut self,
        row: usize,
        column: usize,
        value: Cell,
        previous: &Cell,
    ) -> Result<()> {
        self.check_size(
            self.cell(row, column).map_or(0, byte_len),
            if &value == previous {
                0
            } else {
                byte_len(&value)
            },
        )?;
        let edit = self
            .rows
            .entry(row)
            .or_insert_with(|| RowEdit::Update(RowChanges::new()));
        if let RowEdit::Update(values) = edit {
            if &value == previous {
                values.remove(&column);
            } else {
                values.insert(column, value);
            }
            if values.is_empty() {
                self.rows.remove(&row);
            }
        }
        self.notice = None;
        Ok(())
    }

    pub fn stage_insert(&mut self, index: Option<usize>, values: RowChanges) -> Result<()> {
        let previous = index
            .and_then(|i| self.inserts.get(i))
            .map_or(0, input_bytes);
        self.check_size(previous, input_bytes(&values))?;
        if let Some(i) = index {
            self.inserts[i] = values;
        } else {
            self.inserts.push(values);
        }
        self.notice = None;
        Ok(())
    }

    fn check_size(&self, previous: usize, added: usize) -> Result<()> {
        let retained: usize = self
            .inserts
            .iter()
            .chain(self.rows.values().filter_map(|row| match row {
                RowEdit::Update(values) => Some(values),
                RowEdit::Delete => None,
            }))
            .map(input_bytes)
            .sum();
        ensure!(
            retained - previous + added <= 4 * 1024 * 1024,
            "Staged values exceed 4 MiB. Apply or discard changes before staging more."
        );
        Ok(())
    }
}

fn input_bytes(values: &RowChanges) -> usize {
    values.values().map(byte_len).sum()
}

impl Inspector {
    pub fn edit_blocker(&self) -> Option<&'static str> {
        let Some(info) = &self.inspection else {
            return Some("Read-only until the table structure is loaded.");
        };
        if let Some(reason) = info.edit_blocker() {
            return Some(reason);
        }
        if let Some(page) = &self.page
            && !page
                .result
                .columns
                .iter()
                .map(|column| &column.name)
                .eq(info.columns.iter().map(|column| &column.name))
        {
            return Some("Read-only until the rows are reloaded with the current table structure.");
        }
        None
    }

    pub fn edit_plan(&self) -> Result<EditPlan> {
        if let Some(reason) = self.edit_blocker() {
            anyhow::bail!("{reason}");
        }
        let info = self
            .inspection
            .as_ref()
            .ok_or_else(|| anyhow!("Reload the table structure."))?;
        let page = self
            .page
            .as_ref()
            .ok_or_else(|| anyhow!("Reload the table rows."))?;
        let mut bytes = 0usize;
        let mut changes = Vec::new();
        // Delete first so an insert can reuse a key explicitly staged for removal.
        for delete in [true, false] {
            for (&row, edit) in &self.edits.rows {
                if delete != matches!(edit, RowEdit::Delete) {
                    continue;
                }
                ensure!(
                    row < page.result.rows.len,
                    "The original row is no longer available."
                );
                let original = page.result.rows.get(row);
                bytes = original
                    .iter()
                    .fold(bytes, |sum, cell| sum.saturating_add(byte_len(cell)));
                ensure!(
                    bytes <= 4 * 1024 * 1024,
                    "The original rows in this batch exceed 4 MiB. Stage fewer or smaller rows."
                );
                changes.push(match edit {
                    RowEdit::Delete => Mutation::Delete(original.to_vec()),
                    RowEdit::Update(values) => Mutation::Update {
                        original: original.to_vec(),
                        values: values.clone(),
                    },
                });
            }
        }
        changes.extend(self.edits.inserts.iter().cloned().map(Mutation::Insert));
        EditPlan::new(&self.table, info, &page.context, changes)
    }
}

fn byte_len(cell: &Cell) -> usize {
    match cell {
        Cell::Bytes(bytes) => bytes.len(),
        Cell::Text(text)
        | Cell::Decimal(text)
        | Cell::Date(text)
        | Cell::DateTime(text)
        | Cell::Time(text)
        | Cell::Json(text) => text.len(),
        _ => 8,
    }
}
