use std::fmt::Write as _;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use futures_util::{Stream, TryStreamExt};
use tokio::sync::{oneshot, watch};
use tokio_postgres::config::SslMode as PgSsl;
use tokio_postgres::types::{Format, IsNull, ToSql, Type};
use tokio_postgres::{Client, Config, GenericClient, SimpleQueryMessage};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::storage::{Engine, Profile, SslMode};

use super::inspector::{IndexPart, Trigger};
use super::ssh::{Tunnel, hostname};
use super::*;

pub struct PostgreSql {
    client: Client,
    task: tokio::task::JoinHandle<()>,
    config: Config,
    tls: MakeRustlsConnect,
    timeout: u32,
    canceled: Arc<AtomicBool>,
    tunnel: Option<Tunnel>,
}

impl Drop for PostgreSql {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn error(error: tokio_postgres::Error) -> ConnectError {
    if error.is_closed() {
        ConnectError::Disconnected("The PostgreSQL connection closed.".into())
    } else if let Some(db) = error.as_db_error() {
        anyhow::anyhow!("PostgreSQL {}: {}", db.code().code(), db.message()).into()
    } else {
        anyhow::Error::new(error).context("PostgreSQL").into()
    }
}

fn text(cell: &Cell) -> Option<String> {
    Some(match cell {
        Cell::Null => return None,
        Cell::Int(value) => value.to_string(),
        Cell::UInt(value) => value.to_string(),
        Cell::Float(value) if value.is_infinite() => if value.is_sign_negative() {
            "-Infinity"
        } else {
            "Infinity"
        }
        .into(),
        Cell::Float(value) => value.to_string(),
        Cell::Bytes(bytes) => {
            let mut out = String::from(r"\x");
            for byte in bytes {
                let _ = write!(out, "{byte:02x}");
            }
            out
        }
        Cell::Text(value)
        | Cell::Date(value)
        | Cell::Time(value)
        | Cell::DateTime(value)
        | Cell::Decimal(value)
        | Cell::Json(value) => value.clone(),
    })
}

#[derive(Debug)]
struct Parameter(Option<String>);

impl ToSql for Parameter {
    fn to_sql(
        &self,
        _: &Type,
        out: &mut tokio_postgres::types::private::BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        if let Some(text) = &self.0 {
            out.extend_from_slice(text.as_bytes());
            Ok(IsNull::No)
        } else {
            Ok(IsNull::Yes)
        }
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn encode_format(&self, _: &Type) -> Format {
        Format::Text
    }

    tokio_postgres::types::to_sql_checked!();
}

fn cell(ty: &str, value: Option<&str>) -> Cell {
    let Some(value) = value else {
        return Cell::Null;
    };
    let fallback = || Cell::Text(value.into());
    match ty {
        "int2" | "int4" | "int8" => value.parse().map(Cell::Int).unwrap_or_else(|_| fallback()),
        "oid" => value.parse().map(Cell::UInt).unwrap_or_else(|_| fallback()),
        "float4" | "float8" => value
            .parse()
            .map(Cell::Float)
            .unwrap_or_else(|_| fallback()),
        "numeric" => Cell::Decimal(value.into()),
        "date" => Cell::Date(value.into()),
        "time" | "timetz" => Cell::Time(value.into()),
        "timestamp" | "timestamptz" => Cell::DateTime(value.into()),
        "json" | "jsonb" => Cell::Json(value.into()),
        "bytea" => value
            .strip_prefix(r"\x")
            .filter(|hex| hex.len() % 2 == 0 && hex.is_ascii())
            .and_then(|hex| {
                (0..hex.len())
                    .step_by(2)
                    .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).ok())
                    .collect::<Option<Vec<_>>>()
            })
            .map(Cell::Bytes)
            .unwrap_or_else(fallback),
        _ => fallback(),
    }
}

