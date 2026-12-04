use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use futures_util::Stream;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension,
    types::{Value, ValueRef},
};
use tokio::sync::{mpsc, oneshot, watch};

use crate::storage::{Engine, Profile};

use super::inspector::{IndexPart, Trigger};
use super::*;

pub struct Sqlite {
    conn: Arc<Mutex<Connection>>,
    interrupt: Arc<rusqlite::InterruptHandle>,
    canceled: Arc<AtomicBool>,
}

impl Drop for Sqlite {
    fn drop(&mut self) {
        self.canceled.store(true, Ordering::Relaxed);
        self.interrupt.interrupt();
    }
}

fn error(error: rusqlite::Error) -> ConnectError {
    anyhow::anyhow!("SQLite: {error}").into()
}

fn cell(value: ValueRef<'_>) -> Cell {
    match value {
        ValueRef::Null => Cell::Null,
        ValueRef::Integer(value) => Cell::Int(value),
        ValueRef::Real(value) => Cell::Float(value),
        ValueRef::Text(value) => String::from_utf8(value.to_vec())
            .map(Cell::Text)
            .unwrap_or_else(|error| Cell::Bytes(error.into_bytes())),
        ValueRef::Blob(value) => Cell::Bytes(value.to_vec()),
    }
}

fn value(cell: &Cell) -> anyhow::Result<Value> {
    Ok(match cell {
        Cell::Null => Value::Null,
        Cell::Int(value) => Value::Integer(*value),
        Cell::UInt(value) => Value::Integer(i64::try_from(*value)?),
        Cell::Float(value) => Value::Real(*value),
        Cell::Bytes(value) => Value::Blob(value.clone()),
        Cell::Text(value)
        | Cell::Date(value)
        | Cell::DateTime(value)
        | Cell::Time(value)
        | Cell::Decimal(value)
        | Cell::Json(value) => Value::Text(value.clone()),
    })
}

fn collect<T>(
    rows: rusqlite::MappedRows<'_, impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>>,
) -> rusqlite::Result<Vec<T>> {
    rows.collect()
}

fn foreign_keys(
    conn: &Connection,
    schema: &str,
    table: Option<&str>,
    limit: i64,
) -> rusqlite::Result<SchemaForeignKeys> {
    let mut keys = conn.prepare(
        "SELECT src.name, f.id, f.[from], f.[table], coalesce(f.[to], pk.name), f.on_update, f.on_delete
         FROM pragma_table_list src
         JOIN pragma_foreign_key_list(src.name, src.schema) f
         LEFT JOIN pragma_table_xinfo(f.[table], src.schema) pk
           ON f.[to] IS NULL AND pk.pk = f.seq + 1
         WHERE src.schema = ?1 AND src.type = 'table' AND (?2 IS NULL OR src.name = ?2)
         ORDER BY src.name, f.id, f.seq LIMIT ?3",
    )?;
    collect(
        keys.query_map(rusqlite::params![schema, table, limit], |row| {
            Ok((
                row.get(0)?,
                ForeignKey {
                    name: format!("Foreign key {}", row.get::<_, i64>(1)?),
                    column: row.get(2)?,
                    target: Table {
                        schema: schema.into(),
                        name: row.get(3)?,
                    },
                    target_column: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    on_update: row.get(5)?,
                    on_delete: row.get(6)?,
                },
            ))
        })?,
    )
}

