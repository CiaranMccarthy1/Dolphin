use mysql_async::prelude::Queryable;

use super::{ConnectError, MySql, with_timeout};
use crate::db::{Catalog, Object, ObjectKind, Table, TableColumn};

const CATALOG_LIMIT: usize = 50_000;
// Binary names preserve identifier spelling and avoid mixing information_schema collations.
const CATALOG: &str = "
    SELECT BINARY SCHEMA_NAME AS db, BINARY '' AS name, 'schema' AS kind, NULL AS estimate
      FROM information_schema.SCHEMATA
    UNION ALL
    SELECT BINARY TABLE_SCHEMA, BINARY TABLE_NAME,
           IF(TABLE_TYPE IN ('VIEW', 'SYSTEM VIEW'), 'view', 'table'), TABLE_ROWS
      FROM information_schema.TABLES
    UNION ALL
    SELECT BINARY ROUTINE_SCHEMA, BINARY ROUTINE_NAME, LOWER(ROUTINE_TYPE), NULL
      FROM information_schema.ROUTINES
    UNION ALL
    SELECT BINARY TRIGGER_SCHEMA, BINARY TRIGGER_NAME, 'trigger', NULL
      FROM information_schema.TRIGGERS
    UNION ALL
    SELECT BINARY EVENT_SCHEMA, BINARY EVENT_NAME, 'event', NULL
      FROM information_schema.EVENTS
    ORDER BY db, kind, name LIMIT 50001";

const COLUMNS: &str = "
    SELECT c.COLUMN_NAME, c.COLUMN_TYPE,
           EXISTS (SELECT 1 FROM information_schema.KEY_COLUMN_USAGE k
                   WHERE k.TABLE_SCHEMA = c.TABLE_SCHEMA AND k.TABLE_NAME = c.TABLE_NAME
                     AND BINARY k.TABLE_SCHEMA = BINARY c.TABLE_SCHEMA
                     AND BINARY k.TABLE_NAME = BINARY c.TABLE_NAME
                     AND k.COLUMN_NAME = c.COLUMN_NAME AND k.CONSTRAINT_NAME = 'PRIMARY'),
           EXISTS (SELECT 1 FROM information_schema.KEY_COLUMN_USAGE k
                   WHERE k.TABLE_SCHEMA = c.TABLE_SCHEMA AND k.TABLE_NAME = c.TABLE_NAME
                     AND BINARY k.TABLE_SCHEMA = BINARY c.TABLE_SCHEMA
                     AND BINARY k.TABLE_NAME = BINARY c.TABLE_NAME
                     AND k.COLUMN_NAME = c.COLUMN_NAME AND k.REFERENCED_TABLE_NAME IS NOT NULL),
           EXISTS (SELECT 1 FROM information_schema.STATISTICS s
                   WHERE s.TABLE_SCHEMA = c.TABLE_SCHEMA AND s.TABLE_NAME = c.TABLE_NAME
                     AND BINARY s.TABLE_SCHEMA = BINARY c.TABLE_SCHEMA
                     AND BINARY s.TABLE_NAME = BINARY c.TABLE_NAME
                     AND s.COLUMN_NAME = c.COLUMN_NAME)
      FROM information_schema.COLUMNS c
     WHERE c.TABLE_SCHEMA = ? AND c.TABLE_NAME = ?
       AND BINARY c.TABLE_SCHEMA = BINARY ? AND BINARY c.TABLE_NAME = BINARY ?
     ORDER BY c.ORDINAL_POSITION LIMIT 4097";

impl MySql {
    pub(super) async fn load_catalog(&mut self) -> Result<Catalog, ConnectError> {
        tracing::debug!(target: "dolphin::catalog", "Loading schema catalog");
        let rows: Vec<(String, String, String, Option<u64>)> =
            with_timeout(self.timeout_seconds, async {
                // MySQL can write thousands of statistics entries during a cold catalog read.
                let expiry: Option<(String, u64)> = self.conn.query_first(
                    "SHOW SESSION VARIABLES WHERE Variable_name = 'information_schema_stats_expiry'",
                ).await?;
                let previous = expiry.map(|(_, value)| value).filter(|value| *value != 0);
                if previous.is_some() {
                    self.conn.query_drop("SET SESSION information_schema_stats_expiry = 0").await?;
                }
                let rows = self.conn.query(CATALOG).await;
                if let Some(value) = previous {
                    self.conn.query_drop(format!("SET SESSION information_schema_stats_expiry = {value}")).await?;
                }
                rows
            }).await?;
        let mut catalog = Catalog {
            limited: rows.len() > CATALOG_LIMIT,
            ..Catalog::default()
        };
        for (schema, name, kind, estimated_rows) in rows.into_iter().take(CATALOG_LIMIT) {
            let objects = catalog.schemas.entry(schema).or_default();
            let kind = match kind.as_str() {
                "table" => ObjectKind::Table,
                "view" => ObjectKind::View,
                "procedure" | "function" => ObjectKind::Routine,
                "trigger" => ObjectKind::Trigger,
                "event" => ObjectKind::Event,
                _ => continue,
            };
            objects.push(Object {
                name,
                kind,
                estimated_rows,
            });
        }
        Ok(catalog)
    }

    pub(super) async fn load_columns(
        &mut self,
        table: &Table,
    ) -> Result<Vec<TableColumn>, ConnectError> {
        tracing::debug!(target: "dolphin::catalog", "Loading table columns");
        let rows: Vec<(String, String, bool, bool, bool)> = with_timeout(
            self.timeout_seconds,
            self.conn.exec(
                COLUMNS,
                (&table.schema, &table.name, &table.schema, &table.name),
            ),
        )
        .await?;
        if rows.len() > 4096 {
            return Err(anyhow::anyhow!("Column metadata exceeded 4096 rows.").into());
        }
        Ok(rows
            .into_iter()
            .map(|(name, sql_type, primary, foreign, indexed)| TableColumn {
                name,
                sql_type,
                primary,
                foreign,
                indexed,
            })
            .collect())
    }
}