async fn foreign_keys(
    client: &impl GenericClient,
    schema: &str,
    oid: Option<u32>,
    limit: i64,
) -> Result<SchemaForeignKeys, ConnectError> {
    let action = |code: &str| {
        match code {
            "r" => "RESTRICT",
            "c" => "CASCADE",
            "n" => "SET NULL",
            "d" => "SET DEFAULT",
            _ => "NO ACTION",
        }
        .to_owned()
    };
    Ok(client.query(
        "SELECT src.relname, k.conname, a.attname, n.nspname, c.relname, b.attname, k.confupdtype::text, k.confdeltype::text
         FROM pg_constraint k
         JOIN pg_class src ON src.oid=k.conrelid JOIN pg_namespace ns ON ns.oid=src.relnamespace
         JOIN pg_class c ON c.oid=k.confrelid JOIN pg_namespace n ON n.oid=c.relnamespace
         CROSS JOIN LATERAL unnest(k.conkey,k.confkey) WITH ORDINALITY AS p(src,dst,position)
         JOIN pg_attribute a ON a.attrelid=k.conrelid AND a.attnum=p.src
         JOIN pg_attribute b ON b.attrelid=k.confrelid AND b.attnum=p.dst
         WHERE ns.nspname=$1 AND ($2::oid IS NULL OR k.conrelid=$2) AND k.contype='f'
           AND ($2 IS NOT NULL OR has_table_privilege(k.conrelid, 'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER'))
         ORDER BY src.relname,k.conname,p.position LIMIT $3", &[&schema, &oid, &limit],
    ).await.map_err(error)?.into_iter().map(|row| (row.get(0), ForeignKey {
        name: row.get(1), column: row.get(2), target: Table { schema: row.get(3), name: row.get(4) },
        target_column: row.get(5), on_update: action(row.get(6)), on_delete: action(row.get(7)),
    })).collect())
}

