use std::collections::HashSet;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::value::RawValue;
use uuid::Uuid;

use crate::storage::Engine;
use crate::storage::write_atomic;

use super::results::{Cell, Rows, cell_text, hex};
use super::{App, Command};

pub(crate) enum ExportFormat {
    Csv,
    Tsv,
    Json,
    Sql(String),
}

impl ExportFormat {
    fn extension(&self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Json => "json",
            Self::Sql(_) => "sql",
        }
    }
}

pub(crate) struct Export {
    dialog: rfd::FileDialog,
    format: ExportFormat,
    engine: Engine,
    columns: Vec<(usize, String)>,
    rows: Rows,
    order: Option<Arc<Vec<usize>>>,
}

pub(super) struct Exported {
    pub path: PathBuf,
    pub rows: usize,
}

impl App {
    pub fn export(
        &mut self,
        profile: Uuid,
        set: usize,
        columns: Vec<usize>,
        format: ExportFormat,
        dialog: rfd::FileDialog,
    ) {
        if !self.export_pending
            && let Some(session) = self
                .sessions
                .iter()
                .find(|session| session.profile.id == profile)
            && let Some(set) = session.output.sets.get(set)
        {
            let job = Export {
                dialog,
                format,
                engine: session.profile.engine,
                columns: columns
                    .iter()
                    .map(|&index| (index, set.columns[index].name.clone()))
                    .collect(),
                rows: set.rows.clone(),
                order: set.order.clone(),
            };
            self.export_pending = true;
            self.export_notice = None;
            self.dispatch(Command::Export(job));
        }
    }
}

impl Export {
    pub(super) fn run(self) -> Result<Option<Exported>> {
        let names: Vec<_> = self.columns.iter().map(|(_, name)| name.as_str()).collect();
        if let ExportFormat::Sql(table) = &self.format {
            check_sql_names(table, &names)?;
        }
        let extension = self.format.extension();
        let Some(path) = self
            .dialog
            .set_title("Export results")
            .add_filter(extension.to_ascii_uppercase(), &[extension])
            .set_file_name(format!("dolphin-results.{extension}"))
            .save_file()
        else {
            return Ok(None);
        };
        write_atomic(&path, |file| {
            let mut out = BufWriter::with_capacity(64 * 1024, file);
            let rows = (0..self.rows.len).map(|row| {
                let source = self.order.as_ref().map_or(row, |order| order[row]);
                let cells = self.rows.get(source);
                self.columns.iter().map(move |&(column, _)| &cells[column])
            });
            write_results(&self.format, self.engine, &mut out, &names, rows)?;
            out.flush()?;
            Ok(())
        })
        .with_context(|| format!("Could not export to {}", path.display()))?;
        Ok(Some(Exported {
            path,
            rows: self.rows.len,
        }))
    }
}

