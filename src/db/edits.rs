use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::{Result, anyhow, ensure};
use chrono::{Datelike, NaiveDate, NaiveDateTime};

use super::{Cell, ColumnInfo, EditContext, Inspection, Table, table_name};
use crate::storage::Engine;

pub type RowChanges = BTreeMap<usize, Cell>;

pub enum Mutation {
    Insert(RowChanges),
    Update {
        original: Vec<Cell>,
        values: RowChanges,
    },
    Delete(Vec<Cell>),
}

pub struct EditPlan {
    engine: Engine,
    pub(super) table: Table,
    pub(super) context: EditContext,
    pub(super) columns: Vec<ColumnInfo>,
    pub(super) keys: Vec<Vec<String>>,
    pub(super) statements: Vec<Statement>,
}

pub(super) struct Statement {
    pub sql: String,
    pub params: Vec<Cell>,
    pub existing_row: bool,
}

impl EditPlan {
    pub fn new(
        table: &Table,
        info: &Inspection,
        context: &EditContext,
        changes: Vec<Mutation>,
    ) -> Result<Self> {
        ensure!(!changes.is_empty(), "Stage at least one change.");
        ensure!(
            changes.len() <= 100,
            "Apply up to 100 staged rows at a time."
        );
        if let Some(reason) = info.edit_blocker() {
            anyhow::bail!("{reason}");
        }
        let target = table_name(info.engine_kind, table);
        let statements = changes
            .into_iter()
            .map(|change| statement(&target, info, change))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            engine: info.engine_kind,
            table: table.clone(),
            context: context.clone(),
            columns: info.columns.clone(),
            keys: info
                .unique_keys()
                .map(|key| key.into_iter().map(str::to_owned).collect())
                .collect(),
            statements,
        })
    }

    pub(super) fn check(&self, info: &Inspection) -> Result<()> {
        let keys: Vec<Vec<_>> = info
            .unique_keys()
            .map(|key| key.into_iter().map(str::to_owned).collect())
            .collect();
        ensure!(
            info.edit_blocker().is_none() && info.columns == self.columns && keys == self.keys,
            "The table definition changed. Reload before editing."
        );
        Ok(())
    }

    pub fn preview(&self) -> Result<String> {
        let mut sql = String::from(if self.engine == Engine::Sqlite {
            "BEGIN;\n\n"
        } else {
            "START TRANSACTION;\n\n"
        });
        for statement in &self.statements {
            let _ = writeln!(sql, "{};", statement.sql);
            for (index, cell) in statement.params.iter().enumerate() {
                writeln!(
                    sql,
                    "-- {}{} = {}",
                    if self.engine == Engine::PostgreSql {
                        "$"
                    } else {
                        "?"
                    },
                    index + 1,
                    parameter_preview(cell)
                )?;
                ensure!(
                    sql.len() <= 512 * 1024,
                    "The SQL preview exceeds 512 KiB. Stage fewer changes at once."
                );
            }
            sql.push('\n');
        }
        sql.push_str("COMMIT;");
        Ok(sql)
    }
}

fn parameter_preview(cell: &Cell) -> String {
    match cell {
        Cell::Null => "NULL".into(),
        Cell::Int(number) => number.to_string(),
        Cell::UInt(number) => number.to_string(),
        Cell::Float(number) => number.to_string(),
        Cell::Decimal(text) => text.clone(),
        Cell::Bytes(bytes) => {
            let mut out = String::from("0x");
            for byte in bytes.iter().take(64) {
                let _ = write!(out, "{byte:02X}");
            }
            if bytes.len() > 64 {
                let _ = write!(out, "… ({} bytes)", bytes.len());
            }
            out
        }
        Cell::Text(text)
        | Cell::Date(text)
        | Cell::DateTime(text)
        | Cell::Time(text)
        | Cell::Json(text) => {
            let end = text.floor_char_boundary(text.len().min(256));
            let mut out = format!("{:?}", &text[..end]);
            if end < text.len() {
                let _ = write!(out, "… ({} bytes)", text.len());
            }
            out
        }
    }
}