async fn inspect(client: &impl GenericClient, table: &Table) -> Result<Inspection, ConnectError> {
    let relation = client
        .query_one(
            "SELECT c.oid, c.relkind::text,
                CASE WHEN c.relkind IN ('v','m') THEN pg_get_viewdef(c.oid, true) END,
                c.relispartition, pg_get_partkeydef(c.oid), c.relpersistence::text
         FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE n.nspname=$1 AND c.relname=$2",
            &[&table.schema, &table.name],
        )
        .await
        .map_err(error)?;
    let oid: u32 = relation.get(0);
    let kind: &str = relation.get(1);
    let columns: Vec<_> = client
        .query(
            "SELECT a.attname, format_type(a.atttypid,a.atttypmod), NOT a.attnotnull,
                CASE WHEN a.attgenerated='' THEN pg_get_expr(d.adbin,d.adrelid) END,
                EXISTS (SELECT 1 FROM pg_index i WHERE i.indrelid=a.attrelid AND i.indisprimary
                        AND a.attnum=ANY(i.indkey)),
                a.attidentity::text, col_description(a.attrelid,a.attnum),
                CASE WHEN a.attgenerated<>'' THEN pg_get_expr(d.adbin,d.adrelid) END,
                a.attgenerated::text
         FROM pg_attribute a LEFT JOIN pg_attrdef d ON d.adrelid=a.attrelid AND d.adnum=a.attnum
         WHERE a.attrelid=$1 AND a.attnum>0 AND NOT a.attisdropped ORDER BY a.attnum",
            &[&oid],
        )
        .await
        .map_err(error)?
        .into_iter()
        .map(|row| ColumnInfo {
            name: row.get(0),
            sql_type: row.get(1),
            nullable: row.get(2),
            default: row.get(3),
            key: if row.get(4) {
                "PRI".into()
            } else {
                String::new()
            },
            extra: match row.get::<_, &str>(5) {
                "a" => "IDENTITY ALWAYS".into(),
                "d" => "IDENTITY BY DEFAULT".into(),
                _ => match row.get::<_, &str>(8) {
                    "s" => "STORED".into(),
                    "v" => "VIRTUAL".into(),
                    _ => String::new(),
                },
            },
            comment: row.get::<_, Option<String>>(6).unwrap_or_default(),
            generation: row.get::<_, Option<String>>(7).unwrap_or_default(),
        })
        .collect();
    let indexes = client.query(
        "SELECT c.relname, i.indisunique AND i.indisvalid AND i.indimmediate
                AND i.indpred IS NULL AND i.indexprs IS NULL, k.position::bigint,
                a.attname, am.amname
         FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid JOIN pg_am am ON am.oid=c.relam
         CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(attnum,position)
         LEFT JOIN pg_attribute a ON a.attrelid=i.indrelid AND a.attnum=k.attnum
         WHERE i.indrelid=$1 AND k.position<=i.indnkeyatts ORDER BY i.indisprimary DESC,c.relname,k.position", &[&oid],
    ).await.map_err(error)?.into_iter().map(|row| IndexPart {
        name: row.get(0), unique: row.get(1), position: row.get::<_, i64>(2) as u64,
        column: row.get(3), prefix: None, direction: None, kind: row.get(4),
    }).collect();
    let foreign_keys = foreign_keys(client, &table.schema, Some(oid), i64::MAX)
        .await?
        .into_iter()
        .map(|(_, key)| key)
        .collect();
    let triggers = client.query(
        "SELECT tgname, pg_get_triggerdef(oid, true) FROM pg_trigger WHERE tgrelid=$1 AND NOT tgisinternal ORDER BY tgname",
        &[&oid],
    ).await.map_err(error)?.into_iter().map(|row| Trigger {
        name: row.get(0), body: row.get(1), timing: String::new(), event: String::new(),
    }).collect();
    let ddl = if let Some(view) = relation.get::<_, Option<String>>(2) {
        Ok(format!(
            "CREATE {}VIEW {} AS\n{view}",
            if kind == "m" { "MATERIALIZED " } else { "" },
            table_name(Engine::PostgreSql, table)
        ))
    } else if matches!(kind, "r" | "p") && !relation.get::<_, bool>(3) {
        let constraints = client
            .query(
                "SELECT conname, pg_get_constraintdef(oid, true) FROM pg_constraint
             WHERE conrelid=$1 AND conparentid=0 AND contype <> 'n' ORDER BY conname",
                &[&oid],
            )
            .await
            .map_err(error)?;
        let mut definitions: Vec<_> = columns
            .iter()
            .map(|column| {
                let mut definition = format!(
                    "{} {}",
                    Engine::PostgreSql.quote(&column.name),
                    column.sql_type
                );
                if !column.nullable {
                    definition.push_str(" NOT NULL");
                }
                if let Some(default) = &column.default {
                    let _ = write!(definition, " DEFAULT {default}");
                }
                if !column.generation.is_empty() {
                    let _ = write!(
                        definition,
                        " GENERATED ALWAYS AS ({}) {}",
                        column.generation, column.extra
                    );
                } else if let Some(identity) = column.extra.strip_prefix("IDENTITY ") {
                    let _ = write!(definition, " GENERATED {identity} AS IDENTITY");
                }
                definition
            })
            .collect();
        definitions.extend(constraints.iter().map(|constraint| {
            format!(
                "CONSTRAINT {} {}",
                Engine::PostgreSql.quote(constraint.get(0)),
                constraint.get::<_, &str>(1)
            )
        }));
        let persistence = match relation.get::<_, &str>(5) {
            "u" => "UNLOGGED ",
            "t" => "TEMPORARY ",
            _ => "",
        };
        let partition = relation
            .get::<_, Option<String>>(4)
            .map_or_else(String::new, |key| format!(" PARTITION BY {key}"));
        let target = table_name(Engine::PostgreSql, table);
        Ok(format!(
            "CREATE {persistence}TABLE {target} (\n    {}\n){partition};",
            definitions.join(",\n    ")
        ))
    } else {
        Err("Definition unavailable for PostgreSQL foreign tables and child partitions.".into())
    };
    Ok(Inspection {
        engine_kind: Engine::PostgreSql,
        editable: matches!(kind, "r" | "p"),
        engine: Some("PostgreSQL".into()),
        columns,
        indexes,
        foreign_keys,
        ddl,
        triggers,
    })
}