fn inspection(conn: &Connection, table: &Table) -> rusqlite::Result<Inspection> {
    let schema = Engine::Sqlite.quote(&table.schema);
    let mut ddl = conn.prepare(&format!(
        "SELECT type, sql FROM {schema}.sqlite_schema WHERE name = ?1 AND type IN ('table', 'view')"
    ))?;
    let (kind, definition): (String, Option<String>) =
        ddl.query_row([&table.name], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let mut cols = conn.prepare("SELECT name, type, [notnull], dflt_value, pk, hidden FROM pragma_table_xinfo(?1, ?2) ORDER BY cid")?;
    let mut columns = collect(cols.query_map([&table.name, &table.schema], |row| {
        let primary = row.get::<_, i64>(4)? > 0;
        let generated = row.get::<_, i64>(5)? > 0;
        Ok(ColumnInfo {
            name: row.get(0)?,
            sql_type: row.get(1)?,
            nullable: row.get::<_, i64>(2)? == 0,
            default: row.get(3)?,
            key: if primary { "PRI".into() } else { String::new() },
            extra: String::new(),
            comment: String::new(),
            generation: if generated {
                "Generated or hidden".into()
            } else {
                String::new()
            },
        })
    })?)?;
    let mut indexes = conn.prepare(
        "SELECT l.name, l.[unique] AND NOT l.partial, i.seqno + 1, i.name, i.[desc]
         FROM pragma_index_list(?1, ?2) l JOIN pragma_index_xinfo(l.name, ?2) i
         WHERE i.[key] ORDER BY l.name, i.seqno",
    )?;
    let mut indexes = collect(indexes.query_map([&table.name, &table.schema], |row| {
        Ok(IndexPart {
            name: row.get(0)?,
            unique: row.get(1)?,
            position: row.get::<_, i64>(2)? as u64,
            column: row.get(3)?,
            prefix: None,
            direction: Some(
                if row.get::<_, bool>(4)? {
                    "DESC"
                } else {
                    "ASC"
                }
                .into(),
            ),
            kind: "index".into(),
        })
    })?)?;
    let primary_index: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_index_list(?1, ?2) WHERE origin = 'pk')",
        [&table.name, &table.schema],
        |row| row.get(0),
    )?;
    if !primary_index
        && let Some(column) = columns
            .iter_mut()
            .find(|column| column.key == "PRI" && column.sql_type.eq_ignore_ascii_case("INTEGER"))
    {
        column.nullable = false;
        indexes.push(IndexPart {
            name: "INTEGER PRIMARY KEY".into(),
            unique: true,
            position: 1,
            column: Some(column.name.clone()),
            prefix: None,
            direction: None,
            kind: "rowid".into(),
        });
    }
    let foreign_keys = foreign_keys(conn, &table.schema, Some(&table.name), -1)?
        .into_iter()
        .map(|(_, key)| key)
        .collect();
    let mut triggers = conn.prepare(&format!("SELECT name, sql FROM {schema}.sqlite_schema WHERE type = 'trigger' AND tbl_name = ?1 ORDER BY name"))?;
    let triggers = collect(triggers.query_map([&table.name], |row| {
        Ok(Trigger {
            name: row.get(0)?,
            body: row.get(1)?,
            timing: String::new(),
            event: String::new(),
        })
    })?)?;
    let ordinary: Option<String> = conn
        .query_row(
            "SELECT type FROM pragma_table_list WHERE schema=?1 AND name=?2",
            [&table.schema, &table.name],
            |row| row.get(0),
        )
        .optional()?;
    Ok(Inspection {
        engine_kind: Engine::Sqlite,
        editable: kind == "table" && ordinary.as_deref() == Some("table"),
        columns,
        engine: Some("SQLite".into()),
        indexes,
        foreign_keys,
        triggers,
        ddl: definition.ok_or_else(|| "Definition unavailable".into()),
    })
}

impl Sqlite {
    async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T, ConnectError> + Send + 'static,
    ) -> Result<T, ConnectError> {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut conn = conn
                .lock()
                .map_err(|_| ConnectError::Disconnected("The SQLite worker stopped.".into()))?;
            f(&mut conn)
        })
        .await
        .map_err(anyhow::Error::from)?
    }

    fn stream(
        &self,
        sql: &str,
    ) -> impl Stream<Item = Result<QueryEvent, ConnectError>> + Send + use<> {
        let conn = Arc::clone(&self.conn);
        let sql = sql.to_owned();
        let canceled = self.canceled.clone();
        async_stream::try_stream! {
            let (send, mut receive) = mpsc::channel(2);
            let worker = tokio::task::spawn_blocking(move || -> Result<(), ConnectError> {
                let conn = conn.lock().map_err(|_| ConnectError::Disconnected("The SQLite worker stopped.".into()))?;
                if canceled.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let mut stmt = conn.prepare(&sql).map_err(error)?;
                let width = stmt.column_count();
                if width == 0 {
                    let changes = stmt.execute([]).map_err(error)?;
                    let _ = send.blocking_send(QueryEvent::AffectedRows(changes as u64));
                    return Ok(());
                }
                let columns = stmt.columns().map(|column| Column {
                    name: column.name().into(), type_name: column.decl_type().unwrap_or("").into(),
                }).collect();
                if send.blocking_send(QueryEvent::Columns(columns)).is_err() {
                    return Ok(());
                }
                let mut rows = stmt.query([]).map_err(error)?;
                let mut batch = Vec::with_capacity(128);
                while let Some(row) = rows.next().map_err(error)? {
                    batch.push((0..width).map(|index| row.get_ref(index).map(cell)).collect::<rusqlite::Result<_>>().map_err(error)?);
                    if batch.len() == 128 && send.blocking_send(QueryEvent::Rows(std::mem::take(&mut batch))).is_err() {
                        return Ok(());
                    }
                }
                if !batch.is_empty() {
                    let _ = send.blocking_send(QueryEvent::Rows(batch));
                }
                Ok(())
            });
            while let Some(event) = receive.recv().await {
                yield event;
            }
            worker.await.map_err(anyhow::Error::from)??;
        }
    }
}