fn write_results<'a>(
    format: &ExportFormat,
    engine: Engine,
    out: &mut impl Write,
    names: &[&str],
    rows: impl Iterator<Item = impl Iterator<Item = &'a Cell>>,
) -> Result<()> {
    match format {
        ExportFormat::Csv | ExportFormat::Tsv => {
            let delimiter = if matches!(format, ExportFormat::Csv) {
                b','
            } else {
                b'\t'
            };
            let mut csv = csv::WriterBuilder::new()
                .delimiter(delimiter)
                .from_writer(out);
            csv.write_record(names)?;
            for row in rows {
                for cell in row {
                    if matches!(cell, Cell::Null) {
                        csv.write_field(r"\N")?;
                    } else {
                        let value = cell_text(cell, usize::MAX).map_err(anyhow::Error::msg)?;
                        if value.starts_with('\\') {
                            csv.write_field(format!("\\{value}"))?;
                        } else {
                            csv.write_field(value.as_bytes())?;
                        }
                    }
                }
                csv.write_record(None::<&[u8]>)?;
            }
            csv.flush()?;
        }
        ExportFormat::Json => {
            out.write_all(b"{\"columns\":")?;
            serde_json::to_writer(&mut *out, names)?;
            out.write_all(b",\"rows\":[")?;
            for (index, row) in rows.enumerate() {
                if index > 0 {
                    out.write_all(b",")?;
                }
                out.write_all(b"\n[")?;
                for (column, cell) in row.enumerate() {
                    if column > 0 {
                        out.write_all(b",")?;
                    }
                    json_cell(out, cell)?;
                }
                out.write_all(b"]")?;
            }
            out.write_all(b"\n]}\n")?;
        }
        ExportFormat::Sql(table) => {
            let names = names
                .iter()
                .map(|name| engine.quote(name))
                .collect::<Vec<_>>()
                .join(", ");
            let prefix = format!("INSERT INTO {} ({names}) VALUES (", engine.quote(table));
            for row in rows {
                out.write_all(prefix.as_bytes())?;
                for (column, cell) in row.enumerate() {
                    if column > 0 {
                        out.write_all(b", ")?;
                    }
                    sql_cell(out, cell, engine)?;
                }
                out.write_all(b");\n")?;
            }
        }
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(untagged)]
enum JsonCell<'a> {
    Null,
    Int(i64),
    UInt(u64),
    Float(f64),
    Text(&'a str),
    Bytes(String),
    Raw(&'a RawValue),
}

fn json_cell(out: &mut impl Write, cell: &Cell) -> Result<()> {
    let value = match cell {
        Cell::Null => JsonCell::Null,
        Cell::Int(value) => JsonCell::Int(*value),
        Cell::UInt(value) => JsonCell::UInt(*value),
        Cell::Float(value) => {
            ensure!(
                value.is_finite(),
                "JSON cannot represent non-finite floating point values"
            );
            JsonCell::Float(*value)
        }
        Cell::Decimal(text)
        | Cell::Text(text)
        | Cell::Date(text)
        | Cell::DateTime(text)
        | Cell::Time(text) => JsonCell::Text(text),
        Cell::Bytes(bytes) => JsonCell::Bytes(hex(bytes)),
        Cell::Json(text) => JsonCell::Raw(serde_json::from_str(text).context("Invalid JSON cell")?),
    };
    serde_json::to_writer(out, &value)?;
    Ok(())
}

fn check_sql_names(table: &str, names: &[&str]) -> Result<()> {
    let valid =
        |name: &str| !name.trim().is_empty() && !name.contains('\0') && name.chars().count() <= 64;
    ensure!(valid(table), "Enter a table name up to 64 characters");
    let mut seen = HashSet::new();
    ensure!(
        names
            .iter()
            .all(|name| valid(name) && seen.insert(name.to_lowercase())),
        "SQL export requires nonempty, unique column names of at most 64 characters. Use column aliases in the query."
    );
    Ok(())
}

fn sql_cell(out: &mut impl Write, cell: &Cell, engine: Engine) -> Result<()> {
    match cell {
        Cell::Null => out.write_all(b"NULL")?,
        Cell::Int(value) => write!(out, "{value}")?,
        Cell::UInt(value) => write!(out, "{value}")?,
        Cell::Float(value) => {
            ensure!(
                value.is_finite(),
                "SQL export requires a finite floating point value"
            );
            write!(out, "{value:e}")?;
        }
        Cell::Decimal(value) if engine == Engine::PostgreSql => {
            ensure!(
                value.parse::<f64>().is_ok(),
                "Invalid PostgreSQL numeric cell"
            );
            write!(out, "'{value}'")?;
        }
        Cell::Decimal(value) => {
            let digits = value.trim_start_matches(['-', '+']);
            let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
            ensure!(
                !(whole.is_empty() && fraction.is_empty())
                    && whole
                        .bytes()
                        .chain(fraction.bytes())
                        .all(|byte| byte.is_ascii_digit())
                    && value.len() - digits.len() <= 1,
                "Invalid decimal cell"
            );
            out.write_all(value.as_bytes())?;
        }
        Cell::Bytes(bytes) if engine == Engine::PostgreSql => {
            out.write_all(b"decode('")?;
            for byte in bytes {
                write!(out, "{byte:02x}")?;
            }
            out.write_all(b"', 'hex')")?;
        }
        Cell::Bytes(bytes) => sql_hex(out, bytes)?,
        Cell::Text(text)
        | Cell::Date(text)
        | Cell::DateTime(text)
        | Cell::Time(text)
        | Cell::Json(text) => {
            if engine == Engine::PostgreSql {
                ensure!(!text.contains('\0'), "PostgreSQL text cannot contain NUL.");
            }
            if text
                .bytes()
                .any(|byte| byte == b'\\' || byte.is_ascii_control())
            {
                match engine {
                    Engine::MySql => {
                        out.write_all(b"CONVERT(")?;
                        sql_hex(out, text.as_bytes())?;
                        out.write_all(b" USING utf8mb4)")?;
                    }
                    Engine::Sqlite => {
                        out.write_all(b"CAST(")?;
                        sql_hex(out, text.as_bytes())?;
                        out.write_all(b" AS TEXT)")?;
                    }
                    Engine::PostgreSql => {
                        out.write_all(b"E'")?;
                        for byte in text.bytes() {
                            if matches!(byte, b'\\' | b'\'') {
                                out.write_all(b"\\")?;
                            }
                            out.write_all(&[byte])?;
                        }
                        out.write_all(b"'")?;
                    }
                }
            } else {
                out.write_all(b"'")?;
                for part in text.split_inclusive('\'') {
                    out.write_all(part.as_bytes())?;
                    if part.ends_with('\'') {
                        out.write_all(b"'")?;
                    }
                }
                out.write_all(b"'")?;
            }
        }
    }
    Ok(())
}

fn sql_hex(out: &mut impl Write, bytes: &[u8]) -> Result<()> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.write_all(b"X'")?;
    let mut encoded = [0; 4096];
    for chunk in bytes.chunks(encoded.len() / 2) {
        for (pair, &byte) in encoded.chunks_exact_mut(2).zip(chunk) {
            pair[0] = HEX[usize::from(byte >> 4)];
            pair[1] = HEX[usize::from(byte & 15)];
        }
        out.write_all(&encoded[..chunk.len() * 2])?;
    }
    out.write_all(b"'")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DbBackend, MySql, QueryEvent};
    use crate::storage::{Profile, SslMode};
    use futures_util::TryStreamExt;

    fn sample() -> [Cell; 8] {
        [
            Cell::Text("é🐬, tab\t quote \" and ' line\nbackslash \\".into()),
            Cell::Null,
            Cell::Text(r"\N".into()),
            Cell::Text(String::new()),
            Cell::Bytes(vec![0, 0xFF, 0xAA]),
            Cell::Decimal("123456789012345678.123456".into()),
            Cell::Json("{\"a\":[null,\"🐬\"]}".into()),
            Cell::UInt(u64::MAX),
        ]
    }

    #[test]
    fn csv_and_tsv_round_trip_quoting_unicode_and_nulls() {
        let row = sample();
        let names = [
            "text", "null", "slash", "empty", "blob", "decimal", "json", "uint",
        ];
        for (format, delimiter) in [(ExportFormat::Csv, b','), (ExportFormat::Tsv, b'\t')] {
            let mut out = Vec::new();
            write_results(
                &format,
                Engine::MySql,
                &mut out,
                &names,
                [row.iter()].into_iter(),
            )
            .unwrap();
            let mut reader = csv::ReaderBuilder::new()
                .delimiter(delimiter)
                .from_reader(out.as_slice());
            assert!(reader.headers().unwrap().iter().eq(names));
            let record = reader.records().next().unwrap().unwrap();
            let decoded: Vec<_> = record
                .iter()
                .map(|value| {
                    if value == r"\N" {
                        None
                    } else {
                        Some(
                            value
                                .strip_prefix(r"\\")
                                .map(|_| &value[1..])
                                .unwrap_or(value),
                        )
                    }
                })
                .collect();
            assert_eq!(
                decoded,
                [
                    Some("é🐬, tab\t quote \" and ' line\nbackslash \\"),
                    None,
                    Some(r"\N"),
                    Some(""),
                    Some("0x00FFAA"),
                    Some("123456789012345678.123456"),
                    Some("{\"a\":[null,\"🐬\"]}"),
                    Some("18446744073709551615"),
                ]
            );
        }
    }

    #[test]
    fn json_round_trips_types_and_preserves_duplicate_aliases() {
        let row = sample();
        let names = ["n"; 8];
        let mut out = Vec::new();
        write_results(
            &ExportFormat::Json,
            Engine::MySql,
            &mut out,
            &names,
            [row.iter()].into_iter(),
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "columns": names,
                "rows": [[
                    "é🐬, tab\t quote \" and ' line\nbackslash \\", null, "\\N", "", "0x00FFAA",
                    "123456789012345678.123456", {"a":[null,"🐬"]}, u64::MAX,
                ]]
            })
        );
        out.clear();
        write_results(
            &ExportFormat::Json,
            Engine::MySql,
            &mut out,
            &names,
            std::iter::empty::<std::slice::Iter<'_, Cell>>(),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out).unwrap()["rows"],
            serde_json::json!([])
        );
    }

    #[test]
    fn sql_quotes_identifiers_and_plain_apostrophes() {
        let row = [Cell::Text("Dún O'Connor 🐬".into()), Cell::Null];
        let mut out = Vec::new();
        write_results(
            &ExportFormat::Sql("say`hi".into()),
            Engine::MySql,
            &mut out,
            &["a`b", "null"],
            [row.iter()].into_iter(),
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "INSERT INTO `say``hi` (`a``b`, `null`) VALUES ('Dún O''Connor 🐬', NULL);\n"
        );
        assert!(check_sql_names("target", &["same", "SAME"]).is_err());
        assert!(
            sql_cell(
                &mut Vec::new(),
                &Cell::Decimal("1); SELECT 2".into()),
                Engine::MySql
            )
            .is_err()
        );
        assert!(sql_cell(&mut Vec::new(), &Cell::Decimal("-+1".into()), Engine::MySql).is_err());
    }

    #[tokio::test]
    #[ignore = "requires both Docker Compose database fixtures"]
    async fn sql_inserts_round_trip_on_both_servers() {
        let row = sample();
        let names = [
            "quoted`text",
            "nullable",
            "slash",
            "empty",
            "blob",
            "decimal",
            "document",
            "uint",
        ];
        let mut out = Vec::new();
        write_results(
            &ExportFormat::Sql("export`roundtrip".into()),
            Engine::MySql,
            &mut out,
            &names,
            [row.iter()].into_iter(),
        )
        .unwrap();
        let insert = String::from_utf8(out).unwrap();
        for port in [3307, 3308] {
            let profile = Profile {
                name: "Docker export fixture".into(),
                host: "127.0.0.1".into(),
                port,
                user: "dolphin".into(),
                schema: "dolphin".into(),
                ssl_mode: SslMode::Required,
                ..Profile::default()
            };
            let mut conn = MySql::connect(&profile, "dolphin").await.unwrap();
            conn.execute(
                "SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'; CREATE TEMPORARY TABLE `export``roundtrip` (`quoted``text` TEXT, `nullable` TEXT, `slash` TEXT, `empty` TEXT, `blob` BLOB, `decimal` DECIMAL(24,6), `document` JSON, `uint` BIGINT UNSIGNED) DEFAULT CHARSET=utf8mb4",
                1,
            ).try_collect::<Vec<_>>().await.unwrap();
            conn.execute(&insert, 1)
                .try_collect::<Vec<_>>()
                .await
                .unwrap();
            let events = conn.execute("SELECT `quoted``text`, `nullable`, `slash`, `empty`, `blob`, `decimal`, JSON_UNQUOTE(JSON_EXTRACT(`document`, '$.a[1]')), `uint` FROM `export``roundtrip`", 1)
                .try_collect::<Vec<_>>().await.unwrap();
            let values = events
                .into_iter()
                .find_map(|e| {
                    if let QueryEvent::Rows(batch) = e {
                        batch.into_iter().next()
                    } else {
                        None
                    }
                })
                .unwrap();
            assert_eq!(&values[..6], &row[..6]);
            assert_eq!(values[6], Cell::Text("🐬".into()));
            assert_eq!(values[7], row[7]);
        }
    }
}
