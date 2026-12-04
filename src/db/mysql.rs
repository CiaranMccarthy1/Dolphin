mod catalog;
mod edits;
mod inspector;

use std::net::Ipv6Addr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use futures_util::{Stream, TryStreamExt};
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, DriverError, Opts, OptsBuilder, Row, SslOpts, Value};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use url::{Host, Url};

use crate::storage::{Profile, SslMode};

use super::ssh::Tunnel;

use super::{
    CancelOutcome, Catalog, Cell, Column, DataPage, DbBackend, EditPlan, Inspection, PageLimit,
    PageRequest, QueryEvent, Table, TableColumn, quote_identifier,
};

pub struct MySql {
    conn: Conn,
    timeout_seconds: u32,
    marker: String,
    tunnel: Option<Tunnel>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("{0:#}")]
    Profile(#[from] anyhow::Error),
    #[error("Connection timed out after {0} s.")]
    Timeout(u32),
    #[error("{0}")]
    Disconnected(String),
    #[error("MySQL error {code}: {message}")]
    Server { code: u16, message: String },
    #[error("MySQL connection error: {0}")]
    Driver(mysql_async::Error),
    #[error(
        "The commit outcome is unknown. Reload the table and verify its rows before making further changes. {0}"
    )]
    EditOutcomeUnknown(String),
    #[error("The edit was canceled before commit.")]
    EditCanceled,
    #[error("The server could not verify the running query")]
    CancelTarget,
}

impl From<mysql_async::Error> for ConnectError {
    fn from(error: mysql_async::Error) -> Self {
        match error {
            mysql_async::Error::Server(error) => Self::Server {
                code: error.code,
                message: error.message,
            },
            error => Self::Driver(error),
        }
    }
}

impl ConnectError {
    pub(crate) fn connection_lost(&self) -> bool {
        matches!(
            self,
            Self::Disconnected(_)
                | Self::Driver(_)
                | Self::Server {
                    code: 1053 | 1927 | 2006 | 2013,
                    ..
                }
        )
    }
}

impl DbBackend for MySql {
    type ConnectionError = ConnectError;

