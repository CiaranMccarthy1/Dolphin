use std::cmp::Ordering;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use uuid::Uuid;

pub(crate) use crate::db::Cell;
use crate::db::{Column, QueryEvent};

use super::{App, Command, Notice};

pub(crate) const MAX_ROWS: usize = 1_000_000;
const CLIPBOARD_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct QueryOutput {
    pub id: Uuid,
    pub sets: Vec<ResultSet>,
    pub affected: u64,
    pub warnings: u64,
    pub limit: Option<usize>,
    pub elapsed: Option<Duration>,
    pub notice: Option<Notice>,
}

impl QueryOutput {
    pub(super) fn receive(&mut self, event: QueryEvent) {
        match event {
            QueryEvent::Columns(columns) => self.sets.push(ResultSet::new(columns)),
            QueryEvent::Rows(batch) => {
                if let Some(set) = self.sets.last_mut() {
                    set.rows.append(batch);
                    set.order = None;
                    set.sort = None;
                    set.sorting = false;
                }
            }
            QueryEvent::AffectedRows(affected) => self.affected += affected,
            QueryEvent::Warnings(warnings) => self.warnings += u64::from(warnings),
            QueryEvent::Limited(limit) => self.limit = Some(limit),
            QueryEvent::Elapsed(elapsed) => self.elapsed = Some(elapsed),
        }
    }
}

pub(crate) struct ResultSet {
    pub columns: Vec<Column>,
    pub rows: Rows,
    pub order: Option<Arc<Vec<usize>>>,
    pub sort: Option<Sort>,
    pub sorting: bool,
}

impl ResultSet {
    fn new(columns: Vec<Column>) -> Self {
        Self {
            rows: Rows {
                width: columns.len(),
                len: 0,
                batches: Vec::new(),
            },
            columns,
            order: None,
            sort: None,
            sorting: false,
        }
    }

    pub(super) fn from_page(
        columns: Vec<Column>,
        rows: Vec<Vec<Cell>>,
        sort: Option<Sort>,
    ) -> Self {
        let mut set = Self::new(columns);
        set.rows.append(rows);
        set.sort = sort;
        set
    }

    pub fn copy(&self, selection: CopySelection) -> Option<CopyRows> {
        (*selection.rows.end() < self.rows.len).then(|| CopyRows {
            rows: self.rows.clone(),
            order: self.order.clone(),
            selection,
        })
    }

    pub fn source_row(&self, index: usize) -> usize {
        self.order.as_ref().map_or(index, |order| order[index])
    }
}

#[derive(Clone)]
pub(crate) struct Rows {
    width: usize,
    pub len: usize,
    batches: Vec<(usize, Arc<[Cell]>)>,
}

impl Rows {
    fn append(&mut self, rows: Vec<Vec<Cell>>) {
        if !rows.is_empty() {
            let count = rows.len();
            let cells: Vec<_> = rows.into_iter().flatten().collect();
            self.batches.push((self.len, cells.into()));
            self.len += count;
        }
    }

    pub fn get(&self, index: usize) -> &[Cell] {
        let batch = self.batches.partition_point(|(start, _)| *start <= index);
        let (start, cells) = &self.batches[batch - 1];
        let offset = (index - start) * self.width;
        &cells[offset..offset + self.width]
    }

