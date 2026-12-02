use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub(crate) id: Uuid,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub schema: String,
    pub ssl_mode: SslMode,
    pub timeout_seconds: u32,
    pub color: [u8; 3],
    pub(crate) credential: Option<Credential>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4(),
            name: String::new(),
            host: "localhost".into(),
            port: 3306,
            user: String::new(),
            schema: String::new(),
            ssl_mode: SslMode::Preferred,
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
        ensure!(!self.user.trim().is_empty(), "Enter a database user.");
        ensure!(
            !self.user.contains('\0') && !self.schema.contains('\0'),
            "User and default schema cannot contain NUL characters."
        );
        ensure!(self.port > 0, "Enter a port between 1 and 65535.");
        ensure!(self.timeout_seconds > 0, "Enter a timeout above zero.");
        Ok(())
    }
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