    async fn connect(profile: &Profile, password: &str) -> Result<Self, ConnectError> {
        let timeout_seconds = profile.timeout_seconds;
        let mut options = Self::options(profile, password)?;
        let tunnel = Tunnel::start(profile).await?;
        if let Some(tunnel) = &tunnel {
            options = options
                .tcp_port(tunnel.port)
                .resolved_ips(Some(vec![std::net::Ipv4Addr::LOCALHOST.into()]));
        }
        let conn = with_timeout(timeout_seconds, async {
            match Conn::new(options.clone()).await {
                Err(mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer))
                    if profile.ssl_mode == SslMode::Preferred =>
                {
                    Conn::new(options.ssl_opts(None)).await
                }
                result => result,
            }
        })
        .await?;
        Ok(Self {
            conn,
            timeout_seconds,
            marker: format!("/* dolphin:{} */", uuid::Uuid::new_v4()),
            tunnel,
        })
    }

    async fn disconnect(self) -> Result<(), ConnectError> {
        with_timeout(self.timeout_seconds, self.conn.disconnect()).await
    }

    async fn ping(&mut self) -> Result<(), ConnectError> {
        if let Some(tunnel) = &mut self.tunnel {
            tunnel
                .check()
                .map_err(|error| ConnectError::Disconnected(error.to_string()))?;
        }
        with_timeout(self.timeout_seconds, self.conn.ping()).await
    }

    async fn server_version(&mut self) -> Result<String, ConnectError> {
        with_timeout(
            self.timeout_seconds,
            self.conn.query_first("SELECT VERSION()"),
        )
        .await?
        .ok_or_else(|| anyhow!("The server did not return a version").into())
    }

    async fn use_schema(&mut self, schema: &str) -> Result<(), ConnectError> {
        let quoted = quote_identifier(schema);
        with_timeout(
            self.timeout_seconds,
            self.conn.query_drop(format!("USE {quoted}")),
        )
        .await
    }

    async fn catalog(&mut self) -> Result<Catalog, ConnectError> {
        self.load_catalog().await
    }

    async fn columns(&mut self, table: &Table) -> Result<Vec<TableColumn>, ConnectError> {
        self.load_columns(table).await
    }

    async fn schema_foreign_keys(
        &mut self,
        schema: &str,
    ) -> Result<super::SchemaForeignKeys, ConnectError> {
        self.load_foreign_keys(schema, None, super::DIAGRAM_KEYS_LIMIT + 1)
            .await
    }

    async fn inspect(&mut self, table: &Table) -> Result<Inspection, ConnectError> {
        self.inspect_table(table).await
    }

    async fn page(
        &mut self,
        table: &Table,
        request: &PageRequest,
    ) -> Result<DataPage, ConnectError> {
        self.load_page(table, request).await
    }

    async fn apply_edits(
        &mut self,
        plan: EditPlan,
        cancel: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<usize, ConnectError> {
        self.apply_table_edits(plan, cancel).await
    }

    fn cancel(
        &self,
        sql: &str,
    ) -> impl Future<Output = Result<CancelOutcome, ConnectError>> + Send + 'static {
        let id = self.conn.id();
        let options = OptsBuilder::from_opts(self.conn.opts().clone()).db_name(None::<String>);
        let timeout_seconds = self.timeout_seconds;
        let marker = self.marker.clone();
        // shortcut: any interior semicolon might start another statement, use parsed boundaries when available.
        let batch = sql.trim().trim_end_matches(';').contains(';');
        async move {
            tokio::time::timeout(Duration::from_secs(u64::from(timeout_seconds)), async move {
                let mut control = Conn::new(options).await?;
                let info: Option<String> = control.exec_first(
                    "SELECT INFO FROM INFORMATION_SCHEMA.PROCESSLIST WHERE ID = ? AND INFO IS NOT NULL",
                    (id,),
                ).await?;
                // Thread IDs are server-local. A proxy may have routed the control connection elsewhere.
                if !info.is_some_and(|info| info.starts_with(&marker)) {
                    return Err(ConnectError::CancelTarget);
                }
                if batch {
                    control.query_drop(format!("KILL CONNECTION {id}")).await?;
                    Ok(CancelOutcome::Disconnected)
                } else {
                    control.query_drop(format!("KILL QUERY {id}")).await?;
                    Ok(CancelOutcome::Interrupted)
                }
            }).await.map_err(|_| ConnectError::Timeout(timeout_seconds))?
        }
    }

    fn execute<'a>(
        &'a mut self,
        sql: &'a str,
        row_limit: usize,
    ) -> impl Stream<Item = Result<QueryEvent, ConnectError>> + Send + 'a {
        self.query_stream(sql, row_limit, 0, None)
    }

    fn execute_paged<'a>(
        &'a mut self,
        sql: &'a str,
        retained: usize,
        pages: &'a mut tokio::sync::watch::Receiver<PageLimit>,
    ) -> impl Stream<Item = Result<QueryEvent, ConnectError>> + Send + 'a {
        let limit = pages.borrow().rows;
        self.query_stream(sql, limit, retained, Some(pages))
    }
}

