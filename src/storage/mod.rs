//! Persistence for configuration, history, and secrets.

mod editor;
mod library;
mod preferences;
mod profile;
mod secrets;

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::BaseDirs;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zeroize::Zeroizing;

pub(crate) use editor::{Draft, Workspace};
pub(crate) use library::{HistoryEntry, HistorySnapshot, MAX_HISTORY, Outcome, Snippet};
pub(crate) use preferences::{EditorFont, FONT_SIZES, MAX_ROWS, Preferences, Theme};
pub(crate) use profile::ssh_host;
pub(crate) use profile::{Credential, PasswordInput, PasswordStore};
pub use profile::{Engine, Profile, SshTunnel, SslMode};

#[derive(Clone, Default, Serialize, Deserialize)]
struct Connections {
    profiles: Vec<Profile>,
}

pub(crate) struct Storage {
    directory: PathBuf,
    editor_directory: PathBuf,
    connections: Connections,
    _lock: File,
}

impl Storage {
    pub fn open() -> Result<Self> {
        let paths = BaseDirs::new().context("Could not find the user config directory")?;
        let mut storage = Self::open_at(paths.config_dir().join("dolphin"))?;
        storage.editor_directory = paths
            .state_dir()
            .unwrap_or_else(|| paths.data_local_dir())
            .join("dolphin");
        Ok(storage)
    }

    fn open_at(directory: PathBuf) -> Result<Self> {
        fs::create_dir_all(&directory).context("Could not create the Dolphin config directory")?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(directory.join("connections.lock"))
            .context("Could not open the connections lock file")?;
        lock.try_lock()
            .context("Close any other Dolphin window before opening this connection library")?;

        let path = directory.join("connections.toml");
        let connections = match fs::read_to_string(&path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("Invalid {}", path.display()))?
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Connections::default(),
            Err(error) => {
                return Err(error).with_context(|| format!("Could not read {}", path.display()));
            }
        };

        Ok(Self {
            editor_directory: directory.join("state"),
            directory,
            connections,
            _lock: lock,
        })
    }

    pub fn profiles(&self) -> &[Profile] {
        &self.connections.profiles
    }

    pub fn password(&self, profile: &Profile, input: PasswordInput) -> Result<Zeroizing<String>> {
        if profile.engine == Engine::Sqlite {
            return Ok(Zeroizing::default());
        }
        if !input.password.is_empty() || input.clear {
            return Ok(input.password);
        }
        profile.credential.map_or_else(
            || Ok(Zeroizing::default()),
            |credential| secrets::read(&self.directory, credential, &input.passphrase),
        )
    }

    pub fn save(&mut self, mut profile: Profile, input: &PasswordInput) -> Result<Option<String>> {
        let mut next = self.connections.clone();
        let existing = next
            .profiles
            .iter_mut()
            .find(|saved| saved.id == profile.id);
        let old = existing.as_ref().and_then(|saved| saved.credential);

        let new = if profile.engine == Engine::Sqlite {
            None
        } else if !input.password.is_empty() {
            let credential = Credential {
                id: Uuid::new_v4(),
                store: input.store,
            };
            secrets::write(&self.directory, credential, input)?;
            profile.credential = Some(credential);
            Some(credential)
        } else {
            if input.clear {
                profile.credential = None;
            }
            None
        };

        if let Some(saved) = existing {
            *saved = profile;
        } else {
            next.profiles.push(profile);
        }

        // The current profile keeps its old credential until the new TOML is published.
        if let Err(error) = self.commit(next) {
            return match self.remove_unused(new) {
                Some(warning) => Err(error.context(warning)),
                None => Err(error),
            };
        }
        Ok(self.finish_change(old))
    }

    pub fn delete(&mut self, id: Uuid) -> Result<Option<String>> {
        let mut next = self.connections.clone();
        let index = next
            .profiles
            .iter()
            .position(|saved| saved.id == id)
            .context("This connection no longer exists")?;
        let old = next.profiles.remove(index).credential;
        self.commit(next)?;
        Ok(self.finish_change(old))
    }

    fn commit(&mut self, next: Connections) -> Result<()> {
        let text = toml::to_string_pretty(&next).context("Could not encode the connections")?;
        write_atomic(&self.directory.join("connections.toml"), |file| {
            file.write_all(text.as_bytes())?;
            Ok(())
        })
        .context("Could not save connections.toml")?;
        self.connections = next;
        Ok(())
    }

    fn remove_unused(&self, credential: Option<Credential>) -> Option<String> {
        let credential = credential?;
        if self
            .profiles()
            .iter()
            .any(|profile| profile.credential == Some(credential))
        {
            return None;
        }
        secrets::delete(&self.directory, credential)
            .err()
            .map(|error| {
                format!(
                    "Could not remove unused password {} from {:?}: {error:#}",
                    credential.id, credential.store
                )
            })
    }

    fn finish_change(&self, old: Option<Credential>) -> Option<String> {
        match File::open(&self.directory).and_then(|directory| directory.sync_all()) {
            Ok(()) => self.remove_unused(old),
            Err(error) => Some(format!(
                "Could not sync the Dolphin config directory: {error}"
            )),
        }
    }
}