impl PostgreSql {
    async fn open(
        config: Config,
        tls: MakeRustlsConnect,
        timeout: u32,
    ) -> Result<Self, ConnectError> {
        let (client, connection) = tokio::time::timeout(
            Duration::from_secs(timeout.into()),
            config.connect(tls.clone()),
        )
        .await
        .map_err(|_| ConnectError::Timeout(timeout))?
        .map_err(error)?;
        let task = tokio::spawn(async move {
            if let Err(error) = connection.await {
                tracing::debug!(%error, "PostgreSQL connection closed");
            }
        });
        Ok(Self {
            client,
            task,
            config,
            tls,
            timeout,
            canceled: Arc::default(),
            tunnel: None,
        })
    }

    fn stream<'a>(
        &'a self,
        sql: &'a str,
    ) -> impl Stream<Item = Result<QueryEvent, ConnectError>> + Send + 'a {
        async_stream::try_stream! {
            let mut at = 0;
            while at < sql.len() {
                let (kind, end) = super::lex::dialect_token(sql, at, Engine::PostgreSql);
                if !matches!(kind, super::lex::Token::Space | super::lex::Token::Comment) {
                    if sql[at..end].eq_ignore_ascii_case("copy") {
                        Err(anyhow::anyhow!("COPY uses a separate PostgreSQL protocol. Run COPY with psql."))?;
                    }
                    break;
                }
                at = end;
            }
            let statement = self.client.prepare(sql).await.map_err(error)?;
            let types: Vec<_> = statement.columns().iter().map(|col| col.type_().name()).collect();
            if self.canceled.load(Ordering::Relaxed) {
                return;
            }
            let raw = self.client.simple_query_raw(sql).await.map_err(error)?;
            let mut stream = std::pin::pin!(raw);
            let mut batch = Vec::with_capacity(128);
            let mut has_columns = false;
            while let Some(message) = stream.try_next().await.map_err(error)? {
                match message {
                    SimpleQueryMessage::RowDescription(columns) => {
                        has_columns = true;
                        yield QueryEvent::Columns(columns.iter().enumerate().map(|(index, column)| Column {
                            name: column.name().into(), type_name: types.get(index).copied().unwrap_or("").into(),
                        }).collect());
                    }
                    SimpleQueryMessage::Row(row) => {
                        batch.push((0..row.len()).map(|index| {
                            cell(types.get(index).copied().unwrap_or(""), row.get(index))
                        }).collect());
                        if batch.len() == 128 {
                            yield QueryEvent::Rows(std::mem::take(&mut batch));
                        }
                    }
                    SimpleQueryMessage::CommandComplete(count) => {
                        if !batch.is_empty() {
                            yield QueryEvent::Rows(std::mem::take(&mut batch));
                        }
                        if !has_columns {
                            yield QueryEvent::AffectedRows(count);
                        }
                        has_columns = false;
                    }
                    _ => {}
                }
            }
        }
    }
}

impl DbBackend for PostgreSql {
    type ConnectionError = ConnectError;

    async fn connect(profile: &Profile, password: &str) -> Result<Self, ConnectError> {
        profile.validate()?;
        let host = if profile.ssh.is_some() {
            hostname(crate::storage::ssh_host(&profile.host)?)
        } else {
            profile.host.clone()
        };
        let mut config = Config::new();
        config
            .host(&host)
            .user(&profile.user)
            .dbname(&profile.database)
            .password(password)
            .application_name("Dolphin")
            .options("-c bytea_output=hex")
            .ssl_mode(match profile.ssl_mode {
                SslMode::Disabled => PgSsl::Disable,
                SslMode::Preferred => PgSsl::Prefer,
                SslMode::VerifyIdentity => PgSsl::Require,
                _ => {
                    return Err(anyhow::anyhow!(
                        "Choose DISABLED, PREFERRED or VERIFY_IDENTITY for PostgreSQL."
                    )
                    .into());
                }
            });
        let mut roots = rustls::RootCertStore::empty();
        if profile.ssl_mode != SslMode::Disabled {
            let certificates = rustls_native_certs::load_native_certs();
            roots.add_parsable_certificates(certificates.certs);
        }
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(anyhow::Error::from)?
        .with_root_certificates(roots)
        .with_no_client_auth();
        let tunnel = Tunnel::start(profile).await?;
        if let Some(tunnel) = &tunnel {
            config
                .hostaddr(std::net::Ipv4Addr::LOCALHOST.into())
                .port(tunnel.port);
        } else {
            config.port(profile.port);
        }
        let mut connection =
            Self::open(config, MakeRustlsConnect::new(tls), profile.timeout_seconds).await?;
        connection.tunnel = tunnel;
        if !profile.schema.is_empty() {
            connection.use_schema(&profile.schema).await?;
        }
        Ok(connection)
    }

