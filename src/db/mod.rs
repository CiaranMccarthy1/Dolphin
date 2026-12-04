//! Database backend interface and implementations.

mod catalog;
mod edits;
pub(crate) mod inspector;
pub(crate) mod lex;
mod mysql;
mod postgres;
mod sqlite;
mod ssh;

use std::future::Future;
use std::time::Duration;

use futures_util::Stream;

use crate::storage::Profile;

pub use catalog::{Catalog, Object, ObjectKind, Table, TableColumn};
pub use edits::{EditPlan, Mutation, RowChanges};
pub use inspector::{
    ColumnInfo, DataPage, EditContext, ForeignKey, Inspection, PageRequest, quote_identifier,
};
pub use mysql::{ConnectError, MySql};
pub use postgres::PostgreSql;
pub use sqlite::Sqlite;

pub type SchemaForeignKeys = Vec<(String, ForeignKey)>;
pub(crate) const DIAGRAM_KEYS_LIMIT: usize = 2000;

pub trait DbBackend: Sized + Send {
    type ConnectionError: std::error::Error + Send + Sync + 'static;

    fn connect(
        profile: &Profile,
        password: &str,
    ) -> impl Future<Output = Result<Self, Self::ConnectionError>> + Send;

    fn disconnect(self) -> impl Future<Output = Result<(), Self::ConnectionError>> + Send;

    fn ping(&mut self) -> impl Future<Output = Result<(), Self::ConnectionError>> + Send;

    fn server_version(
        &mut self,
    ) -> impl Future<Output = Result<String, Self::ConnectionError>> + Send;

    fn test_connection(
        profile: &Profile,
        password: &str,
    ) -> impl Future<Output = Result<Duration, Self::ConnectionError>> + Send {
        async move {
            let started = std::time::Instant::now();
            Self::connect(profile, password).await?;
            Ok(started.elapsed())
        }
    }

    fn use_schema(
        &mut self,
        schema: &str,
    ) -> impl Future<Output = Result<(), Self::ConnectionError>> + Send;

    fn catalog(&mut self) -> impl Future<Output = Result<Catalog, Self::ConnectionError>> + Send;

    fn columns(
        &mut self,
        table: &Table,
    ) -> impl Future<Output = Result<Vec<TableColumn>, Self::ConnectionError>> + Send;

    /// One row per foreign-key column, ordered by source table, constraint, and column position.
    fn schema_foreign_keys(
        &mut self,
        schema: &str,
    ) -> impl Future<Output = Result<SchemaForeignKeys, Self::ConnectionError>> + Send;

    fn inspect(
        &mut self,
        table: &Table,
    ) -> impl Future<Output = Result<Inspection, Self::ConnectionError>> + Send;

    fn page(
        &mut self,
        table: &Table,
        request: &PageRequest,
    ) -> impl Future<Output = Result<DataPage, Self::ConnectionError>> + Send;

    fn apply_edits(
        &mut self,
        plan: EditPlan,
        cancel: tokio::sync::oneshot::Receiver<()>,
    ) -> impl Future<Output = Result<usize, Self::ConnectionError>> + Send;

    fn execute<'a>(
        &'a mut self,
        sql: &'a str,
        row_limit: usize,
    ) -> impl Stream<Item = Result<QueryEvent, Self::ConnectionError>> + Send + 'a;

    fn execute_paged<'a>(
        &'a mut self,
        sql: &'a str,
        retained: usize,
        pages: &'a mut tokio::sync::watch::Receiver<PageLimit>,
    ) -> impl Stream<Item = Result<QueryEvent, Self::ConnectionError>> + Send + 'a;

    fn finish_query(&mut self) {}

    // The returned operation owns its inputs so it can run alongside execute.
    fn cancel(
        &self,
        sql: &str,
    ) -> impl Future<Output = Result<CancelOutcome, Self::ConnectionError>> + Send + 'static;
}