pub(crate) fn write_atomic(path: &Path, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    let parent = path.parent().context("Missing destination directory")?;
    let mut temporary = NamedTempFile::new_in(parent)?;
    write(temporary.as_file_mut())?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn profile_toml_round_trip() {
        let profile = Profile {
            name: "Dolphin dev 🐬".into(),
            host: "db.example.test".into(),
            port: 3307,
            user: "test".into(),
            schema: "dev".into(),
            ssl_mode: SslMode::VerifyIdentity,
            timeout_seconds: 8,
            color: [23, 45, 67],
            credential: Some(Credential {
                id: Uuid::new_v4(),
                store: PasswordStore::Keyring,
            }),
            ..Profile::default()
        };
        let original = Connections {
            profiles: vec![profile.clone()],
        };
        let text = toml::to_string_pretty(&original).unwrap();
        let decoded: Connections = toml::from_str(&text).unwrap();
        assert_eq!(decoded.profiles, std::slice::from_ref(&profile));
        let legacy = text
            .lines()
            .filter(|line| !line.starts_with("engine =") && !line.starts_with("database ="))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            toml::from_str::<Connections>(&legacy).unwrap().profiles,
            [profile]
        );
    }

    #[test]
    fn ssh_settings_round_trip_and_validate_hosts() {
        let mut profile = Profile {
            name: "Private database".into(),
            user: "dolphin".into(),
            host: "::1".into(),
            ssh: Some(SshTunnel {
                host: "jump.example.test".into(),
                user: "ops".into(),
                identity_file: "/tmp/example key".into(),
                ..SshTunnel::default()
            }),
            ..Profile::default()
        };
        profile.validate().unwrap();
        let text = toml::to_string(&profile).unwrap();
        assert_eq!(toml::from_str::<Profile>(&text).unwrap(), profile);
        profile.host = "private.example:3306".into();
        assert!(profile.validate().is_err());
    }

    #[test]
    fn encrypted_password_survives_reload_and_is_retained_by_a_duplicate() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_path_buf();
        let profile = Profile {
            name: "dev".into(),
            user: "test".into(),
            ..Profile::default()
        };
        let password = "database-test-password🐬";
        let passphrase = "test encryption passphrase";
        let input = PasswordInput {
            password: Zeroizing::new(password.into()),
            passphrase: Zeroizing::new(passphrase.into()),
            confirmation: Zeroizing::new(passphrase.into()),
            store: PasswordStore::EncryptedFile,
            ..PasswordInput::default()
        };
        let mut storage = Storage::open_at(path.clone()).unwrap();
        assert!(storage.save(profile, &input).unwrap().is_none());
        let original = storage.profiles()[0].clone();
        let duplicate = original.duplicate();
        let duplicate_id = duplicate.id;
        assert!(
            storage
                .save(duplicate, &PasswordInput::default())
                .unwrap()
                .is_none()
        );
        drop(storage);

        let config = fs::read_to_string(path.join("connections.toml")).unwrap();
        assert!(!config.contains(password));
        assert!(!config.contains(passphrase));
        let encrypted_path = path
            .join("passwords")
            .join(format!("{}.age", original.credential.unwrap().id));
        assert_eq!(
            fs::metadata(&encrypted_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let ciphertext = fs::read(&encrypted_path).unwrap();
        assert!(
            !ciphertext
                .windows(password.len())
                .any(|bytes| bytes == password.as_bytes())
        );
        let mut reopened = Storage::open_at(path).unwrap();
        assert!(reopened.delete(original.id).unwrap().is_none());
        let saved = &reopened.profiles()[0];
        assert_eq!(saved.id, duplicate_id);
        assert!(reopened.password(saved, PasswordInput::default()).is_err());
        let unlock = PasswordInput {
            passphrase: Zeroizing::new(passphrase.into()),
            ..PasswordInput::default()
        };
        assert_eq!(&*reopened.password(saved, unlock).unwrap(), password);
        assert!(reopened.delete(duplicate_id).unwrap().is_none());
        assert!(!encrypted_path.exists());
    }
}
