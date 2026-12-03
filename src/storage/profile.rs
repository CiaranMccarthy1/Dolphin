use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    #[default]
    MySql,
    PostgreSql,
    Sqlite,
}

impl Engine {
    pub(crate) const ALL: [Self; 3] = [Self::MySql, Self::PostgreSql, Self::Sqlite];

    pub fn label(self) -> &'static str {
        match self {
            Self::MySql => "MySQL / MariaDB",
            Self::PostgreSql => "PostgreSQL",
            Self::Sqlite => "SQLite",
        }
    }

    pub(crate) fn quote(self, name: &str) -> String {
        match self {
            Self::MySql => crate::db::quote_identifier(name),
            _ => format!(r#""{}""#, name.replace('"', r#""""#)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub(crate) id: Uuid,
    pub name: String,
    #[serde(default)]
    pub engine: Engine,
    #[serde(default)]
    pub database: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub schema: String,
    pub ssl_mode: SslMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<SshTunnel>,
    pub timeout_seconds: u32,
    pub color: [u8; 3],
    pub(crate) credential: Option<Credential>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4(),
            name: String::new(),
            engine: Engine::default(),
            database: String::new(),
            host: "localhost".into(),
            port: 3306,
            user: String::new(),
            schema: String::new(),
            ssl_mode: SslMode::Preferred,
            ssh: None,
            timeout_seconds: 5,
            color: [103, 158, 207],
            credential: None,
        }
    }
}

impl Profile {
    pub(crate) fn duplicate(&self) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: format!("{} (copy)", self.name),
            ..self.clone()
        }
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty(),
            "Enter a name for the connection."
        );
        ensure!(self.timeout_seconds > 0, "Enter a timeout above zero.");
        if self.engine != Engine::MySql {
            ensure!(
                !self.database.trim().is_empty() && !self.database.contains('\0'),
                "Enter a database without NUL characters."
            );
        }
        if self.engine == Engine::Sqlite {
            ensure!(
                self.ssh.is_none(),
                "SQLite profiles use a local database file."
            );
            return Ok(());
        }
        if self.engine == Engine::PostgreSql {
            ensure!(
                !self.host.trim().is_empty()
                    && !self.host.starts_with('/')
                    && !self.host.contains('\0'),
                "Enter a PostgreSQL host."
            );
        }
        ensure!(!self.user.trim().is_empty(), "Enter a database user.");
        ensure!(
            !self.user.contains('\0') && !self.schema.contains('\0'),
            "User and default schema cannot contain NUL characters."
        );
        ensure!(self.port > 0, "Enter a port between 1 and 65535.");
        if let Some(ssh) = &self.ssh {
            ssh_host(&self.host)
                .map_err(|error| error.context("Database host for SSH forwarding"))?;
            ssh_host(&ssh.host).map_err(|error| error.context("SSH host"))?;
            ensure!(ssh.port > 0, "Enter an SSH port between 1 and 65535.");
            let user = ssh.user.trim();
            ensure!(
                !user.is_empty()
                    && user
                        .bytes()
                        .all(|byte| { byte.is_ascii_alphanumeric() || b"._-@".contains(&byte) }),
                "Enter a valid SSH user."
            );
            ensure!(
                !ssh.identity_file.contains(['\0', '\n', '\r']),
                "Enter a valid SSH identity file path."
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshTunnel {
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub identity_file: String,
}

impl Default for SshTunnel {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 22,
            user: String::new(),
            identity_file: String::new(),
        }
    }
}

pub(crate) fn ssh_host(value: &str) -> Result<url::Host> {
    let value = value.trim();
    if let Ok(ip) = value.parse::<std::net::Ipv6Addr>() {
        return Ok(url::Host::Ipv6(ip));
    }
    let host = url::Host::parse(value)?;
    if let url::Host::Domain(domain) = &host {
        ensure!(
            !domain.starts_with('-')
                && domain
                    .bytes()
                    .all(|byte| { byte.is_ascii_alphanumeric() || b"._-".contains(&byte) }),
            "Enter a hostname or IP address."
        );
    }
    Ok(host)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SslMode {
    Disabled,
    Preferred,
    Required,
    VerifyCa,
    VerifyIdentity,
}

impl SslMode {
    pub(crate) const ALL: [Self; 5] = [
        Self::Disabled,
        Self::Preferred,
        Self::Required,
        Self::VerifyCa,
        Self::VerifyIdentity,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "DISABLED",
            Self::Preferred => "PREFERRED",
            Self::Required => "REQUIRED",
            Self::VerifyCa => "VERIFY_CA",
            Self::VerifyIdentity => "VERIFY_IDENTITY",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PasswordStore {
    #[default]
    Keyring,
    EncryptedFile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Credential {
    pub id: Uuid,
    pub store: PasswordStore,
}

#[derive(Clone, Default)]
pub(crate) struct PasswordInput {
    pub password: Zeroizing<String>,
    pub passphrase: Zeroizing<String>,
    pub confirmation: Zeroizing<String>,
    pub store: PasswordStore,
    pub clear: bool,
}