#[derive(Clone, Copy)]
pub struct PageLimit {
    pub rows: usize,
    pub drain: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CancelOutcome {
    Interrupted,
    Disconnected,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    UInt(u64),
    Float(f64),
    Decimal(String),
    Text(String),
    Bytes(Vec<u8>),
    Date(String),
    DateTime(String),
    Time(String),
    Json(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub type_name: String,
}

#[derive(Debug, PartialEq)]
pub enum QueryEvent {
    Columns(Vec<Column>),
    Rows(Vec<Vec<Cell>>),
    AffectedRows(u64),
    Warnings(u16),
    Limited(usize),
    Elapsed(Duration),
}

fn table_name(engine: crate::storage::Engine, table: &Table) -> String {
    format!(
        "{}.{}",
        engine.quote(&table.schema),
        engine.quote(&table.name)
    )
}

fn page_sql(engine: crate::storage::Engine, table: &Table, request: &PageRequest) -> String {
    let columns = request
        .columns
        .iter()
        .map(|name| engine.quote(name))
        .collect::<Vec<_>>();
    let columns = if columns.is_empty() {
        "*".into()
    } else {
        columns.join(", ")
    };
    let mut sql = format!("SELECT {columns} FROM {}", table_name(engine, table));
    if !request.filter.trim().is_empty() {
        sql.push_str(&format!(" WHERE ({})", request.filter));
    }
    let mut order = Vec::new();
    if let Some((column, descending)) = &request.sort {
        order.push(format!(
            "{} {}",
            engine.quote(column),
            if *descending { "DESC" } else { "ASC" }
        ));
    }
    for column in &request.key {
        if request.sort.as_ref().is_none_or(|(sort, _)| sort != column) {
            order.push(engine.quote(column));
        }
    }
    if !order.is_empty() {
        sql.push_str(&format!(" ORDER BY {}", order.join(", ")));
    }
    sql.push_str(&format!(
        " LIMIT {} OFFSET {}",
        request.limit.saturating_add(1),
        request.offset
    ));
    sql
}

fn paginate<'a>(
    source: impl Stream<Item = Result<QueryEvent, ConnectError>> + Send + 'a,
    limit: usize,
    mut retained: usize,
    mut pages: Option<&'a mut tokio::sync::watch::Receiver<PageLimit>>,
) -> impl Stream<Item = Result<QueryEvent, ConnectError>> + Send + 'a {
    use futures_util::TryStreamExt;
    async_stream::try_stream! {
        let started = std::time::Instant::now();
        let mut source = std::pin::pin!(source);
        let mut page = PageLimit { rows: limit, drain: pages.as_ref().is_none_or(|rx| rx.borrow().drain) };
        let mut reported = None;
        while let Some(event) = source.try_next().await? {
            match event {
                QueryEvent::Rows(rows) => {
                    let mut batch = Vec::new();
                    for row in rows {
                        if retained >= page.rows && !batch.is_empty() {
                            yield QueryEvent::Rows(std::mem::take(&mut batch));
                        }
                        while retained >= page.rows {
                            if reported != Some(page.rows) {
                                reported = Some(page.rows);
                                yield QueryEvent::Limited(page.rows);
                            }
                            if page.drain {
                                break;
                            }
                            let rx = pages.as_mut().expect("only paged queries pause");
                            if rx.changed().await.is_err() {
                                page.drain = true;
                            } else {
                                page = *rx.borrow_and_update();
                            }
                        }
                        if retained < page.rows {
                            batch.push(row);
                            retained += 1;
                        }
                    }
                    if !batch.is_empty() {
                        yield QueryEvent::Rows(batch);
                    }
                }
                event => yield event,
            }
        }
        yield QueryEvent::Elapsed(started.elapsed());
    }
}

fn table_columns(info: Inspection) -> Vec<TableColumn> {
    info.columns
        .into_iter()
        .map(|column| TableColumn {
            primary: column.key == "PRI",
            foreign: info
                .foreign_keys
                .iter()
                .any(|key| key.column == column.name),
            indexed: info
                .indexes
                .iter()
                .any(|part| part.column.as_ref() == Some(&column.name)),
            name: column.name,
            sql_type: column.sql_type,
        })
        .collect()
}

fn check_edit_cancel(cancel: &mut tokio::sync::oneshot::Receiver<()>) -> Result<(), ConnectError> {
    match cancel.try_recv() {
        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => Ok(()),
        _ => Err(ConnectError::EditCanceled),
    }
}

fn ensure_edit_count(affected: u64, existing: bool) -> anyhow::Result<()> {
    anyhow::ensure!(
        affected == 1,
        "{}",
        if existing {
            "The row changed or was removed. Reload the table before editing."
        } else {
            "The insert did not affect exactly one row."
        }
    );
    Ok(())
}
