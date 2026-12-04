use futures_util::TryStreamExt;
use mysql_async::{Row, prelude::Queryable};

use crate::db::inspector::{
    ColumnInfo, DataPage, EditContext, ForeignKey, IndexPart, Inspection, PageRequest, Trigger,
};
use crate::db::lex::{Token, token_in_mode};
use crate::db::{Table, quote_identifier};

use super::{ConnectError, MySql, result_columns, result_row, with_timeout};

pub(super) const COLUMNS: &str = "
    SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE = 'YES', COLUMN_DEFAULT,
           COLUMN_KEY, EXTRA, COLUMN_COMMENT, COALESCE(GENERATION_EXPRESSION, '')
    FROM information_schema.COLUMNS
    WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
      AND BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?
    ORDER BY ORDINAL_POSITION LIMIT 4097";

pub(super) const INDEXES: &str = "
    SELECT INDEX_NAME, NON_UNIQUE = 0, SEQ_IN_INDEX, COLUMN_NAME, SUB_PART, COLLATION, INDEX_TYPE
    FROM information_schema.STATISTICS
    WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
      AND BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?
    ORDER BY INDEX_NAME <> 'PRIMARY', INDEX_NAME, SEQ_IN_INDEX LIMIT 4097";

pub(super) const ENGINE: &str = "
    SELECT ENGINE FROM information_schema.TABLES
    WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
      AND BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?";
const FOREIGN_KEYS: &str = "
    SELECT k.TABLE_NAME, k.CONSTRAINT_NAME, k.COLUMN_NAME, k.REFERENCED_TABLE_SCHEMA,
           k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME,
           r.UPDATE_RULE, r.DELETE_RULE
    FROM information_schema.KEY_COLUMN_USAGE k
    JOIN information_schema.REFERENTIAL_CONSTRAINTS r
      ON BINARY r.CONSTRAINT_SCHEMA = BINARY k.CONSTRAINT_SCHEMA
     AND BINARY r.CONSTRAINT_NAME = BINARY k.CONSTRAINT_NAME
     AND BINARY r.TABLE_NAME = BINARY k.TABLE_NAME
    WHERE k.TABLE_SCHEMA = ? AND BINARY k.TABLE_SCHEMA = BINARY ?
      AND (? IS NULL OR BINARY k.TABLE_NAME = BINARY ?)
      AND k.REFERENCED_TABLE_NAME IS NOT NULL
    ORDER BY BINARY k.TABLE_NAME, BINARY k.CONSTRAINT_NAME, k.ORDINAL_POSITION LIMIT ?";

const TRIGGERS: &str = "
    SELECT TRIGGER_NAME, ACTION_TIMING, EVENT_MANIPULATION, ACTION_STATEMENT
    FROM information_schema.TRIGGERS
    WHERE EVENT_OBJECT_SCHEMA = ? AND EVENT_OBJECT_TABLE = ?
      AND BINARY EVENT_OBJECT_SCHEMA = BINARY ? AND BINARY EVENT_OBJECT_TABLE = BINARY ?
    ORDER BY EVENT_MANIPULATION, ACTION_TIMING, ACTION_ORDER LIMIT 4097";

impl MySql {
    pub(super) async fn load_foreign_keys(
        &mut self,
        schema: &str,
        table: Option<&str>,
        limit: usize,
    ) -> Result<crate::db::SchemaForeignKeys, ConnectError> {
        with_timeout(
            self.timeout_seconds,
            self.conn.exec_map(
                FOREIGN_KEYS,
                (schema, schema, table, table, limit),
                |(source, name, column, schema, target, target_column, on_update, on_delete)| {
                    (
                        source,
                        ForeignKey {
                            name,
                            column,
                            target: Table {
                                schema,
                                name: target,
                            },
                            target_column,
                            on_update,
                            on_delete,
                        },
                    )
                },
            ),
        )
        .await
    }

