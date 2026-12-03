use std::time::Duration;

use dolphin::db::{CancelOutcome, Cell, ConnectError, DbBackend, MySql, QueryEvent};
use dolphin::storage::{Profile, SslMode};
use futures_util::TryStreamExt;

fn profile(port: u16) -> Profile {
    let mut profile = Profile::default();
    profile.name = "Docker database".into();
    profile.host = "127.0.0.1".into();
    profile.port = port;
    profile.user = "dolphin".into();
    profile.schema = "dolphin".into();
    profile.ssl_mode = SslMode::Required;
    profile
}

#[tokio::test]
#[ignore = "requires the Docker Compose MySQL fixture on port 3307"]
async fn mysql_fixture_authenticates_and_reports_error_codes() {
    let profile = profile(3307);

    MySql::test_connection(&profile, "dolphin").await.unwrap();
    let error = MySql::test_connection(&profile, "wrong-password")
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectError::Server { code: 1045, .. }),
        "{error}"
    );
}

#[tokio::test]
#[ignore = "requires both Docker Compose database fixtures"]
async fn reports_each_servers_version() {
    for (port, expected) in [(3307, "8.4."), (3308, "11.4.")] {
        let mut connection = MySql::connect(&profile(port), "dolphin").await.unwrap();
        let version = connection.server_version().await.unwrap();
        assert!(version.starts_with(expected), "{version}");
        assert_eq!(version.contains("MariaDB"), port == 3308);
    }
}

async fn query(
    connection: &mut MySql,
    sql: &str,
    limit: usize,
) -> Result<Vec<QueryEvent>, ConnectError> {
    connection.execute(sql, limit).try_collect().await
}

#[tokio::test]
#[ignore = "requires the Docker Compose MySQL fixture on port 3307"]
async fn streams_typed_rows_metadata_limits_warnings_and_affected_rows() {
    let mut conn = MySql::connect(&profile(3307), "dolphin").await.unwrap();
    let events = query(&mut conn, "SELECT tiny_value, unsigned_value, decimal_value, double_value, binary_value, date_value, time_value, json_value FROM column_types ORDER BY id", 1).await.unwrap();
    assert!(matches!(&events[0], QueryEvent::Columns(columns) if columns.len() == 8));
    assert!(events.contains(&QueryEvent::Limited(1)));
    assert!(matches!(events.last(), Some(QueryEvent::Elapsed(_))));
    let QueryEvent::Rows(rows) = &events[1] else {
        panic!("expected row batch")
    };
    assert!(matches!(
        &rows[0][..],
        [
            Cell::Int(-8),
            Cell::UInt(u64::MAX),
            Cell::Decimal(_),
            Cell::Float(_),
            Cell::Bytes(_),
            Cell::Date(_),
            Cell::Time(_),
            Cell::Json(_)
        ]
    ));

    let events = query(
        &mut conn,
        "SELECT 1 AS empty_result WHERE FALSE; SELECT 1/0 AS warning_result",
        2,
    )
    .await
    .unwrap();
    assert!(
        matches!(&events[0], QueryEvent::Columns(columns) if columns[0].name == "empty_result")
    );
    assert!(
        matches!(&events[1], QueryEvent::Columns(columns) if columns[0].name == "warning_result")
    );
    assert!(events.contains(&QueryEvent::Rows(vec![vec![Cell::Null]])));
    assert!(events.contains(&QueryEvent::Warnings(1)), "{events:?}");
    assert!(!events.contains(&QueryEvent::Limited(2)));

    let events = query(
        &mut conn,
        "CREATE TEMPORARY TABLE step2_test (id INT); INSERT INTO step2_test VALUES (1), (2)",
        1,
    )
    .await
    .unwrap();
    assert!(events.contains(&QueryEvent::AffectedRows(2)));
    conn.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires the Docker Compose MySQL fixture on port 3307"]
async fn syntax_error_leaves_the_session_usable() {
    let mut conn = MySql::connect(&profile(3307), "dolphin").await.unwrap();
    let error = query(&mut conn, "SELEC 1", 1).await.unwrap_err();
    assert!(
        matches!(error, ConnectError::Server { code: 1064, .. }),
        "{error}"
    );
    assert!(
        query(&mut conn, "SELECT 1", 1)
            .await
            .unwrap()
            .contains(&QueryEvent::Rows(vec![vec![Cell::Int(1)]]))
    );
}

#[tokio::test]
#[ignore = "requires the Docker Compose MySQL fixture on port 3307"]
async fn cancels_sleep_and_keeps_other_sessions_responsive() {
    let profile = profile(3307);
    let mut conn = MySql::connect(&profile, "dolphin").await.unwrap();
    let mut other = MySql::connect(&profile, "dolphin").await.unwrap();
    let cancel = conn.cancel("SELECT SLEEP(30)");
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(query(&mut conn, "SELECT SLEEP(30)", 1), async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            assert!(
                query(&mut other, "SELECT 2", 1)
                    .await
                    .unwrap()
                    .contains(&QueryEvent::Rows(vec![vec![Cell::Int(2)]]))
            );
            assert_eq!(cancel.await.unwrap(), CancelOutcome::Interrupted);
        })
    })
    .await
    .unwrap();
    assert!(
        result
            .unwrap()
            .contains(&QueryEvent::Rows(vec![vec![Cell::Int(1)]]))
    );
    conn.ping().await.unwrap();
    assert!(matches!(
        conn.cancel("SELECT 1").await,
        Err(ConnectError::CancelTarget)
    ));
}

