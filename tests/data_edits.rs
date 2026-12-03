use std::time::Duration;

use dolphin::db::{
    Cell, ConnectError, DbBackend, EditPlan, Inspection, Mutation, MySql, PageRequest, QueryEvent,
    Table, quote_identifier,
};
use dolphin::storage::{Profile, SslMode};
use futures_util::TryStreamExt;
use tokio::sync::oneshot;

async fn connect(port: u16) -> MySql {
    let mut profile = Profile::default();
    profile.name = "Docker edit fixture".into();
    profile.host = "127.0.0.1".into();
    profile.port = port;
    profile.user = "dolphin".into();
    profile.schema = "dolphin".into();
    profile.ssl_mode = SslMode::Required;
    MySql::connect(&profile, "dolphin").await.unwrap()
}

async fn sql(conn: &mut MySql, sql: &str) -> Vec<QueryEvent> {
    conn.execute(sql, 10).try_collect().await.unwrap()
}

fn rows_request(info: &Inspection) -> PageRequest {
    PageRequest {
        columns: info
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect(),
        limit: 10,
        offset: 0,
        filter: String::new(),
        sort: None,
        key: info.stable_key(),
    }
}

fn update(original: &[Cell], column: usize, value: Cell) -> Mutation {
    Mutation::Update {
        original: original.to_vec(),
        values: [(column, value)].into(),
    }
}

async fn apply(conn: &mut MySql, plan: EditPlan) -> Result<usize, ConnectError> {
    let (_send, cancel) = oneshot::channel();
    conn.apply_edits(plan, cancel).await
}

#[tokio::test]
#[ignore = "requires MySQL and MariaDB Docker fixtures"]
async fn apply_is_atomic_with_composite_keys_and_detects_conflicts() {
    for port in [3307, 3308] {
        let mut editor = connect(port).await;
        let mut observer = connect(port).await;
        let name = format!("edit`{}", uuid::Uuid::new_v4().simple());
        let target = quote_identifier(&name);
        let table = Table {
            schema: "dolphin".into(),
            name,
        };
        sql(
            &mut observer,
            &format!("CREATE TABLE {target} LIKE edit_items"),
        )
        .await;
        sql(&mut observer, &format!("INSERT INTO {target} (tenant_id, item_id, `display``name`, quantity, amount, payload, document, stamp) SELECT tenant_id, item_id, `display``name`, quantity, amount, payload, document, stamp FROM edit_items")).await;

        let info = editor.inspect(&table).await.unwrap();
        assert_eq!(info.edit_blocker(), None);
        assert_eq!(info.stable_key(), ["tenant_id", "item_id"]);
        assert!(!info.columns[8].writable());
        let request = rows_request(&info);
        sql(&mut editor, "SET SESSION time_zone = '+02:00'").await;
        let before = editor.page(&table, &request).await.unwrap();
        assert_eq!(before.context.time_zone, "+02:00");

        let insert = Mutation::Insert(
            [
                (0, Cell::Int(1)),
                (1, Cell::Int(3)),
                (2, Cell::Text("quote ' and \\ 🐬".into())),
                (3, Cell::UInt(9)),
                (5, Cell::Bytes(vec![0, 0xFE, 0xFF])),
            ]
            .into(),
        );
        let plan = EditPlan::new(
            &table,
            &info,
            &before.context,
            vec![
                update(&before.rows[0], 2, Cell::Null),
                insert,
                Mutation::Delete(before.rows[1].clone()),
            ],
        )
        .unwrap();
        let preview = plan.preview().unwrap();
        assert!(
            preview.contains("UPDATE") && preview.contains("INSERT") && preview.contains("DELETE")
        );
        assert!(preview.contains("`display``name` = ?"));
        assert!(preview.contains("`tenant_id` <=> ? AND `item_id` <=> ?"));
        assert!(preview.contains("0x00FEFF"));
        assert_eq!(
            editor.page(&table, &request).await.unwrap().rows,
            before.rows
        );

        sql(
            &mut editor,
            "START TRANSACTION; INSERT INTO edit_keyless VALUES ('uncommitted editor transaction')",
        )
        .await;
        assert_eq!(apply(&mut editor, plan).await.unwrap(), 3);
        let editor_uncommitted = sql(
            &mut observer,
            "SELECT note FROM edit_keyless WHERE note = 'uncommitted editor transaction'",
        )
        .await;
        assert!(
            !editor_uncommitted
                .iter()
                .any(|event| matches!(event, QueryEvent::Rows(_)))
        );
        sql(&mut editor, "ROLLBACK").await;

        let after = editor.page(&table, &request).await.unwrap();
        assert_eq!(after.rows.len(), 3);
        assert_eq!(
            &after.rows[0][..4],
            &[Cell::Int(1), Cell::Int(1), Cell::Null, Cell::UInt(2)]
        );
        assert_eq!(
            &after.rows[1][..5],
            &[
                Cell::Int(1),
                Cell::Int(3),
                Cell::Text("quote ' and \\ 🐬".into()),
                Cell::UInt(9),
                Cell::Decimal("0.00".into())
            ]
        );
        assert_eq!(after.rows[1][5], Cell::Bytes(vec![0, 0xFE, 0xFF]));
        assert_eq!(after.rows[2], before.rows[2]);

        let duplicate = Mutation::Insert([(0, Cell::Int(2)), (1, Cell::Int(1))].into());
        let plan = EditPlan::new(
            &table,
            &info,
            &after.context,
            vec![update(&after.rows[0], 3, Cell::UInt(20)), duplicate],
        )
        .unwrap();
        assert!(matches!(
            apply(&mut editor, plan).await.unwrap_err(),
            ConnectError::Server { code: 1062, .. }
        ));
        assert_eq!(
            editor.page(&table, &request).await.unwrap().rows,
            after.rows
        );

        let stale = EditPlan::new(
            &table,
            &info,
            &after.context,
            vec![
                update(&after.rows[0], 3, Cell::UInt(30)),
                Mutation::Delete(after.rows[2].clone()),
            ],
        )
        .unwrap();
        sql(&mut observer, &format!("UPDATE {target} SET `display``name` = 'OTHER TENANT' WHERE tenant_id = 2 AND item_id = 1")).await;
        let error = apply(&mut editor, stale).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("conflicts with the original row"),
            "{error}"
        );
        let after_conflict = editor.page(&table, &request).await.unwrap();
        assert_eq!(after_conflict.rows[0][3], Cell::UInt(2));
        assert_eq!(after_conflict.rows[2][2], Cell::Text("OTHER TENANT".into()));

        let warning_or_error = Mutation::Insert(
            [
                (0, Cell::Int(5)),
                (1, Cell::Int(1)),
                (2, Cell::Text("a".repeat(41))),
            ]
            .into(),
        );
        let plan = EditPlan::new(
            &table,
            &info,
            &after_conflict.context,
            vec![warning_or_error],
        )
        .unwrap();
        assert!(matches!(
            apply(&mut editor, plan).await.unwrap_err(),
            ConnectError::Server { code: 1406, .. }
        ));
        assert_eq!(
            editor.page(&table, &request).await.unwrap().rows,
            after_conflict.rows
        );

        let blocked = EditPlan::new(
            &table,
            &info,
            &after_conflict.context,
            vec![
                update(&after_conflict.rows[0], 3, Cell::UInt(40)),
                update(&after_conflict.rows[2], 3, Cell::UInt(50)),
            ],
        )
        .unwrap();
        sql(&mut observer, &format!("START TRANSACTION; SELECT item_id FROM {target} WHERE tenant_id = 2 AND item_id = 1 FOR UPDATE")).await;
        let (cancel, canceled) = oneshot::channel();
        let edit = editor.apply_edits(blocked, canceled);
        let (result, ()) = tokio::join!(edit, async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            cancel.send(()).unwrap();
        });
        assert!(
            matches!(result, Err(ConnectError::EditCanceled)),
            "{result:?}"
        );
        sql(&mut observer, "ROLLBACK").await;
        assert_eq!(
            editor.page(&table, &request).await.unwrap().rows,
            after_conflict.rows
        );

        let outdated = EditPlan::new(
            &table,
            &info,
            &after_conflict.context,
            vec![Mutation::Delete(after_conflict.rows[0].clone())],
        )
        .unwrap();
        sql(
            &mut observer,
            &format!("ALTER TABLE {target} ADD COLUMN added INT"),
        )
        .await;
        let error = apply(&mut editor, outdated).await.unwrap_err();
        assert!(
            error.to_string().contains("table definition changed"),
            "{error}"
        );
        sql(&mut observer, &format!("DROP TABLE {target}")).await;
    }
}

