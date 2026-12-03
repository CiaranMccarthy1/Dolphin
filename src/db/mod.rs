//! Database backend interface and implementations.

mod catalog;
mod edits;
pub(crate) mod inspector;
pub(crate) mod lex;
mod mysql;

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
