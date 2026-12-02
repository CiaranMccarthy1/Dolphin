use dolphin::db::{ConnectError, DbBackend, MySql};
use dolphin::storage::{Profile, SslMode};

#[tokio::test]
#[ignore = "requires the Docker Compose MySQL fixture on port 3307"]
async fn mysql_fixture_authenticates_and_reports_error_codes() {
    let mut profile = Profile::default();
    profile.name = "Docker MySQL".into();
    profile.host = "127.0.0.1".into();
    profile.port = 3307;
    profile.user = "dolphin".into();
    profile.schema = "dolphin".into();
    profile.ssl_mode = SslMode::Required;

    MySql::test_connection(&profile, "dolphin").await.unwrap();
    let error = MySql::test_connection(&profile, "wrong-password")
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectError::Server { code: 1045, .. }),
        "{error}"
    );
}