impl DbBackend for Sqlite {
    type ConnectionError = ConnectError;

    async fn connect(profile: &Profile, _: &str) -> Result<Self, ConnectError> {
        profile.validate()?;
        let path = profile.database.clone();
        let timeout = Duration::from_secs(profile.timeout_seconds.into());
        tokio::task::spawn_blocking(move || {
            let mut conn = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(error)?;
            conn.busy_timeout(timeout).map_err(error)?;
            conn.pragma_update(None, "foreign_keys", true)
                .map_err(error)?;
            let canceled = Arc::new(AtomicBool::new(false));
            let stopped = canceled.clone();
            conn.progress_handler(1000, Some(move || stopped.load(Ordering::Relaxed)))
                .map_err(error)?;
            Ok(Self {
                interrupt: Arc::new(conn.get_interrupt_handle()),
                conn: Arc::new(Mutex::new(conn)),
                canceled,
            })
        })
        .await
        .map_err(anyhow::Error::from)?
    }

    async fn disconnect(self) -> Result<(), ConnectError> {
        self.interrupt.interrupt();
        Ok(())
    }

    async fn ping(&mut self) -> Result<(), ConnectError> {
        self.call(|conn| conn.query_row("SELECT 1", [], |_| Ok(())).map_err(error))
            .await
    }

    async fn server_version(&mut self) -> Result<String, ConnectError> {
        Ok(format!("SQLite {}", rusqlite::version()))
    }

