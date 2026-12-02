use std::fs::{self, File};
use std::io::{BufReader, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use age::secrecy::SecretString;
use anyhow::{Context, Result, anyhow, ensure};
use keyring::Entry;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{Credential, PasswordInput, PasswordStore, write_atomic};

const SERVICE: &str = "dolphin";

fn keyring(id: Uuid) -> Result<Entry> {
    Entry::store_status().as_ref().map_err(|error| {
        anyhow!("Secret Service is unavailable: {error}. Unlock it or choose Encrypted file.")
    })?;
    Entry::new(SERVICE, &id.to_string()).context("Could not open the Secret Service entry")
}

fn file_path(directory: &Path, id: Uuid) -> PathBuf {
    directory.join("passwords").join(format!("{id}.age"))
}

fn passphrase(input: &str) -> Result<SecretString> {
    ensure!(
        !input.is_empty(),
        "Enter the passphrase for the encrypted password file."
    );
    Ok(SecretString::from(input))
}

pub(super) fn write(directory: &Path, credential: Credential, input: &PasswordInput) -> Result<()> {
    match credential.store {
        PasswordStore::Keyring => keyring(credential.id)?
            .set_password(&input.password)
            .context("Could not save the password to Secret Service. Unlock it or choose Encrypted file."),
        PasswordStore::EncryptedFile => {
            let encryptor = age::Encryptor::with_user_passphrase(passphrase(&input.passphrase)?);
            ensure!(input.passphrase == input.confirmation, "The file passphrases do not match.");
            let path = file_path(directory, credential.id);
            let parent = path.parent().context("Missing passwords directory")?;
            fs::create_dir_all(parent)?;
            write_atomic(&path, |file| {
                let mut writer = encryptor.wrap_output(file)?;
                writer.write_all(input.password.as_bytes())?;
                writer.finish()?;
                Ok(())
            })
            .context("Could not write the encrypted password file")?;
            File::open(parent)?.sync_all().context("Could not sync the passwords directory")
        }
    }
}

pub(super) fn read(
    directory: &Path,
    credential: Credential,
    input: &str,
) -> Result<Zeroizing<String>> {
    match credential.store {
        PasswordStore::Keyring => keyring(credential.id)?
            .get_password()
            .map(Zeroizing::new)
            .context("Could not read the saved password from Secret Service"),
        PasswordStore::EncryptedFile => {
            let identity = age::scrypt::Identity::new(passphrase(input)?);
            let file = File::open(file_path(directory, credential.id))
                .context("Could not open the encrypted password file")?;
            let decryptor = age::Decryptor::new_buffered(BufReader::new(file))
                .context("Could not read the encrypted password file")?;
            let mut reader = decryptor
                .decrypt([&identity as &dyn age::Identity].into_iter())
                .context("Could not unlock the password file. Check the passphrase.")?;
            let mut password = Zeroizing::new(String::new());
            reader
                .read_to_string(&mut password)
                .context("Could not read the unlocked password")?;
            Ok(password)
        }
    }
}

pub(super) fn delete(directory: &Path, credential: Credential) -> Result<()> {
    match credential.store {
        PasswordStore::Keyring => match keyring(credential.id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error.into()),
        },
        PasswordStore::EncryptedFile => {
            match fs::remove_file(file_path(directory, credential.id)) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
            }
        }
    }
}