    pub(super) async fn inspect_table(
        &mut self,
        table: &Table,
    ) -> Result<Inspection, ConnectError> {
        let params = (&table.schema, &table.name, &table.schema, &table.name);
        let timeout = self.timeout_seconds;
        let (engine, columns, indexes) =
            with_timeout(timeout, table_layout(&mut self.conn, table)).await?;
        let foreign_keys: Vec<_> = self
            .load_foreign_keys(&table.schema, Some(&table.name), 4097)
            .await?
            .into_iter()
            .map(|(_, key)| key)
            .collect();
        let conn = &mut self.conn;
        let triggers = with_timeout(
            timeout,
            conn.exec_map(TRIGGERS, params, |(name, timing, event, body)| Trigger {
                name,
                timing,
                event,
                body,
            }),
        )
        .await?;
        let ddl = match with_timeout(
            timeout,
            conn.query_first::<Row, _>(format!("SHOW CREATE TABLE {}", qualified(table))),
        )
        .await
        {
            Ok(row) => row
                .and_then(|row| row.get::<String, _>(1))
                .ok_or_else(|| "The server returned no table definition.".into()),
            Err(error @ ConnectError::Server { .. }) if !error.connection_lost() => {
                Err(error.to_string())
            }
            Err(error) => return Err(error),
        };
        if [
            columns.len(),
            indexes.len(),
            foreign_keys.len(),
            triggers.len(),
        ]
        .into_iter()
        .any(|count| count > 4096)
        {
            return Err(
                anyhow::anyhow!("Table metadata exceeded 4096 entries in one section.").into(),
            );
        }
        Ok(Inspection {
            engine_kind: crate::storage::Engine::MySql,
            editable: true,
            columns,
            engine,
            indexes,
            foreign_keys,
            ddl,
            triggers,
        })
    }

