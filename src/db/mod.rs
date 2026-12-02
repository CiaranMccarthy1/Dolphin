//! Database backend interface and implementations.

mod mysql;

use std::future::Future;
use std::time::Duration;

use crate::storage::Profile;

pub use mysql::{ConnectError, MySql};

pub trait DbBackend {
    type ConnectionError: std::error::Error + Send + Sync + 'static;

    fn test_connection(
        profile: &Profile,
        password: &str,
    ) -> impl Future<Output = Result<Duration, Self::ConnectionError>> + Send;
}