#[tokio::test]
#[ignore = "requires the Docker Compose MySQL fixture on port 3307"]
async fn canceling_a_batch_closes_the_connection() {
    let mut conn = MySql::connect(&profile(3307), "dolphin").await.unwrap();
    let sql = "SELECT SLEEP(30); SELECT SLEEP(30)";
    let cancel = conn.cancel(sql);
    let (_, outcome) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(query(&mut conn, sql, 1), async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            cancel.await.unwrap()
        })
    })
    .await
    .unwrap();
    assert_eq!(outcome, CancelOutcome::Disconnected);
    assert!(conn.ping().await.is_err());
}

#[tokio::test]
#[ignore = "requires the Docker Compose MySQL fixture on port 3307"]
async fn detects_a_dropped_connection_and_connects_again() {
    let profile = profile(3307);
    let mut conn = MySql::connect(&profile, "dolphin").await.unwrap();
    let events = query(&mut conn, "SELECT CONNECTION_ID()", 1).await.unwrap();
    let QueryEvent::Rows(rows) = &events[1] else {
        panic!("expected a connection ID")
    };
    let id = match &rows[0][0] {
        Cell::UInt(id) => *id,
        Cell::Int(id) => u64::try_from(*id).unwrap(),
        cell => panic!("unexpected connection ID {cell:?}"),
    };
    let mut other = MySql::connect(&profile, "dolphin").await.unwrap();
    query(&mut other, &format!("KILL CONNECTION {id}"), 1)
        .await
        .unwrap();
    assert!(conn.ping().await.is_err());
    let mut reconnected = MySql::connect(&profile, "dolphin").await.unwrap();
    assert!(reconnected.ping().await.is_ok());
}

#[tokio::test]
#[ignore = "requires the Docker Compose MariaDB fixture on port 3308"]
async fn mariadb_streams_rows_and_warnings() {
    let mut profile = profile(3308);
    profile.ssl_mode = SslMode::Preferred;
    let mut conn = MySql::connect(&profile, "dolphin").await.unwrap();
    let events = query(
        &mut conn,
        "SELECT id, first_name FROM employees WHERE id = 3",
        1,
    )
    .await
    .unwrap();
    assert!(events.contains(&QueryEvent::Rows(vec![vec![
        Cell::Int(3),
        Cell::Text("Sofía".into())
    ]])));
    let events = query(&mut conn, "SELECT 1/0", 1).await.unwrap();
    assert!(events.contains(&QueryEvent::Warnings(1)), "{events:?}");
}

