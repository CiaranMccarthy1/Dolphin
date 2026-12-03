use std::time::Duration;

use mysql_async::{Conn, OptsBuilder, Params, Value, prelude::Queryable};
use tokio::sync::oneshot;

use crate::db::{Cell, EditPlan, Inspection};

use super::inspector::{qualified, table_layout};
use super::{ConnectError, MySql, with_timeout};

impl MySql {
    pub(super) async fn apply_table_edits(
        &self,
        plan: EditPlan,
        mut cancel: oneshot::Receiver<()>,
    ) -> Result<usize, ConnectError> {
        // The SQL editor may already have an open transaction on the browsing connection.
        let opts = OptsBuilder::from_opts(self.conn.opts().clone())
            .db_name(None::<String>)
            .client_found_rows(true);
        let seconds = self.timeout_seconds;
        let mut conn = tokio::select! {
            biased;
            _ = &mut cancel => return Err(ConnectError::EditCanceled),
            connection = with_timeout(seconds, Conn::new(opts)) => connection?,
        };
        let duration = Duration::from_secs(u64::from(seconds));
        let result = tokio::select! {
            biased;
            _ = &mut cancel => Err(ConnectError::EditCanceled),
            result = tokio::time::timeout(duration, run_statements(&mut conn, &plan)) => match result {
                Ok(result) => result,
                Err(_) => Err(ConnectError::Timeout(seconds)),
            },
        };

        if let Err(error) = result {
            if !matches!(error, ConnectError::EditCanceled | ConnectError::Timeout(_))
                && !error.connection_lost()
            {
                let _ = with_timeout(seconds, conn.query_drop("ROLLBACK AND NO CHAIN NO RELEASE"))
                    .await;
            }
            // Force the transport closed if interrupted while the server is still working.
            let _ = tokio::time::timeout(Duration::from_millis(100), conn.disconnect()).await;
            return Err(error);
        }

        // Cancellation ends when COMMIT is sent. A lost acknowledgement must never be retried.
        let result = with_timeout(seconds, conn.query_drop("COMMIT AND NO CHAIN NO RELEASE")).await;
        let _ = tokio::time::timeout(Duration::from_millis(100), conn.disconnect()).await;
        match result {
            Ok(()) => Ok(plan.statements.len()),
            Err(error) if matches!(error, ConnectError::Timeout(_)) || error.connection_lost() => {
                Err(ConnectError::EditOutcomeUnknown(error.to_string()))
            }
            Err(error) => Err(error),
        }
    }
}

async fn run_statements(conn: &mut Conn, plan: &EditPlan) -> Result<(), ConnectError> {
    let mut modes: Vec<_> = plan
        .context
        .sql_mode
        .split(',')
        .filter(|mode| {
            !matches!(
                *mode,
                "" | "ALLOW_INVALID_DATES" | "SIMULTANEOUS_ASSIGNMENT"
            )
        })
        .collect();
    if !modes.contains(&"STRICT_ALL_TABLES") {
        modes.push("STRICT_ALL_TABLES");
    }
    conn.exec_drop(
        "SET SESSION time_zone = ?, sql_mode = ?, foreign_key_checks = 1, unique_checks = 1",
        (&plan.context.time_zone, modes.join(",")),
    )
    .await?;
    conn.query_drop("START TRANSACTION").await?;
    conn.query_drop(format!("SELECT 1 FROM {} LIMIT 0", qualified(&plan.table)))
        .await?;

    let (engine, columns, indexes) = table_layout(conn, &plan.table).await?;
    let live = Inspection {
        engine_kind: crate::storage::Engine::MySql,
        editable: true,
        engine,
        columns,
        indexes,
        foreign_keys: Vec::new(),
        ddl: Ok(String::new()),
        triggers: Vec::new(),
    };
    let keys: Vec<Vec<&str>> = live.unique_keys().collect();
    if live.edit_blocker().is_some() || live.columns != plan.columns || keys != plan.keys {
        return Err(anyhow::anyhow!(
            "The table definition changed. Discard these changes, then refresh the structure."
        )
        .into());
    }
    for (index, statement) in plan.statements.iter().enumerate() {
        let params = Params::Positional(statement.params.iter().map(value).collect());
        conn.exec_drop(&statement.sql, params).await?;
        let count = conn.affected_rows();
        if conn.get_warnings() > 0 {
            let warning = conn
                .query_first::<(String, u16, String), _>("SHOW WARNINGS LIMIT 1")
                .await?;
            return Err(warning.map_or_else(
                || {
                    anyhow::anyhow!(
                        "The server reported a warning. The transaction was rolled back."
                    )
                    .into()
                },
                |(_, code, message)| ConnectError::Server { code, message },
            ));
        }
        if count != 1 {
            let error = if statement.existing_row {
                anyhow::anyhow!(
                    "Change {} conflicts with the original row. It was changed or removed. The transaction was rolled back.",
                    index + 1
                )
            } else {
                anyhow::anyhow!(
                    "Change {} affected {count} rows. Expected one inserted row.",
                    index + 1
                )
            };
            return Err(error.into());
        }
    }
    Ok(())
}

fn value(cell: &Cell) -> Value {
    match cell {
        Cell::Null => Value::NULL,
        Cell::Int(number) => Value::Int(*number),
        Cell::UInt(number) => Value::UInt(*number),
        Cell::Float(number) => Value::Double(*number),
        Cell::Bytes(bytes) => Value::Bytes(bytes.clone()),
        Cell::Text(text)
        | Cell::Decimal(text)
        | Cell::Date(text)
        | Cell::DateTime(text)
        | Cell::Time(text)
        | Cell::Json(text) => Value::Bytes(text.as_bytes().to_vec()),
    }
}