    fn sorted(&self, sort: Sort) -> Vec<usize> {
        let keys: Vec<_> = self
            .batches
            .iter()
            .flat_map(|(_, cells)| cells.chunks_exact(self.width).map(|row| &row[sort.column]))
            .collect();
        let mut order: Vec<_> = (0..keys.len()).collect();
        order.sort_unstable_by(|&left, &right| {
            let cmp = compare(keys[left], keys[right]);
            (if sort.descending { cmp.reverse() } else { cmp }).then(left.cmp(&right))
        });
        order
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sort {
    pub column: usize,
    pub descending: bool,
}

pub(crate) struct SortRequest {
    session: Uuid,
    output: Uuid,
    set: usize,
    sort: Sort,
    rows: Rows,
}

impl SortRequest {
    pub(super) fn run(self) -> Sorted {
        let order = self.rows.sorted(self.sort);
        Sorted {
            session: self.session,
            output: self.output,
            set: self.set,
            sort: self.sort,
            order,
        }
    }
}

pub(super) struct Sorted {
    session: Uuid,
    output: Uuid,
    set: usize,
    sort: Sort,
    order: Vec<usize>,
}

pub(crate) struct CopyRows {
    selection: CopySelection,
    rows: Rows,
    order: Option<Arc<Vec<usize>>>,
}

pub(crate) struct CopySelection {
    pub rows: RangeInclusive<usize>,
    pub columns: Vec<usize>,
    pub verbatim: bool,
}

impl CopyRows {
    pub(super) fn format(self) -> Result<String, &'static str> {
        let mut output = String::new();
        for index in self.selection.rows {
            let source = self.order.as_ref().map_or(index, |order| order[index]);
            let cells = self.rows.get(source);
            for (position, &column) in self.selection.columns.iter().enumerate() {
                if position > 0 {
                    output.push('\t');
                }
                let cell = &cells[column];
                let value = cell_text(cell, CLIPBOARD_LIMIT)?;
                if self.selection.verbatim {
                    return Ok(value.into_owned());
                }
                let quote = value.contains(['\t', '\r', '\n', '"'])
                    || (value == "NULL" && !matches!(cell, Cell::Null));
                let extra = if quote {
                    2 + value.bytes().filter(|&b| b == b'"').count()
                } else {
                    0
                };
                if output.len() + value.len() + extra > CLIPBOARD_LIMIT {
                    return Err("Selection exceeds the 16 MiB clipboard limit.");
                }
                if quote {
                    output.push('"');
                    for part in value.split_inclusive('"') {
                        output.push_str(part);
                        if part.ends_with('"') {
                            output.push('"');
                        }
                    }
                    output.push('"');
                } else {
                    output.push_str(&value);
                }
                if output.len() > CLIPBOARD_LIMIT {
                    return Err("Selection exceeds the 16 MiB clipboard limit.");
                }
            }
            output.push('\n');
        }
        output.pop();
        Ok(output)
    }
}

impl App {
    pub fn sort_result(&mut self, session: Uuid, set: usize, sort: Sort) {
        if let Some(session) = self.sessions.iter_mut().find(|s| s.profile.id == session)
            && (session.started.is_none() || session.paused)
            && let Some(result) = session.output.sets.get_mut(set)
            && !result.sorting
            && sort.column < result.columns.len()
        {
            result.sorting = true;
            let request = SortRequest {
                session: session.profile.id,
                output: session.output.id,
                set,
                sort,
                rows: result.rows.clone(),
            };
            self.dispatch(Command::SortResult(request));
        }
    }

    pub(super) fn apply_sort(&mut self, sorted: Sorted) {
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|s| s.profile.id == sorted.session)
            && session.output.id == sorted.output
            && let Some(result) = session.output.sets.get_mut(sorted.set)
            && result.sorting
            && sorted.order.len() == result.rows.len
        {
            result.sorting = false;
            result.sort = Some(sorted.sort);
            result.order = Some(Arc::new(sorted.order));
        }
    }

    pub fn copy_rows(&mut self, session: Uuid, set: usize, selection: CopySelection) {
        if let Some(session) = self.sessions.iter().find(|s| s.profile.id == session)
            && let Some(result) = session.output.sets.get(set)
            && let Some(copy) = result.copy(selection)
        {
            self.dispatch(Command::CopyRows(copy));
        }
    }
}

pub(crate) fn cell_text(
    cell: &Cell,
    limit: usize,
) -> Result<std::borrow::Cow<'_, str>, &'static str> {
    use std::borrow::Cow;
    let value = match cell {
        Cell::Null => Cow::Borrowed("NULL"),
        Cell::Int(value) => Cow::Owned(value.to_string()),
        Cell::UInt(value) => Cow::Owned(value.to_string()),
        Cell::Float(value) => Cow::Owned(value.to_string()),
        Cell::Decimal(text)
        | Cell::Text(text)
        | Cell::Date(text)
        | Cell::DateTime(text)
        | Cell::Time(text)
        | Cell::Json(text) => Cow::Borrowed(text.as_str()),
        Cell::Bytes(bytes) if bytes.len() <= limit.saturating_sub(2) / 2 => Cow::Owned(hex(bytes)),
        Cell::Bytes(_) => return Err("Cell exceeds the clipboard limit."),
    };
    if value.len() > limit {
        return Err("Cell exceeds the clipboard limit.");
    }
    Ok(value)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut text = String::with_capacity(2 + 2 * bytes.len());
    text.push_str("0x");
    for &byte in bytes {
        text.push(char::from(HEX[usize::from(byte >> 4)]));
        text.push(char::from(HEX[usize::from(byte & 15)]));
    }
    text
}

