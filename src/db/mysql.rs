use std::net::Ipv6Addr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use sqlx::mysql::{MySqlConnectOptions, MySqlDatabaseError};
use sqlx::{ConnectOptions, Connection, MySqlConnection};
use url::{Host, Url};

use crate::storage::Profile;

use super::DbBackend;

pub struct MySql;

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("{0:#}")]
    Profile(#[from] anyhow::Error),
    #[error("Connection timed out after {0} s.")]
    Timeout(u32),
    #[error("MySQL error {code}: {message}")]
    Server { code: u16, message: String },
    #[error("Could not connect: {0}")]
    Driver(sqlx::Error),
}

impl DbBackend for MySql {
    type ConnectionError = ConnectError;

    async fn test_connection(profile: &Profile, password: &str) -> Result<Duration, ConnectError> {
        let url = Self::connection_url(profile)?;
        let mut options = MySqlConnectOptions::from_url(&url).map_err(ConnectError::Driver)?;
        if let Some(Host::Ipv6(address)) = url.host() {
            options = options.host(&address.to_string());
        }
        let options = options.password(password);
        let started = Instant::now();
        tokio::time::timeout(
            Duration::from_secs(u64::from(profile.timeout_seconds)),
            MySqlConnection::connect_with(&options),
        )
        .await
        .map_err(|_| ConnectError::Timeout(profile.timeout_seconds))?
        .map_err(|error| {
            if let sqlx::Error::Database(database) = &error
                && let Some(mysql) = database.try_downcast_ref::<MySqlDatabaseError>()
            {
                return ConnectError::Server {
                    code: mysql.number(),
                    message: mysql.message().to_owned(),
                };
            }
            ConnectError::Driver(error)
        })?;
        Ok(started.elapsed())
    }
}

impl MySql {
    pub(crate) fn connection_url(profile: &Profile) -> Result<Url> {
        profile.validate()?;
        let host = profile.host.trim();
        let host = match host.parse::<Ipv6Addr>() {
            Ok(address) => Host::Ipv6(address),
            Err(_) => Host::parse(host).context("Enter a valid hostname or IP address")?,
        };
        // The URL contains connection settings only. SQLx receives the password separately.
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

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use sqlx::mysql::MySqlSslMode;

    use super::*;
    use crate::storage::SslMode;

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
        let options = MySqlConnectOptions::from_url(&url).unwrap();
        assert_eq!(options.get_port(), profile.port);
        assert_eq!(options.get_username(), profile.user);
        assert_eq!(options.get_database(), Some(profile.schema.as_str()));
        assert!(matches!(
            options.get_ssl_mode(),
            MySqlSslMode::VerifyIdentity
        ));
    }

    #[test]
    fn url_rejects_an_invalid_host_and_omits_empty_schema() {
        let mut profile = Profile {
            name: "test".into(),
            user: "developer".into(),
            ..Profile::default()
        };
        let url = MySql::connection_url(&profile).unwrap();
        assert_eq!(
            MySqlConnectOptions::from_url(&url).unwrap().get_database(),
            None
        );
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