fn values(info: &Inspection, inputs: RowChanges) -> Result<(Vec<String>, Vec<Cell>)> {
    inputs
        .into_iter()
        .map(|(index, input)| {
            let column = info
                .columns
                .get(index)
                .ok_or_else(|| anyhow!("The column no longer exists."))?;
            let input = match info.engine_kind {
                Engine::MySql => {
                    validate(column, &input)?;
                    bind_cell(column, input)
                }
                _ => {
                    ensure!(column.writable(), "Column {} is read-only.", column.name);
                    ensure!(
                        column.nullable || input != Cell::Null,
                        "Column {} requires a value.",
                        column.name
                    );
                    input
                }
            };
            Ok((info.engine_kind.quote(&column.name), input))
        })
        .collect::<Result<Vec<_>>>()
        .map(|pairs| pairs.into_iter().unzip())
}

fn statement(target: &str, info: &Inspection, change: Mutation) -> Result<Statement> {
    let engine = info.engine_kind;
    let marker = |index: usize| match engine {
        Engine::PostgreSql => format!("${index}"),
        _ => "?".into(),
    };
    let (sql, params, original) = match change {
        Mutation::Insert(inputs) => {
            let (columns, params) = values(info, inputs)?;
            let marks = (1..=columns.len())
                .map(marker)
                .collect::<Vec<_>>()
                .join(", ");
            (
                if columns.is_empty() && engine != Engine::MySql {
                    format!("INSERT INTO {target} DEFAULT VALUES")
                } else {
                    format!(
                        "INSERT INTO {target} ({}) VALUES ({marks})",
                        columns.join(", ")
                    )
                },
                params,
                None,
            )
        }
        Mutation::Update {
            original,
            values: inputs,
        } => {
            let (columns, params) = values(info, inputs)?;
            ensure!(
                !columns.is_empty(),
                "An update needs at least one changed value."
            );
            let terms = columns
                .iter()
                .enumerate()
                .map(|(index, name)| format!("{name} = {}", marker(index + 1)))
                .collect::<Vec<_>>()
                .join(", ");
            (
                format!("UPDATE {target} SET {terms}"),
                params,
                Some(original),
            )
        }
        Mutation::Delete(original) => (format!("DELETE FROM {target}"), Vec::new(), Some(original)),
    };
    let mut statement = Statement {
        sql,
        params,
        existing_row: original.is_some(),
    };
    if let Some(original) = original {
        ensure!(
            original.len() == info.columns.len(),
            "Reload the rows before editing the changed table."
        );
        let key = info
            .row_key(&original)
            .ok_or_else(|| anyhow!("This row has no non-NULL unique key."))?;
        let mut terms = Vec::new();
        // Direct key predicates let MySQL find the row through the index.
        for (column, cell) in info.columns.iter().zip(&original) {
            if key.contains(&column.name.as_str()) {
                let name = engine.quote(&column.name);
                let mark = marker(statement.params.len() + 1);
                match engine {
                    Engine::MySql => {
                        terms.push(format!("{name} <=> {mark}"));
                        statement.params.push(bind_cell(column, cell.clone()));
                    }
                    Engine::Sqlite => {
                        terms.push(format!("{name} IS {mark}"));
                        statement.params.push(cell.clone());
                    }
                    Engine::PostgreSql => {
                        terms.push(format!("{name} = {mark}"));
                        statement.params.push(cell.clone());
                    }
                }
            }
        }
        for (column, cell) in info.columns.iter().zip(original) {
            let name = engine.quote(&column.name);
            let mark = marker(statement.params.len() + 1);
            if cell == Cell::Null {
                terms.push(format!("{name} IS NULL"));
                continue;
            }
            match engine {
                Engine::Sqlite => {
                    terms.push(format!("+{name} COLLATE BINARY IS {mark}"));
                    statement.params.push(cell);
                    continue;
                }
                Engine::PostgreSql => {
                    if matches!(cell, Cell::Float(_)) {
                        terms.push(format!("{name} IS NOT DISTINCT FROM {mark}"));
                    } else {
                        terms.push(format!("{name}::text COLLATE \"C\" = {mark}"));
                    }
                    statement.params.push(cell);
                    continue;
                }
                Engine::MySql => {}
            }
            let expression = match &cell {
                Cell::Null => {
                    terms.push(format!("{name} IS NULL"));
                    continue;
                }
                Cell::Text(_) | Cell::Json(_) => {
                    format!("CAST(CONVERT({name} USING utf8mb4) AS BINARY)")
                }
                Cell::Bytes(_) if column.kind() != "bit" => format!("CAST({name} AS BINARY)"),
                Cell::Decimal(_) => format!("CAST({name} AS BINARY)"),
                _ => name,
            };
            terms.push(format!("{expression} <=> ?"));
            statement.params.push(bind_cell(column, cell));
        }
        write!(statement.sql, " WHERE {}", terms.join(" AND "))?;
    }
    Ok(statement)
}