fn compare(left: &Cell, right: &Cell) -> Ordering {
    use Cell::*;
    match (left, right) {
        (Null, Null) => Ordering::Equal,
        (Null, _) => Ordering::Less,
        (_, Null) => Ordering::Greater,
        (Int(a), Int(b)) => a.cmp(b),
        (UInt(a), UInt(b)) => a.cmp(b),
        (Float(a), Float(b)) => a.total_cmp(b),
        (Decimal(a), Decimal(b)) | (Time(a), Time(b)) => numeric_text(a, b),
        (Text(a), Text(b))
        | (Date(a), Date(b))
        | (DateTime(a), DateTime(b))
        | (Json(a), Json(b)) => a.cmp(b),
        (Bytes(a), Bytes(b)) => a.cmp(b),
        // A result column has a server-defined type. Put unexpected variants in a fixed order.
        _ => cell_rank(left).cmp(&cell_rank(right)),
    }
}

fn cell_rank(cell: &Cell) -> u8 {
    match cell {
        Cell::Null => 0,
        Cell::Int(_) => 1,
        Cell::UInt(_) => 2,
        Cell::Float(_) => 3,
        Cell::Decimal(_) => 4,
        Cell::Text(_) => 5,
        Cell::Bytes(_) => 6,
        Cell::Date(_) => 7,
        Cell::DateTime(_) => 8,
        Cell::Time(_) => 9,
        Cell::Json(_) => 10,
    }
}

fn numeric_text(left: &str, right: &str) -> Ordering {
    fn parts(value: &str) -> (bool, &str, &str) {
        let negative = value.starts_with('-');
        let value = value.trim_start_matches(['-', '+']);
        let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
        let whole = whole.trim_start_matches('0');
        let fraction = fraction.trim_end_matches('0');
        (
            negative && !(whole.is_empty() && fraction.is_empty()),
            whole,
            fraction,
        )
    }
    let (a_neg, a, a_frac) = parts(left);
    let (b_neg, b, b_frac) = parts(right);
    b_neg.cmp(&a_neg).then_with(|| {
        let magnitude = a
            .len()
            .cmp(&b.len())
            .then_with(|| a.cmp(b))
            .then_with(|| a_frac.cmp(b_frac));
        if a_neg {
            magnitude.reverse()
        } else {
            magnitude
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_typed_values_across_batches() {
        let mut rows = Rows {
            width: 1,
            len: 0,
            batches: Vec::new(),
        };
        rows.append(vec![vec![Cell::Decimal("10.002".into())]]);
        rows.append(vec![
            vec![Cell::Decimal("-1234567890123456789.02".into())],
            vec![Cell::Decimal("2.30".into())],
            vec![Cell::Null],
            vec![Cell::Decimal("2.300".into())],
        ]);
        assert_eq!(
            rows.sorted(Sort {
                column: 0,
                descending: false
            }),
            [3, 1, 2, 4, 0]
        );
        assert_eq!(
            rows.sorted(Sort {
                column: 0,
                descending: true
            }),
            [0, 2, 4, 1, 3]
        );
        assert_eq!(rows.get(4), &[Cell::Decimal("2.300".into())]);
        assert_eq!(
            compare(
                &Cell::Time("-40:01:00".into()),
                &Cell::Time("-12:13:59".into())
            ),
            Ordering::Less
        );
    }

    #[test]
    fn clipboard_preserves_display_order_and_escapes_tsv() {
        let mut rows = Rows {
            width: 2,
            len: 0,
            batches: Vec::new(),
        };
        rows.append(vec![
            vec![Cell::Text("a\t\"é\"\nb".into()), Cell::Null],
            vec![Cell::Text("NULL".into()), Cell::Bytes(vec![0xA1, 0xFF])],
        ]);
        let request = CopyRows {
            rows: rows.clone(),
            order: Some(Arc::new(vec![1, 0])),
            selection: CopySelection {
                rows: 0..=1,
                columns: vec![1, 0],
                verbatim: false,
            },
        };
        assert_eq!(
            request.format().unwrap(),
            "0xA1FF\t\"NULL\"\nNULL\t\"a\t\"\"é\"\"\nb\""
        );
        let request = CopyRows {
            rows,
            order: None,
            selection: CopySelection {
                rows: 0..=0,
                columns: vec![0],
                verbatim: true,
            },
        };
        assert_eq!(request.format().unwrap(), "a\t\"é\"\nb");
    }
}
