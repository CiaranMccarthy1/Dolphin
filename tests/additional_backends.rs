use std::pin::pin;
use std::time::Duration;

use dolphin::db::{
    CancelOutcome, Cell, ConnectError, DbBackend, EditPlan, Mutation, MySql, PageLimit,
    PageRequest, PostgreSql, QueryEvent, RowChanges, Sqlite, Table,
};
use dolphin::storage::{Engine, Profile, SshTunnel, SslMode};
use futures_util::TryStreamExt;
use tokio::sync::{oneshot, watch};

async fn exec(
    connection: &mut impl DbBackend<ConnectionError = ConnectError>,
    sql: &str,
) -> Vec<QueryEvent> {
    connection.execute(sql, 64).try_collect().await.unwrap()
}

async fn check_workflow(
    connection: &mut impl DbBackend<ConnectionError = ConnectError>,
    schema: &str,
    blob: &str,
) {
    let name = "odd\" table";
    let quoted = "\"odd\"\" table\"";
    exec(
        connection,
        &format!(
            "CREATE TABLE {quoted} (id INTEGER PRIMARY KEY, label VARCHAR(100) UNIQUE, payload {blob})"
        ),
    )
    .await;
    exec(
        connection,
        &format!("INSERT INTO {quoted} VALUES (1, 'first', NULL), (2, 'second', NULL)"),
    )
    .await;
    assert!(
        connection.catalog().await.unwrap().schemas[schema]
            .iter()
            .any(|object| object.name == name)
    );
    let table = Table {
        schema: schema.into(),
        name: name.into(),
    };
    let info = connection.inspect(&table).await.unwrap();
    assert!(info.edit_blocker().is_none());
    assert_eq!(info.stable_key(), ["id"]);
    assert!(info.ddl.is_ok());
    let request = PageRequest {
        columns: vec!["id".into(), "label".into(), "payload".into()],
        limit: 1,
        offset: 0,
        filter: String::new(),
        sort: None,
        key: vec!["id".into()],
    };
    let page = connection.page(&table, &request).await.unwrap();
    assert!(page.more);
    assert_eq!(
        page.rows[0],
        [Cell::Int(1), Cell::Text("first".into()), Cell::Null]
    );
    let update = |original: Vec<Cell>, index, value| Mutation::Update {
        original,
        values: RowChanges::from([(index, value)]),
    };
    let plan = EditPlan::new(
        &table,
        &info,
        &page.context,
        vec![update(page.rows[0].clone(), 2, Cell::Bytes(vec![0, 0xff]))],
    )
    .unwrap();
    let (_send, cancel) = oneshot::channel();
    assert_eq!(connection.apply_edits(plan, cancel).await.unwrap(), 1);
    let current = connection.page(&table, &request).await.unwrap();
    assert_eq!(current.rows[0][2], Cell::Bytes(vec![0, 0xff]));
    let plan = EditPlan::new(
        &table,
        &info,
        &page.context,
        vec![
            update(
                current.rows[0].clone(),
                1,
                Cell::Text("must roll back".into()),
            ),
            Mutation::Delete(page.rows[0].clone()),
        ],
    )
    .unwrap();
    let (_send, cancel) = oneshot::channel();
    assert!(connection.apply_edits(plan, cancel).await.is_err());
    assert_eq!(
        connection.page(&table, &request).await.unwrap().rows,
        current.rows
    );

    let (send, mut pages) = watch::channel(PageLimit {
        rows: 1,
        drain: false,
    });
    let sql = format!("SELECT id FROM {quoted} ORDER BY id");
    let mut stream = pin!(connection.execute_paged(&sql, 0, &mut pages));
    assert!(matches!(
        stream.try_next().await.unwrap(),
        Some(QueryEvent::Columns(_))
    ));
    assert_eq!(
        stream.try_next().await.unwrap(),
        Some(QueryEvent::Rows(vec![vec![Cell::Int(1)]]))
    );
    assert_eq!(
        stream.try_next().await.unwrap(),
        Some(QueryEvent::Limited(1))
    );
    send.send(PageLimit {
        rows: 2,
        drain: true,
    })
    .unwrap();
    assert_eq!(
        stream.try_next().await.unwrap(),
        Some(QueryEvent::Rows(vec![vec![Cell::Int(2)]]))
    );
}

async fn check_schema_foreign_keys(
    connection: &mut impl DbBackend<ConnectionError = ConnectError>,
    schema: &str,
) {
    exec(
        connection,
        "CREATE TABLE er_check_parent (a INT NOT NULL, b INT NOT NULL, PRIMARY KEY (a,b))",
    )
    .await;
    exec(connection, "CREATE TABLE er_check_child (c INT, d INT, CONSTRAINT er_check_pair FOREIGN KEY(c,d) REFERENCES er_check_parent(a,b))").await;
    let keys = connection.schema_foreign_keys(schema).await.unwrap();
    let pairs: Vec<_> = keys
        .iter()
        .filter(|(table, _)| table == "er_check_child")
        .map(|(_, key)| {
            assert_eq!(key.target.schema, schema);
            assert_eq!(key.target.name, "er_check_parent");
            (key.column.as_str(), key.target_column.as_str())
        })
        .collect();
    assert_eq!(pairs, [("c", "a"), ("d", "b")]);
    exec(connection, "DROP TABLE er_check_child").await;
    exec(connection, "DROP TABLE er_check_parent").await;
}