    async fn use_schema(&mut self, schema: &str) -> Result<(), ConnectError> {
        let schema = schema.to_owned();
        self.call(move |conn| {
            let found: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_database_list WHERE name = ?1)",
                    [&schema],
                    |row| row.get(0),
                )
                .map_err(error)?;
            if !found {
                return Err(
                    anyhow::anyhow!("SQLite database {schema} is no longer attached.").into(),
                );
            }
            Ok(())
        })
        .await
    }

    async fn catalog(&mut self) -> Result<Catalog, ConnectError> {
        self.call(|conn| {
            let mut catalog = Catalog::default();
            let mut schemas = conn.prepare("SELECT name FROM pragma_database_list").map_err(error)?;
            for schema in collect(schemas.query_map([], |row| row.get::<_, String>(0)).map_err(error)?).map_err(error)? {
                let mut stmt = conn.prepare(&format!(
                    "SELECT name, type FROM {}.sqlite_schema WHERE type IN ('table','view','trigger') AND name NOT GLOB 'sqlite_*' ORDER BY name LIMIT 10001",
                    Engine::Sqlite.quote(&schema),
                )).map_err(error)?;
                let mut objects = collect(stmt.query_map([], |row| Ok(Object {
                    name: row.get(0)?, estimated_rows: None,
                    kind: match row.get::<_, String>(1)?.as_str() {
                        "view" => ObjectKind::View, "trigger" => ObjectKind::Trigger, _ => ObjectKind::Table,
                    },
                })).map_err(error)?).map_err(error)?;
                catalog.limited |= objects.len() > 10000;
                objects.truncate(10000);
                catalog.schemas.insert(schema, objects);
            }
            Ok(catalog)
        }).await
    }

    async fn columns(&mut self, table: &Table) -> Result<Vec<TableColumn>, ConnectError> {
        Ok(table_columns(self.inspect(table).await?))
    }

    async fn schema_foreign_keys(
        &mut self,
        schema: &str,
    ) -> Result<SchemaForeignKeys, ConnectError> {
        let schema = schema.to_owned();
        self.call(move |conn| {
            foreign_keys(conn, &schema, None, DIAGRAM_KEYS_LIMIT as i64 + 1).map_err(error)
        })
        .await
    }

    async fn inspect(&mut self, table: &Table) -> Result<Inspection, ConnectError> {
        let table = table.clone();
        self.call(move |conn| inspection(conn, &table).map_err(error))
            .await
    }

    async fn page(
        &mut self,
        table: &Table,
        request: &PageRequest,
    ) -> Result<DataPage, ConnectError> {
        let sql = page_sql(Engine::Sqlite, table, request);
        let limit = request.limit;
        self.call(move |conn| {
            let mut stmt = conn.prepare(&sql).map_err(error)?;
            let columns: Vec<_> = stmt
                .columns()
                .map(|col| Column {
                    name: col.name().into(),
                    type_name: col.decl_type().unwrap_or("").into(),
                })
                .collect();
            let mut rows = collect(
                stmt.query_map([], |row| {
                    (0..columns.len())
                        .map(|index| row.get_ref(index).map(cell))
                        .collect()
                })
                .map_err(error)?,
            )
            .map_err(error)?;
            let more = rows.len() > limit;
            rows.truncate(limit);
            Ok(DataPage {
                context: EditContext {
                    time_zone: String::new(),
                    sql_mode: String::new(),
                },
                columns,
                rows,
                more,
            })
        })
        .await
    }

    async fn apply_edits(
        &mut self,
        plan: EditPlan,
        cancel: oneshot::Receiver<()>,
    ) -> Result<usize, ConnectError> {
        let session_canceled = self.canceled.clone();
        self.call(move |conn| {
            let cancel = Arc::new(Mutex::new(cancel));
            let monitor = cancel.clone();
            let stopped = session_canceled.clone();
            let committing = Arc::new(AtomicBool::new(false));
            let in_commit = committing.clone();
            let mut interrupted = false;
            conn.progress_handler(
                1000,
                Some(move || {
                    if interrupted || in_commit.load(Ordering::Relaxed) {
                        return false;
                    }
                    interrupted = stopped.load(Ordering::Relaxed)
                        || monitor
                            .lock()
                            .is_ok_and(|mut cancel| check_edit_cancel(&mut cancel).is_err());
                    interrupted
                }),
            )
            .map_err(error)?;
            let check = || {
                let mut cancel = cancel.lock().map_err(|_| ConnectError::EditCanceled)?;
                check_edit_cancel(&mut cancel)
            };
            let result = (|| {
                check()?;
                let transaction = conn
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .map_err(error)?;
                plan.check(&inspection(&transaction, &plan.table).map_err(error)?)?;
                let mut count = 0;
                for statement in &plan.statements {
                    check()?;
                    let params = statement
                        .params
                        .iter()
                        .map(value)
                        .collect::<anyhow::Result<Vec<_>>>()?;
                    let affected = transaction
                        .execute(&statement.sql, rusqlite::params_from_iter(params))
                        .map_err(error)?;
                    ensure_edit_count(affected as u64, statement.existing_row)?;
                    count += affected;
                }
                check()?;
                committing.store(true, Ordering::Relaxed);
                transaction.commit().map_err(error)?;
                Ok(count)
            })();
            conn.progress_handler(1000, Some(move || session_canceled.load(Ordering::Relaxed)))
                .map_err(error)?;
            if result.is_err() && !committing.load(Ordering::Relaxed) {
                check()?;
            }
            result
        })
        .await
    }

    fn finish_query(&mut self) {
        self.canceled.store(false, Ordering::Relaxed);
    }

    fn execute<'a>(
        &'a mut self,
        sql: &'a str,
        row_limit: usize,
    ) -> impl Stream<Item = Result<QueryEvent, ConnectError>> + Send + 'a {
        paginate(self.stream(sql), row_limit, 0, None)
    }

    fn execute_paged<'a>(
        &'a mut self,
        sql: &'a str,
        retained: usize,
        pages: &'a mut watch::Receiver<PageLimit>,
    ) -> impl Stream<Item = Result<QueryEvent, ConnectError>> + Send + 'a {
        let row_limit = pages.borrow().rows;
        paginate(self.stream(sql), row_limit, retained, Some(pages))
    }

    fn cancel(
        &self,
        _: &str,
    ) -> impl Future<Output = Result<CancelOutcome, ConnectError>> + Send + 'static {
        let handle = self.interrupt.clone();
        let canceled = self.canceled.clone();
        async move {
            canceled.store(true, Ordering::Relaxed);
            handle.interrupt();
            Ok(CancelOutcome::Interrupted)
        }
    }
}