#[tokio::test]
#[ignore = "requires both Docker Compose database fixtures"]
async fn catalog_maps_objects_column_flags_and_estimates() {
    use dolphin::db::{ObjectKind, Table};

    for port in [3307, 3308] {
        let mut conn = MySql::connect(&profile(port), "dolphin").await.unwrap();
        let catalog = conn.catalog().await.unwrap();
        assert!(!catalog.limited);
        let schema = &catalog.schemas["dolphin"];
        for (name, kind) in [
            ("employees", ObjectKind::Table),
            ("employee_names_view", ObjectKind::View),
            ("employee_count", ObjectKind::Routine),
            ("employees_positive_salary", ObjectKind::Trigger),
            ("employee_catalog_event", ObjectKind::Event),
        ] {
            let item = schema.iter().find(|item| item.name == name).unwrap();
            assert_eq!(item.kind, kind, "port {port}, object {name}");
            assert_eq!(item.estimated_rows.is_some(), kind == ObjectKind::Table);
        }

        let table = |name: &str| Table {
            schema: "dolphin".into(),
            name: name.into(),
        };
        let columns = conn.columns(&table("employees")).await.unwrap();
        assert_eq!(columns.len(), 6);
        assert_eq!(columns[0].name, "id");
        assert!(columns[0].primary && columns[0].indexed && !columns[0].foreign);
        assert!(columns[1].foreign && columns[1].indexed && !columns[1].primary);
        assert_eq!(columns[2].name, "first_name");
        assert_eq!(columns[2].sql_type, "varchar(80)");
        assert!(columns[2].indexed, "non-leading composite index column");
        assert!(!columns[4].indexed);

        let columns = conn.columns(&table("employee_names_view")).await.unwrap();
        assert_eq!(columns.len(), 3);
        assert!(
            columns
                .iter()
                .all(|c| !c.primary && !c.foreign && !c.indexed)
        );
        assert!(
            conn.columns(&table("employees' OR 1=1 -- "))
                .await
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
#[ignore = "requires the Docker Compose MySQL fixture on port 3307"]
async fn paged_results_resume_without_reexecuting_sql() {
    use dolphin::db::PageLimit;
    use futures_util::pin_mut;
    use tokio::sync::watch;

    let mut conn = MySql::connect(&profile(3307), "dolphin").await.unwrap();
    let (page, mut pages) = watch::channel(PageLimit {
        rows: 2,
        drain: false,
    });
    {
        let stream = conn.execute_paged(
            "SELECT id, (@dolphin_page_hits := COALESCE(@dolphin_page_hits, 0) + 1) FROM big_table WHERE id < 8 ORDER BY id",
            0,
            &mut pages,
        );
        pin_mut!(stream);
        let mut rows = Vec::new();
        while let Some(event) = stream.try_next().await.unwrap() {
            match event {
                QueryEvent::Rows(batch) => rows.extend(batch),
                QueryEvent::Limited(2) => {
                    assert_eq!(rows.len(), 2);
                    assert!(
                        tokio::time::timeout(Duration::from_millis(30), stream.try_next())
                            .await
                            .is_err()
                    );
                    page.send_modify(|limit| limit.rows = 5);
                }
                QueryEvent::Limited(5) => {
                    assert_eq!(rows.len(), 5);
                    page.send_modify(|limit| limit.drain = true);
                }
                _ => {}
            }
        }
        let ids: Vec<_> = rows
            .into_iter()
            .map(|row| row.into_iter().next().unwrap())
            .collect();
        assert_eq!(ids, (1..=5).map(Cell::UInt).collect::<Vec<_>>());
    }
    let count = query(&mut conn, "SELECT @dolphin_page_hits", 1)
        .await
        .unwrap();
    assert!(
        count.contains(&QueryEvent::Rows(vec![vec![Cell::Int(7)]])),
        "{count:?}"
    );
}

#[tokio::test]
#[ignore = "requires fresh Docker Compose MySQL and MariaDB inspector fixtures"]
async fn inspects_and_pages_tables_on_both_engines() {
    use dolphin::db::{PageRequest, Table};

    for port in [3307, 3308] {
        let mut conn = MySql::connect(&profile(port), "dolphin").await.unwrap();
        let table = Table {
            schema: "dolphin".into(),
            name: "inspector`items".into(),
        };
        let info = conn.inspect(&table).await.unwrap();
        assert_eq!(info.columns.len(), 5);
        let label = &info.columns[3];
        assert_eq!(label.name, "label`text");
        assert!(!label.nullable);
        assert!(
            label
                .default
                .as_deref()
                .is_some_and(|value| value.contains("new"))
        );
        assert_eq!(label.comment, "Item label");
        let generated = &info.columns[4];
        assert!(generated.extra.contains("GENERATED"), "{generated:?}");
        assert!(generated.generation.contains("item_id"), "{generated:?}");
        let primary: Vec<_> = info
            .indexes
            .iter()
            .filter(|part| part.name == "PRIMARY")
            .map(|part| (part.position, part.column.as_deref(), part.unique))
            .collect();
        assert_eq!(
            primary,
            [(1, Some("tenant_id"), true), (2, Some("item_id"), true)]
        );
        assert!(
            info.indexes
                .iter()
                .any(|part| part.name == "inspector_label"
                    && part.column.as_deref() == Some("label`text"))
        );
        assert_eq!(info.foreign_keys.len(), 2);
        for (fk, (column, target_column)) in info
            .foreign_keys
            .iter()
            .zip([("tenant_id", "tenant_id"), ("parent_id", "parent_id")])
        {
            assert_eq!(fk.name, "inspector_parent_fk");
            assert_eq!(fk.column, column);
            assert_eq!(fk.target.schema, "dolphin");
            assert_eq!(fk.target.name, "inspector_parent");
            assert_eq!(fk.target_column, target_column);
            assert_eq!(fk.on_delete, "CASCADE");
        }
        let ddl = info.ddl.unwrap();
        assert!(ddl.contains("`inspector``items`"));
        assert!(ddl.contains("`label``text`"));
        assert_eq!(info.triggers.len(), 1);
        assert_eq!(info.triggers[0].name, "inspector_insert");
        assert_eq!(info.triggers[0].timing, "BEFORE");
        assert_eq!(info.triggers[0].event, "INSERT");
        assert!(info.triggers[0].body.contains("TRIM("));

        let mut request = PageRequest {
            columns: Vec::new(),
            limit: 1,
            offset: 0,
            filter: "tenant_id IN (SELECT tenant_id FROM dolphin.inspector_parent)".into(),
            sort: Some(("label`text".into(), true)),
            key: vec!["tenant_id".into(), "item_id".into()],
        };
        let first = conn.page(&table, &request).await.unwrap();
        assert_eq!(first.columns[3].name, "label`text");
        assert!(first.more);
        assert_eq!(
            first.rows,
            [vec![
                Cell::Int(1),
                Cell::Int(1),
                Cell::Int(10),
                Cell::Text("zeta".into()),
                Cell::Int(2)
            ]]
        );
        request.offset = 1;
        let second = conn.page(&table, &request).await.unwrap();
        assert!(second.more);
        assert_eq!(second.rows[0][1], Cell::Int(3));
        request.offset = 3;
        let last = conn.page(&table, &request).await.unwrap();
        assert!(!last.more);
        assert_eq!(last.rows.len(), 1);
        assert_eq!(last.rows[0][3], Cell::Text("a; b".into()));

        request.offset = 0;
        request.filter = "`label``text` = 'a; b'".into();
        let filtered = conn.page(&table, &request).await.unwrap();
        assert_eq!(filtered.rows.len(), 1);
        assert_eq!(filtered.rows[0][1], Cell::Int(2));
        assert!(!filtered.more);
        request.filter = "item_id < 0".into();
        let empty = conn.page(&table, &request).await.unwrap();
        assert_eq!(empty.columns.len(), 5);
        assert!(empty.rows.is_empty() && !empty.more);

        request.filter = "missing_column = 1".into();
        assert!(matches!(
            conn.page(&table, &request).await.unwrap_err(),
            ConnectError::Server { code: 1054, .. }
        ));
        query(
            &mut conn,
            "SET SESSION sql_mode = 'ANSI_QUOTES,NO_BACKSLASH_ESCAPES'",
            1,
        )
        .await
        .unwrap();
        request.filter = r#""label`text" = 'a; b'"#.into();
        assert_eq!(conn.page(&table, &request).await.unwrap().rows.len(), 1);

        let partitioned = Table {
            name: "inspector_partitions".into(),
            ..table.clone()
        };
        let definition = conn.inspect(&partitioned).await.unwrap().ddl.unwrap();
        assert!(definition.contains("PARTITION BY RANGE"));
        assert!(definition.contains("p_small"));
        let view = Table {
            name: "inspector_view".into(),
            ..table
        };
        assert!(
            conn.inspect(&view)
                .await
                .unwrap()
                .ddl
                .unwrap()
                .contains("VIEW")
        );
        request.filter.clear();
        request.key.clear();
        request.sort = Some(("id".into(), false));
        request.limit = 1001;
        let view_rows = conn.page(&view, &request).await.unwrap();
        assert_eq!(view_rows.rows, [vec![Cell::Int(10)], vec![Cell::Int(100)]]);

        let large = Table {
            name: "big_table".into(),
            ..view
        };
        request.limit = 1001;
        let capped = conn.page(&large, &request).await.unwrap();
        assert_eq!(capped.rows.len(), 1000);
        assert!(capped.more);
        conn.disconnect().await.unwrap();
    }
}