    pub(super) async fn load_page(
        &mut self,
        table: &Table,
        request: &PageRequest,
    ) -> Result<DataPage, ConnectError> {
        let limit = request.limit.clamp(1, 1000);
        let conn = &mut self.conn;
        let timeout = self.timeout_seconds;
        tokio::time::timeout(std::time::Duration::from_secs(u64::from(timeout)), async {
            let (time_zone, sql_mode): (String, String) = conn
                .query_first("SELECT @@SESSION.time_zone, @@SESSION.sql_mode")
                .await?
                .ok_or_else(|| {
                    anyhow::anyhow!("The server did not report its session settings.")
                })?;
            let context = EditContext {
                time_zone,
                sql_mode,
            };
            let projected = if request.columns.is_empty() {
                "*".into()
            } else {
                request
                    .columns
                    .iter()
                    .map(|name| quote_identifier(name))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let filter = request.filter.trim();
            let mut sql = format!("SELECT {projected} FROM {}", qualified(table));
            if !filter.is_empty() {
                validate_filter(filter, &context.sql_mode)?;
                sql.push_str(&format!(" WHERE (\n{filter}\n)"));
            }
            let mut order = Vec::new();
            if let Some((name, descending)) = &request.sort {
                order.push(format!(
                    "{} {}",
                    quote_identifier(name),
                    if *descending { "DESC" } else { "ASC" }
                ));
            }
            order.extend(
                request
                    .key
                    .iter()
                    .filter(|name| request.sort.as_ref().is_none_or(|(sort, _)| sort != *name))
                    .map(|name| quote_identifier(name)),
            );
            if !order.is_empty() {
                sql.push_str(&format!(" ORDER BY {}", order.join(", ")));
            }
            sql.push_str(" LIMIT ? OFFSET ?");

            let mut query = conn
                .exec_iter(sql, (limit as u64 + 1, request.offset as u64))
                .await?;
            let mut page = DataPage {
                context,
                columns: Vec::new(),
                rows: Vec::new(),
                more: false,
            };
            if let Some(mut rows) = query.stream::<Row>().await? {
                let columns = rows.columns();
                page.columns = result_columns(&columns);
                while let Some(row) = rows.try_next().await? {
                    if page.rows.len() == limit {
                        page.more = true;
                        break;
                    }
                    page.rows.push(result_row(&columns, row));
                }
            }
            query.drop_result().await?;
            Ok(page)
        })
        .await
        .map_err(|_| ConnectError::Timeout(timeout))?
    }
}

pub(super) async fn table_layout(
    conn: &mut mysql_async::Conn,
    table: &Table,
) -> mysql_async::Result<(Option<String>, Vec<ColumnInfo>, Vec<IndexPart>)> {
    let params = (&table.schema, &table.name, &table.schema, &table.name);
    let engine = conn
        .exec_first::<Option<String>, _, _>(ENGINE, params)
        .await?
        .flatten();
    let columns = conn
        .exec_map(
            COLUMNS,
            params,
            |(name, sql_type, nullable, default, key, extra, comment, generation)| ColumnInfo {
                name,
                sql_type,
                nullable,
                default,
                key,
                extra,
                comment,
                generation,
            },
        )
        .await?;
    let indexes = conn
        .exec_map(
            INDEXES,
            params,
            |(name, unique, position, column, prefix, direction, kind)| IndexPart {
                name,
                unique,
                position,
                column,
                prefix,
                direction,
                kind,
            },
        )
        .await?;
    Ok((engine, columns, indexes))
}

pub(super) fn qualified(table: &Table) -> String {
    format!(
        "{}.{}",
        quote_identifier(&table.schema),
        quote_identifier(&table.name)
    )
}

fn validate_filter(filter: &str, mode: &str) -> anyhow::Result<()> {
    let enabled = |flag| mode.split(',').any(|value| value == flag);
    let bytes = filter.as_bytes();
    let mut at = 0;
    let mut depth = 0usize;
    while at < bytes.len() {
        let (kind, end, continuation) = token_in_mode(
            bytes,
            at,
            None,
            !enabled("NO_BACKSLASH_ESCAPES"),
            enabled("ANSI_QUOTES"),
        );
        anyhow::ensure!(
            continuation.is_none(),
            "Close quotes in the WHERE expression."
        );
        anyhow::ensure!(
            !matches!(kind, Token::Comment | Token::ExecutableComment),
            "Remove comments from the WHERE expression."
        );
        if kind == Token::Symbol {
            match bytes[at] {
                b';' | b'?' => anyhow::bail!(
                    "Enter one WHERE expression without a semicolon or parameter placeholder."
                ),
                b'(' => depth += 1,
                b')' => {
                    depth = depth.checked_sub(1).ok_or_else(|| {
                        anyhow::anyhow!("Balance parentheses in the WHERE expression.")
                    })?
                }
                _ => {}
            }
        }
        at = end;
    }
    anyhow::ensure!(depth == 0, "Balance parentheses in the WHERE expression.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_accepts_predicates_and_respects_sql_modes() {
        assert!(validate_filter("`a``b` = 'a;?--' AND id IN (1, 2)", "").is_ok());
        assert!(validate_filter(r#"a = 'a\'b'"#, "").is_ok());
        assert!(validate_filter(r#"a = 'a\'b'"#, "NO_BACKSLASH_ESCAPES").is_err());
        assert!(validate_filter(r#""a\" = 1"#, "ANSI_QUOTES").is_ok());
        for sql in [
            "x = ?",
            "1; SELECT 1",
            "1) OR (1",
            "(1",
            "'oops",
            "1 -- comment",
            "1 /* comment */",
        ] {
            assert!(validate_filter(sql, "").is_err(), "{sql}");
        }
    }

    #[test]
    fn qualified_name_quotes_schema_and_table_separately() {
        let table = Table {
            schema: "a`b".into(),
            name: "x.y`z".into(),
        };
        assert_eq!(qualified(&table), "`a``b`.`x.y``z`");
    }
}