async fn check_cancel(connection: &mut impl DbBackend<ConnectionError = ConnectError>, sql: &str) {
    let cancel = connection.cancel(sql);
    {
        let mut query = pin!(connection.execute(sql, 256).try_collect::<Vec<_>>());
        tokio::select! {
            result = &mut query => panic!("Query finished before cancellation: {result:?}"),
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        assert_eq!(cancel.await.unwrap(), CancelOutcome::Interrupted);
        if let Ok(events) = tokio::time::timeout(Duration::from_secs(3), query)
            .await
            .unwrap()
        {
            assert!(events.contains(&QueryEvent::Rows(vec![vec![Cell::Int(1)]])));
        }
    }
    connection.finish_query();
    connection.ping().await.unwrap();
}

#[tokio::test]
async fn sqlite_connection_edits_paging_and_cancel() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut profile = Profile::default();
    profile.name = "Temporary SQLite".into();
    profile.engine = Engine::Sqlite;
    profile.database = file.path().to_str().unwrap().into();
    let mut connection = Sqlite::connect(&profile, "").await.unwrap();
    check_workflow(&mut connection, "main", "BLOB").await;
    check_schema_foreign_keys(&mut connection, "main").await;
    exec(
        &mut connection,
        "CREATE TABLE er_self (id INTEGER PRIMARY KEY, parent REFERENCES er_self)",
    )
    .await;
    let keys = connection.schema_foreign_keys("main").await.unwrap();
    let (_, key) = keys.iter().find(|(source, _)| source == "er_self").unwrap();
    assert_eq!(key.target.name, "er_self");
    assert_eq!(key.target_column, "id");
    check_cancel(
        &mut connection,
        "WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n) SELECT max(i) FROM n",
    )
    .await;
}

fn ssh_fixture() -> Option<SshTunnel> {
    Some(SshTunnel {
        host: "127.0.0.1".into(),
        port: std::env::var("DOLPHIN_SSH_TEST_PORT")
            .ok()?
            .parse()
            .unwrap(),
        user: std::env::var("DOLPHIN_SSH_TEST_USER").unwrap(),
        identity_file: std::env::var("DOLPHIN_SSH_TEST_KEY").unwrap_or_default(),
    })
}

#[tokio::test]
#[ignore = "requires the PostgreSQL fixture"]
async fn postgres_connection_edits_paging_and_cancel() {
    let mut profile = Profile::default();
    profile.name = "PostgreSQL fixture".into();
    profile.engine = Engine::PostgreSql;
    profile.host = "127.0.0.1".into();
    profile.port =
        std::env::var("DOLPHIN_POSTGRES_TEST_PORT").map_or(5433, |port| port.parse().unwrap());
    profile.user = "dolphin".into();
    profile.database = "postgres".into();
    profile.ssl_mode = SslMode::Disabled;
    profile.ssh = ssh_fixture();
    if profile.ssh.is_some() && std::env::var_os("DOLPHIN_SSH_TEST_UNTRUSTED").is_some() {
        let error = PostgreSql::test_connection(&profile, "dolphin")
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("Host key verification failed"),
            "{error}"
        );
        return;
    }
    if std::env::var_os("DOLPHIN_POSTGRES_TEST_TLS").is_some() {
        profile.ssl_mode = SslMode::VerifyIdentity;
        // The TLS fixture certificate identifies localhost rather than the IP address.
        assert!(
            PostgreSql::test_connection(&profile, "dolphin")
                .await
                .is_err()
        );
        profile.host = "localhost".into();
    }
    PostgreSql::test_connection(&profile, "dolphin")
        .await
        .unwrap();
    if profile.ssh.is_some() {
        let mut invalid = profile.clone();
        invalid.database = format!("missing_{}", uuid::Uuid::new_v4().simple());
        let error = PostgreSql::test_connection(&invalid, "dolphin")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("3D000"), "{error}");
    }
    let mut connection = PostgreSql::connect(&profile, "dolphin").await.unwrap();
    let schema = format!("dolphin_{}", uuid::Uuid::new_v4().simple());
    exec(&mut connection, &format!("CREATE SCHEMA {schema}")).await;
    connection.use_schema(&schema).await.unwrap();
    check_workflow(&mut connection, &schema, "BYTEA").await;
    check_schema_foreign_keys(&mut connection, &schema).await;
    check_cancel(&mut connection, "SELECT pg_sleep(30)").await;
    exec(&mut connection, &format!("DROP SCHEMA {schema} CASCADE")).await;
    connection.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "requires a MySQL or MariaDB fixture"]
async fn mysql_connection_edits_paging_and_cancel() {
    let Ok(port) = std::env::var("DOLPHIN_MYSQL_TEST_PORT")
        .or_else(|_| std::env::var("DOLPHIN_SSH_TEST_MYSQL_PORT"))
    else {
        eprintln!("Set DOLPHIN_MYSQL_TEST_PORT to run this test.");
        return;
    };
    let mut profile = Profile::default();
    profile.name = "MySQL fixture".into();
    profile.host = "localhost".into();
    profile.port = port.parse().unwrap();
    profile.user = "dolphin".into();
    profile.schema = "dolphin".into();
    profile.ssh = ssh_fixture();
    profile.ssl_mode = SslMode::VerifyIdentity;
    MySql::test_connection(&profile, "dolphin").await.unwrap();
    let mut connection = MySql::connect(&profile, "dolphin").await.unwrap();
    exec(
        &mut connection,
        "SET SESSION sql_mode=CONCAT(@@sql_mode, ',ANSI_QUOTES')",
    )
    .await;
    check_workflow(&mut connection, &profile.schema, "BLOB").await;
    check_schema_foreign_keys(&mut connection, &profile.schema).await;
    check_cancel(&mut connection, "SELECT SLEEP(30)").await;
    exec(&mut connection, r#"DROP TABLE "odd"" table""#).await;
    connection.disconnect().await.unwrap();
}