pub(super) fn parse(column: &ColumnInfo, text: &str) -> Result<Cell> {
    let kind = column.kind();
    let unsigned = column
        .sql_type
        .split_whitespace()
        .any(|word| word == "unsigned");
    let number = text.trim();
    let cell = match kind {
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" if unsigned => {
            Cell::UInt(
                number
                    .parse()
                    .map_err(|_| anyhow!("Enter an unsigned integer."))?,
            )
        }
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "year" => {
            Cell::Int(number.parse().map_err(|_| anyhow!("Enter an integer."))?)
        }
        "float" | "double" | "real" => {
            Cell::Float(number.parse().map_err(|_| anyhow!("Enter a number."))?)
        }
        "decimal" | "numeric" => Cell::Decimal(number.into()),
        "date" => Cell::Date(number.into()),
        "datetime" | "timestamp" => Cell::DateTime(number.into()),
        "time" => Cell::Time(number.into()),
        "json" => Cell::Json(text.into()),
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "bit" => {
            let hex = number
                .strip_prefix("0x")
                .or_else(|| number.strip_prefix("0X"))
                .unwrap_or(number);
            ensure!(
                hex.len().is_multiple_of(2) && hex.bytes().all(|b| b.is_ascii_hexdigit()),
                "Enter pairs of hexadecimal digits, optionally prefixed with 0x."
            );
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
                .collect::<Result<Vec<_>, _>>()?;
            Cell::Bytes(bytes)
        }
        _ => Cell::Text(text.into()),
    };
    validate(column, &cell)?;
    Ok(cell)
}

pub(super) fn validate(column: &ColumnInfo, cell: &Cell) -> Result<()> {
    ensure!(
        column.writable(),
        "{} is generated or requires a SQL expression.",
        column.name
    );
    let kind = column.kind();
    let unsigned = column
        .sql_type
        .split_whitespace()
        .any(|word| word == "unsigned");
    let integer_bits = match kind {
        "tinyint" => 8,
        "smallint" => 16,
        "mediumint" => 24,
        "int" | "integer" => 32,
        "bigint" => 64,
        _ => 0,
    };
    let valid = match cell {
        Cell::Null => column.nullable,
        Cell::Int(value) if kind == "year" => *value == 0 || (1901..=2155).contains(value),
        Cell::Int(value) if integer_bits > 0 && !unsigned => {
            let bound = 1i128 << (integer_bits - 1);
            (-bound..bound).contains(&i128::from(*value))
        }
        Cell::UInt(value) if integer_bits > 0 && unsigned => {
            u128::from(*value) < (1u128 << integer_bits)
        }
        Cell::Float(value) if matches!(kind, "float" | "double" | "real") => {
            value.is_finite()
                && (!unsigned || *value >= 0.0)
                && (kind != "float" || (*value as f32).is_finite())
        }
        Cell::Decimal(text) if matches!(kind, "decimal" | "numeric") => {
            let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
            let (left, right) = digits.split_once('.').unwrap_or((digits, ""));
            let dimensions = column
                .sql_type
                .split_once('(')
                .and_then(|(_, args)| args.split_once(')'))
                .and_then(|(args, _)| args.split_once(','));
            let precision_scale = dimensions
                .and_then(|(p, s)| Some((p.parse::<usize>().ok()?, s.parse::<usize>().ok()?)));
            let sign_allowed = !unsigned || !text.starts_with('-');
            let has_digits = !left.is_empty() || !right.is_empty();
            sign_allowed
                && has_digits
                && left
                    .bytes()
                    .chain(right.bytes())
                    .all(|b| b.is_ascii_digit())
                && precision_scale.is_none_or(|(precision, scale)| {
                    left.trim_start_matches('0').len() <= precision.saturating_sub(scale)
                        && right.len() <= scale
                })
        }
        Cell::Date(text) if kind == "date" => NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .is_ok_and(|date| (1000..=9999).contains(&date.year())),
        Cell::DateTime(text) if matches!(kind, "datetime" | "timestamp") => {
            fraction_fits(text, column)
                && NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f")
                    .is_ok_and(|date| (1000..=9999).contains(&date.year()))
        }
        Cell::Time(text) if kind == "time" => fraction_fits(text, column) && valid_time(text),
        Cell::Json(text) if kind == "json" => {
            serde_json::from_str::<serde_json::Value>(text).is_ok()
        }
        Cell::Bytes(bytes) if kind == "bit" => {
            let width = column
                .sql_type
                .strip_prefix("bit(")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(1);
            !bytes.is_empty()
                && bytes.len() <= 8
                && u128::from(bit_value(bytes)) < (1u128 << width.min(64))
        }
        Cell::Bytes(_) => matches!(
            kind,
            "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob"
        ),
        Cell::Text(_) => matches!(
            kind,
            "char"
                | "varchar"
                | "tinytext"
                | "text"
                | "mediumtext"
                | "longtext"
                | "enum"
                | "set"
                | "uuid"
                | "inet4"
                | "inet6"
        ),
        _ => false,
    };
    ensure!(
        valid,
        "Enter a valid {} value for {}.",
        column.sql_type,
        column.name
    );
    Ok(())
}