impl MySql {
    fn query_stream<'a>(
        &'a mut self,
        sql: &'a str,
        row_limit: usize,
        offset: usize,
        mut pages: Option<&'a mut tokio::sync::watch::Receiver<PageLimit>>,
    ) -> impl Stream<Item = Result<QueryEvent, ConnectError>> + Send + 'a {
        async_stream::try_stream! {
            let started = Instant::now();
            let mut query = self.conn.query_iter(format!("{} {sql}", self.marker)).await?;
            let mut retained = offset;
            let mut page = PageLimit { rows: row_limit, drain: pages.as_ref().is_none_or(|rx| rx.borrow().drain) };
            let mut reported = None;
            let mut ends_with_rows = false;
            while let Some(mut rows) = query.stream::<Row>().await? {
                let columns = rows.columns();
                ends_with_rows = !columns.is_empty();
                if ends_with_rows {
                    yield QueryEvent::Columns(result_columns(&columns));
                } else {
                    yield QueryEvent::AffectedRows(rows.affected_rows());
                    if rows.get_warnings() > 0 {
                        yield QueryEvent::Warnings(rows.get_warnings());
                    }
                }

                let mut batch = Vec::new();
                while let Some(row) = rows.try_next().await? {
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
                        if let Some(rx) = pages.as_mut() {
                            // Wait with the original cursor intact. The owning task can cancel.
                            if rx.changed().await.is_err() {
                                page.drain = true;
                            } else {
                                page = *rx.borrow_and_update();
                            }
                        }
                    }
                    if retained < page.rows {
                        batch.push(result_row(&columns, row));
                        retained += 1;
                        if batch.len() == 128 {
                            yield QueryEvent::Rows(std::mem::take(&mut batch));
                        }
                    }
                }
                if !batch.is_empty() {
                    yield QueryEvent::Rows(batch);
                }
            }
            query.drop_result().await?;
            // shortcut: the driver retains only the last row set's warning count, revisit for script diagnostics.
            if ends_with_rows && self.conn.get_warnings() > 0 {
                yield QueryEvent::Warnings(self.conn.get_warnings());
            }
            yield QueryEvent::Elapsed(started.elapsed());
        }
    }

    fn options(profile: &Profile, password: &str) -> Result<OptsBuilder, ConnectError> {
        let mut url = Self::connection_url(profile)?;
        url.set_query(None);
        let options = Opts::from_url(url.as_str()).map_err(mysql_async::Error::from)?;
        let ssl = match profile.ssl_mode {
            SslMode::Disabled => None,
            SslMode::Preferred | SslMode::Required => Some(
                SslOpts::default()
                    .with_danger_accept_invalid_certs(true)
                    .with_danger_skip_domain_validation(true),
            ),
            SslMode::VerifyCa | SslMode::VerifyIdentity => Some(
                SslOpts::default()
                    .with_danger_skip_domain_validation(profile.ssl_mode == SslMode::VerifyCa)
                    .with_disable_built_in_roots(true)
                    .with_root_certs(
                        rustls_native_certs::load_native_certs()
                            .certs
                            .into_iter()
                            .map(|certificate| certificate.to_vec().into())
                            .collect(),
                    ),
            ),
        };
        let mut options = OptsBuilder::from_opts(options);
        if let Some(Host::Ipv6(address)) = url.host() {
            options = options.ip_or_hostname(address.to_string());
        }
        Ok(options
            .prefer_socket(false)
            .pass(Some(password))
            .ssl_opts(ssl))
    }

    pub(crate) fn connection_url(profile: &Profile) -> Result<Url> {
        profile.validate()?;
        let host = profile.host.trim();
        let host = match host.parse::<Ipv6Addr>() {
            Ok(address) => Host::Ipv6(address),
            Err(_) => Host::parse(host).context("Enter a valid hostname or IP address")?,
        };
        // The URL contains connection settings only. The driver receives the password separately.
        let mut url = Url::parse("mysql://localhost")?;
        url.set_host(Some(&host.to_string()))?;
        url.set_port(Some(profile.port))
            .map_err(|()| anyhow!("Invalid database port"))?;
        url.set_username(&utf8_percent_encode(&profile.user, NON_ALPHANUMERIC).to_string())
            .map_err(|()| anyhow!("Invalid database user"))?;
        if !profile.schema.is_empty() {
            url.set_path(&utf8_percent_encode(&profile.schema, NON_ALPHANUMERIC).to_string());
        }
        url.query_pairs_mut()
            .append_pair("ssl-mode", profile.ssl_mode.as_str());
        Ok(url)
    }
}

async fn with_timeout<T>(
    seconds: u32,
    operation: impl Future<Output = mysql_async::Result<T>>,
) -> Result<T, ConnectError> {
    tokio::time::timeout(Duration::from_secs(u64::from(seconds)), operation)
        .await
        .map_err(|_| ConnectError::Timeout(seconds))?
        .map_err(Into::into)
}

fn result_columns(columns: &[mysql_async::Column]) -> Vec<Column> {
    columns
        .iter()
        .map(|column| Column {
            name: column.name_str().into_owned(),
            type_name: format!("{:?}", column.column_type()),
        })
        .collect()
}

fn result_row(columns: &[mysql_async::Column], mut row: Row) -> Vec<Cell> {
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            decode(
                row.take(index).unwrap_or(Value::NULL),
                column.column_type(),
                column.flags(),
                column.character_set() == 63,
            )
        })
        .collect()
}