    async fn disconnect(self) -> Result<(), ConnectError> {
        Ok(())
    }

    async fn ping(&mut self) -> Result<(), ConnectError> {
        if let Some(tunnel) = &mut self.tunnel {
            tunnel
                .check()
                .map_err(|error| ConnectError::Disconnected(error.to_string()))?;
        }
        tokio::time::timeout(
            Duration::from_secs(self.timeout.into()),
            self.client.simple_query("SELECT 1"),
        )
        .await
        .map_err(|_| ConnectError::Timeout(self.timeout))?
        .map_err(error)?;
        Ok(())
    }

    async fn server_version(&mut self) -> Result<String, ConnectError> {
        let row = self
            .client
            .query_one(
                "SELECT 'PostgreSQL ' || current_setting('server_version')",
                &[],
            )
            .await
            .map_err(error)?;
        Ok(row.get(0))
    }

    async fn use_schema(&mut self, schema: &str) -> Result<(), ConnectError> {
        let exists: bool = self
            .client
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM pg_namespace WHERE nspname=$1)",
                &[&schema],
            )
            .await
            .map_err(error)?
            .get(0);
        if !exists {
            return Err(anyhow::anyhow!("PostgreSQL schema {schema} does not exist.").into());
        }
        self.client
            .query_one(
                "SELECT set_config('search_path', $1, false)",
                &[&Engine::PostgreSql.quote(schema)],
            )
            .await
            .map_err(error)?;
        Ok(())
    }

    async fn catalog(&mut self) -> Result<Catalog, ConnectError> {
        let mut catalog = Catalog::default();
        let rows = self.client.query(
            "SELECT n.nspname, o.name, o.kind, o.estimate
             FROM pg_namespace n LEFT JOIN LATERAL (
                 SELECT relname AS name, relkind::text AS kind, greatest(reltuples,0)::bigint AS estimate
                 FROM pg_class WHERE relnamespace=n.oid AND relkind IN ('r','p','v','m','f')
                 UNION ALL SELECT DISTINCT proname, 'routine', NULL::bigint FROM pg_proc WHERE pronamespace=n.oid
                 UNION ALL SELECT DISTINCT t.tgname, 'trigger', NULL::bigint FROM pg_trigger t
                   JOIN pg_class c ON c.oid=t.tgrelid WHERE c.relnamespace=n.oid AND NOT t.tgisinternal
             ) o ON true WHERE n.nspname NOT LIKE 'pg_%' AND n.nspname <> 'information_schema'
               AND has_schema_privilege(n.oid, 'USAGE') ORDER BY n.nspname,o.name,o.kind LIMIT 10001", &[],
        ).await.map_err(error)?;
        catalog.limited = rows.len() > 10000;
        for row in rows.into_iter().take(10000) {
            let objects = catalog.schemas.entry(row.get(0)).or_default();
            if let Some(name) = row.get::<_, Option<String>>(1) {
                let kind = match row.get::<_, &str>(2) {
                    "v" | "m" => ObjectKind::View,
                    "routine" => ObjectKind::Routine,
                    "trigger" => ObjectKind::Trigger,
                    _ => ObjectKind::Table,
                };
                objects.push(Object {
                    name,
                    kind,
                    estimated_rows: row.get::<_, Option<i64>>(3).map(|count| count as u64),
                });
            }
        }
        Ok(catalog)
    }

    async fn columns(&mut self, table: &Table) -> Result<Vec<TableColumn>, ConnectError> {
        Ok(table_columns(self.inspect(table).await?))
    }

    async fn schema_foreign_keys(
        &mut self,
        schema: &str,
    ) -> Result<SchemaForeignKeys, ConnectError> {
        foreign_keys(&self.client, schema, None, DIAGRAM_KEYS_LIMIT as i64 + 1).await
    }

    async fn inspect(&mut self, table: &Table) -> Result<Inspection, ConnectError> {
        inspect(&self.client, table).await
    }

    async fn page(
        &mut self,
        table: &Table,
        request: &PageRequest,
    ) -> Result<DataPage, ConnectError> {
        let settings = self.client.query_one("SELECT current_setting('TimeZone'), current_setting('DateStyle'), current_setting('bytea_output')", &[]).await.map_err(error)?;
        let mut columns = Vec::new();
        let mut rows = Vec::new();
        let sql = page_sql(Engine::PostgreSql, table, request);
        let mut stream = std::pin::pin!(self.stream(&sql));
        while let Some(event) = stream.try_next().await? {
            match event {
                QueryEvent::Columns(value) => columns = value,
                QueryEvent::Rows(value) => rows.extend(value),
                _ => {}
            }
        }
        let more = rows.len() > request.limit;
        rows.truncate(request.limit);
        Ok(DataPage {
            context: EditContext {
                time_zone: settings.get(0),
                sql_mode: format!(
                    "{}\n{}",
                    settings.get::<_, &str>(1),
                    settings.get::<_, &str>(2)
                ),
            },
            columns,
            rows,
            more,
        })
    }

    async fn apply_edits(
        &mut self,
        plan: EditPlan,
        mut cancel: oneshot::Receiver<()>,
    ) -> Result<usize, ConnectError> {
        let mut connection = tokio::select! {
            biased;
            _ = &mut cancel => return Err(ConnectError::EditCanceled),
            result = Self::open(self.config.clone(), self.tls.clone(), self.timeout) => result?,
        };
        let tx = connection.client.transaction().await.map_err(error)?;
        let write = async {
            let target = table_name(Engine::PostgreSql, &plan.table);
            tx.batch_execute(&format!("LOCK TABLE {target} IN ROW EXCLUSIVE MODE"))
                .await
                .map_err(error)?;
            plan.check(&inspect(&tx, &plan.table).await?)?;
            let (date_style, bytea_output) = plan
                .context
                .sql_mode
                .split_once('\n')
                .ok_or_else(|| anyhow::anyhow!("Reload the page before editing."))?;
            tx.query_one("SELECT set_config('TimeZone',$1,true),set_config('DateStyle',$2,true),set_config('bytea_output',$3,true)",
                &[&plan.context.time_zone, &date_style, &bytea_output]).await.map_err(error)?;
            let mut count = 0;
            for statement in &plan.statements {
                let params: Vec<_> = statement
                    .params
                    .iter()
                    .map(|cell| Parameter(text(cell)))
                    .collect();
                let refs: Vec<&(dyn ToSql + Sync)> =
                    params.iter().map(|param| param as _).collect();
                let affected = tx.execute(&statement.sql, &refs).await.map_err(error)?;
                ensure_edit_count(affected, statement.existing_row)?;
                count += affected as usize;
            }
            Ok::<_, ConnectError>(count)
        };
        let count = tokio::select! {
            biased;
            _ = &mut cancel => return Err(ConnectError::EditCanceled),
            result = write => result?,
        };
        check_edit_cancel(&mut cancel)?;
        tx.commit().await.map_err(|failure| {
            if failure.as_db_error().is_some() {
                error(failure)
            } else {
                ConnectError::EditOutcomeUnknown(failure.to_string())
            }
        })?;
        Ok(count)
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
        let limit = pages.borrow().rows;
        paginate(self.stream(sql), limit, retained, Some(pages))
    }

    fn cancel(
        &self,
        _: &str,
    ) -> impl Future<Output = Result<CancelOutcome, ConnectError>> + Send + 'static {
        let token = self.client.cancel_token();
        let tls = self.tls.clone();
        let canceled = self.canceled.clone();
        async move {
            canceled.store(true, Ordering::Relaxed);
            token.cancel_query(tls).await.map_err(error)?;
            Ok(CancelOutcome::Interrupted)
        }
    }
}