fn bind_cell(column: &ColumnInfo, cell: Cell) -> Cell {
    match cell {
        Cell::Bytes(bytes) if column.kind() == "bit" => Cell::UInt(bit_value(&bytes)),
        cell => cell,
    }
}

fn bit_value(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0, |value, byte| (value << 8) | u64::from(*byte))
}

fn fraction_fits(text: &str, column: &ColumnInfo) -> bool {
    let places = column
        .sql_type
        .split_once('(')
        .and_then(|(_, tail)| tail.split_once(')'))
        .and_then(|(digits, _)| digits.parse::<usize>().ok())
        .unwrap_or(0);
    text.split_once('.').is_none_or(|(_, digits)| {
        !digits.is_empty() && digits.len() <= 6 && digits.trim_end_matches('0').len() <= places
    })
}

fn valid_time(text: &str) -> bool {
    let text = text.strip_prefix('-').unwrap_or(text);
    let (clock, fraction) = text.split_once('.').unwrap_or((text, ""));
    let mut parts = clock.split(':');
    let valid = [838u16, 59, 59].into_iter().all(|max| {
        parts.next().is_some_and(|part| {
            part.bytes().all(|b| b.is_ascii_digit())
                && part.parse::<u16>().is_ok_and(|value| value <= max)
        })
    });
    valid
        && parts.next().is_none()
        && fraction.len() <= 6
        && fraction.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(sql_type: &str) -> ColumnInfo {
        ColumnInfo {
            name: "value".into(),
            sql_type: sql_type.into(),
            nullable: false,
            default: None,
            key: String::new(),
            extra: String::new(),
            comment: String::new(),
            generation: String::new(),
        }
    }

    #[test]
    fn validates_input_without_rounding_or_coercion() {
        let cases = [
            ("tinyint", "-128", true),
            ("tinyint", "128", false),
            ("bigint unsigned", "18446744073709551615", true),
            ("int unsigned", "-1", false),
            ("decimal(6,2)", "1234.50", true),
            ("decimal(6,2)", "12345.50", false),
            ("decimal(6,2)", "12.501", false),
            ("date", "2024-02-29", true),
            ("date", "2025-02-29", false),
            ("datetime(3)", "2024-02-29 12:00:00.123000", true),
            ("datetime(3)", "2024-02-29 12:00:00.1234", false),
            ("time(2)", "-838:59:59.78", true),
            ("time", "839:00:00", false),
            ("json", "[true, null]", true),
            ("json", "[true,]", false),
            ("bit(3)", "0x08", false),
            ("bit(3)", "0x07", true),
            ("blob", "0x00FF", true),
            ("blob", "0xFF0", false),
            ("double", "NaN", false),
            ("varchar(5)", "", true),
        ];
        for (sql_type, text, valid) in cases {
            assert_eq!(
                parse(&column(sql_type), text).is_ok(),
                valid,
                "{sql_type} {text}"
            );
        }
        let mut nullable = column("varchar(5)");
        assert!(validate(&nullable, &Cell::Null).is_err());
        nullable.nullable = true;
        assert!(validate(&nullable, &Cell::Null).is_ok());
        nullable.generation = "1".into();
        assert!(parse(&nullable, "hello").is_err());
    }
}