fn decode(value: Value, ty: ColumnType, flags: ColumnFlags, binary_collation: bool) -> Cell {
    use ColumnType::*;

    match value {
        Value::NULL => Cell::Null,
        Value::Int(value) if flags.contains(ColumnFlags::UNSIGNED_FLAG) && value >= 0 => {
            Cell::UInt(value as u64)
        }
        Value::Int(value) => Cell::Int(value),
        Value::UInt(value) => Cell::UInt(value),
        Value::Float(value) => Cell::Float(value.into()),
        Value::Double(value) => Cell::Float(value),
        Value::Bytes(bytes) => {
            match ty {
                MYSQL_TYPE_BIT | MYSQL_TYPE_GEOMETRY | MYSQL_TYPE_VECTOR => {
                    return Cell::Bytes(bytes);
                }
                _ => {}
            }
            let value = match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(error) => return Cell::Bytes(error.into_bytes()),
            };
            match ty {
                MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_LONGLONG
                | MYSQL_TYPE_INT24 | MYSQL_TYPE_YEAR
                    if flags.contains(ColumnFlags::UNSIGNED_FLAG) =>
                {
                    value.parse().map_or_else(|_| Cell::Text(value), Cell::UInt)
                }
                MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_LONG | MYSQL_TYPE_LONGLONG
                | MYSQL_TYPE_INT24 | MYSQL_TYPE_YEAR => {
                    value.parse().map_or_else(|_| Cell::Text(value), Cell::Int)
                }
                MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE => value
                    .parse()
                    .map_or_else(|_| Cell::Text(value), Cell::Float),
                MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => Cell::Decimal(value),
                MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => Cell::Date(value),
                MYSQL_TYPE_DATETIME
                | MYSQL_TYPE_TIMESTAMP
                | MYSQL_TYPE_DATETIME2
                | MYSQL_TYPE_TIMESTAMP2 => Cell::DateTime(value),
                MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => Cell::Time(value),
                MYSQL_TYPE_JSON => Cell::Json(value),
                _ if binary_collation => Cell::Bytes(value.into_bytes()),
                _ => Cell::Text(value),
            }
        }
        // COM_QUERY normally supplies temporal values as text, including zero dates and negative times.
        Value::Date(year, month, day, 0, 0, 0, 0) if ty == MYSQL_TYPE_DATE => {
            Cell::Date(format!("{year:04}-{month:02}-{day:02}"))
        }
        Value::Date(year, month, day, hour, minute, second, micros) => Cell::DateTime(format!(
            "{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{micros:06}"
        )),
        Value::Time(negative, days, hours, minutes, seconds, micros) => Cell::Time(format!(
            "{}{:02}:{minutes:02}:{seconds:02}.{micros:06}",
            if negative { "-" } else { "" },
            u64::from(days) * 24 + u64::from(hours)
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn url_round_trips_ipv6_port_and_reserved_characters() {
        let profile = Profile {
            name: "Dolphin dev".into(),
            host: "::1".into(),
            port: 3307,
            user: "user@例%2F".into(),
            schema: "dev/?#%2F".into(),
            ssl_mode: SslMode::VerifyIdentity,
            ..Profile::default()
        };

        let url = MySql::connection_url(&profile).unwrap();
        assert_eq!(url.host_str(), Some("[::1]"));
        assert_eq!(url.password(), None);
        let opts: Opts = MySql::options(&profile, "test%password").unwrap().into();
        assert_eq!(opts.ip_or_hostname(), "::1");
        assert_eq!(opts.tcp_port(), profile.port);
        assert_eq!(opts.user(), Some(profile.user.as_str()));
        assert_eq!(opts.pass(), Some("test%password"));
        assert_eq!(opts.db_name(), Some(profile.schema.as_str()));
        assert!(!opts.ssl_opts().unwrap().skip_domain_validation());
    }

    #[test]
    fn url_rejects_an_invalid_host_and_omits_empty_schema() {
        let mut profile = Profile {
            name: "test".into(),
            user: "developer".into(),
            ..Profile::default()
        };
        let opts: Opts = MySql::options(&profile, "").unwrap().into();
        assert_eq!(opts.db_name(), None);
        profile.host = "localhost/another-host".into();
        assert!(MySql::connection_url(&profile).is_err());
    }

    #[tokio::test]
    async fn handshake_timeout_covers_a_server_that_never_replies() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let profile = Profile {
            name: "stalled".into(),
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            user: "developer".into(),
            timeout_seconds: 1,
            ..Profile::default()
        };
        let result = MySql::test_connection(&profile, "").await;
        assert!(matches!(result, Err(ConnectError::Timeout(1))));
    }
}