#[tokio::test]
#[ignore = "requires MySQL and MariaDB Docker fixtures"]
async fn row_identity_rejects_null_keys_and_nontransactional_tables() {
    for port in [3307, 3308] {
        let mut connection = connect(port).await;
        let table = Table {
            schema: "dolphin".into(),
            name: "edit_unique".into(),
        };
        let info = connection.inspect(&table).await.unwrap();
        let mut request = rows_request(&info);
        let page = connection.page(&table, &request).await.unwrap();
        assert_eq!(info.edit_blocker(), None);
        assert!(info.stable_key().is_empty());
        let unkeyed = page.rows.iter().find(|row| row[0] == Cell::Null).unwrap();
        assert!(
            EditPlan::new(
                &table,
                &info,
                &page.context,
                vec![Mutation::Delete(unkeyed.clone())]
            )
            .is_err()
        );
        let unique = page
            .rows
            .iter()
            .find(|row| row[0] == Cell::Text("one".into()))
            .unwrap();
        // CLIENT_FOUND_ROWS makes an unchanged matched row a successful guarded update.
        let plan = EditPlan::new(
            &table,
            &info,
            &page.context,
            vec![update(unique, 1, Cell::Text("Unique row".into()))],
        )
        .unwrap();
        assert_eq!(apply(&mut connection, plan).await.unwrap(), 1);
        request.columns.clear();
        for name in ["edit_keyless", "edit_nontransactional", "inspector_view"] {
            let table = Table {
                name: name.into(),
                ..table.clone()
            };
            let info = connection.inspect(&table).await.unwrap();
            let page = connection.page(&table, &request).await.unwrap();
            assert!(info.edit_blocker().is_some(), "{name}");
            assert!(
                EditPlan::new(
                    &table,
                    &info,
                    &page.context,
                    vec![Mutation::Insert(Default::default())]
                )
                .is_err()
            );
        }
    }
}
