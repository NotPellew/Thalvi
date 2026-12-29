//! Owns API keys: where each one is kept, and the credential store of the operating system.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use keyring_core::{CredentialStore, Entry, Error};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};

use crate::config::DesktopConfig;
use crate::host::Desktop;
use crate::writing::Writing;

/// The service every item of Thalvi's is stored under.
pub const SERVICE: &str = "thalvi";

/// The account of the writing endpoint's key; a speech server's is its entry id.
pub const WRITING: &str = "writing";

/// An endpoint's API key and where it is kept. Its debug output leaves the key out.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum ApiKey {
    #[default]
    None,
    /// In plain text in `desktop.json`: no credential store was there, or it `refused` the key.
    Plain { key: String, refused: bool },
    /// In the credential store, and read from it.
    Stored(String),
    /// In the credential store, which did not give it.
    Unread,
}

/// The value of `key` in the file: where an endpoint's key is instead of in the file.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Place {
    Keyring,
}

impl ApiKey {
    /// The key the file means. A key written into the file replaces the stored one.
    pub(crate) fn from_file(api_key: String, place: Option<Place>) -> Self {
        match place {
            Some(Place::Keyring) if api_key.is_empty() => Self::Unread,
            _ => api_key.into(),
        }
    }

    /// The key as requests send it; empty when there is none to send.
    #[must_use]
    pub fn value(&self) -> &str {
        match self {
            Self::Plain { key, .. } | Self::Stored(key) => key,
            Self::None | Self::Unread => "",
        }
    }

    /// Whether the credential store holds it.
    #[must_use]
    pub fn in_keyring(&self) -> bool {
        matches!(self, Self::Stored(_) | Self::Unread)
    }

    /// What Settings warns about beside the key.
    #[must_use]
    pub fn warning(&self) -> Option<String> {
        match self {
            Self::None | Self::Stored(_) => None,
            Self::Plain { refused: false, .. } => Some(format!(
                "This key is stored in plain text in desktop.json because {}.",
                Desktop::NO_KEYRING
            )),
            Self::Plain { refused: true, .. } => Some(format!(
                "This key is stored in plain text in desktop.json because the {} did not take it. Thalvi tries again at its next start.",
                Desktop::KEYRING
            )),
            Self::Unread => Some(format!(
                "This key could not be read from the {}, so requests go without it. Restart Thalvi to try again, or enter the key again.",
                Desktop::KEYRING
            )),
        }
    }
}

impl From<String> for ApiKey {
    fn from(key: String) -> Self {
        if key.is_empty() {
            Self::None
        } else {
            Self::Plain {
                key,
                refused: false,
            }
        }
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::None => "None",
            Self::Plain { .. } => "Plain",
            Self::Stored(_) => "Stored",
            Self::Unread => "Unread",
        })
    }
}

/// The fields of the file: `api_key` with the key itself, or `key` with where it is.
impl Serialize for ApiKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut fields = serializer.serialize_map(Some(1))?;
        if self.in_keyring() {
            fields.serialize_entry("key", "keyring")?;
        } else {
            fields.serialize_entry("api_key", self.value())?;
        }
        fields.end()
    }
}

/// Whether two accounts name one item. Windows ignores the case of a credential's name.
#[must_use]
pub fn same_account(one: &str, other: &str) -> bool {
    one.to_lowercase() == other.to_lowercase()
}

impl DesktopConfig {
    /// The API key of every endpoint that can have one, by its account in the credential store.
    pub fn api_keys(&self) -> impl Iterator<Item = (&str, &ApiKey)> {
        let speech = self.stt.entries.live().iter();
        let writing = self.writing.as_ref().and_then(Writing::api_key);
        speech
            .filter_map(|entry| Some((entry.id.as_str(), entry.kind.api_key()?)))
            .chain(writing.map(|key| (WRITING, key)))
    }

    /// As [`Self::api_keys`], to change what is known of each key.
    pub fn api_keys_mut(&mut self) -> impl Iterator<Item = (&str, &mut ApiKey)> {
        let speech = self.stt.entries.live_mut().iter_mut();
        let writing = self.writing.as_mut().and_then(Writing::api_key_mut);
        speech
            .filter_map(|entry| Some((entry.id.as_str(), entry.kind.api_key_mut()?)))
            .chain(writing.map(|key| (WRITING, key)))
    }
}

/// Why the credential store could not be used. Neither the message nor the debug output holds a key.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum KeyringError {
    /// None is running, or the user left it locked.
    #[error("{}", Desktop::NO_KEYRING)]
    Unavailable,
    #[error("{0}")]
    Refused(String),
}

impl From<Error> for KeyringError {
    fn from(error: Error) -> Self {
        match error {
            Error::NoStorageAccess(_) => Self::Unavailable,
            error => Self::Refused(error.to_string()),
        }
    }
}

/// An open credential store, as Thalvi uses it: one key per account.
pub trait Items {
    fn get(&self, account: &str) -> Result<Option<String>, KeyringError>;
    fn set(&self, account: &str, key: &str) -> Result<(), KeyringError>;
    /// Deletes the item; one that is already gone is fine.
    fn delete(&self, account: &str) -> Result<(), KeyringError>;
}

struct OsItems {
    store: Arc<CredentialStore>,
    service: &'static str,
}

impl OsItems {
    fn item(&self, account: &str) -> Result<Entry, KeyringError> {
        Ok(Entry::new_in_store(&self.store, self.service, account)?)
    }
}

impl Items for OsItems {
    fn get(&self, account: &str) -> Result<Option<String>, KeyringError> {
        match self.item(account)?.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(Error::NoEntry) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn set(&self, account: &str, key: &str) -> Result<(), KeyringError> {
        let item = self.item(account)?;
        item.set_password(key)?;
        if let Some(name) = Desktop::KEYRING_ACCOUNT {
            item.update_attributes(&HashMap::from([(name, account)]))?;
        }
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), KeyringError> {
        match self.item(account)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

type Open = dyn Fn() -> Result<Box<dyn Items>, KeyringError> + Send + Sync;

/// The way to the credential store. It is opened for each use, so one that starts or restarts
/// while Thalvi runs is found.
#[derive(Clone)]
pub struct Keyring(Arc<Open>);

impl fmt::Debug for Keyring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Keyring")
    }
}

impl Keyring {
    pub fn new(
        open: impl Fn() -> Result<Box<dyn Items>, KeyringError> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(open))
    }

    /// The operating system's credential store, with its items under `service`.
    #[must_use]
    pub fn os(service: &'static str) -> Self {
        Self::new(move || {
            let store = Desktop::open_keyring().map_err(|error| {
                tracing::warn!("The credential store could not be opened: {error}");
                KeyringError::Unavailable
            })?;
            Ok(Box::new(OsItems { store, service }))
        })
    }

    /// Stores each account's key and reads every one back.
    ///
    /// # Errors
    /// Why a key was not stored, in which case the store is as it was.
    pub fn put(&self, keys: &[(String, String)]) -> Result<Changed, KeyringError> {
        self.change(|changed| {
            for (account, key) in keys {
                changed.remember(account)?;
                changed.items.set(account, key)?;
            }
            for (account, key) in keys {
                if changed.items.get(account)?.as_ref() != Some(key) {
                    return Err(KeyringError::Refused(
                        "a key read back was not the one that was stored".to_owned(),
                    ));
                }
            }
            Ok(())
        })
    }

    /// Deletes the items of `accounts`.
    ///
    /// # Errors
    /// Why an item was not deleted, in which case the store is as it was.
    pub fn remove(&self, accounts: &[String]) -> Result<Changed, KeyringError> {
        self.change(|changed| {
            for account in accounts {
                changed.remember(account)?;
                changed.items.delete(account)?;
            }
            Ok(())
        })
    }

    fn change(
        &self,
        change: impl FnOnce(&mut Changed) -> Result<(), KeyringError>,
    ) -> Result<Changed, KeyringError> {
        let mut changed = Changed {
            items: (self.0)()?,
            before: Vec::new(),
        };
        match change(&mut changed) {
            Ok(()) => Ok(changed),
            Err(error) => {
                changed.undo();
                Err(error)
            }
        }
    }

    /// Reads the keys `config` keeps in the store. One that cannot be read stays
    /// [`ApiKey::Unread`].
    ///
    /// # Errors
    /// Why the first of them could not be read.
    pub fn fill(&self, config: &mut DesktopConfig) -> Result<(), KeyringError> {
        if !config.api_keys().any(|(_, key)| *key == ApiKey::Unread) {
            return Ok(());
        }
        let items = (self.0)()?;
        let mut result = Ok(());
        for (account, key) in config.api_keys_mut() {
            if *key != ApiKey::Unread {
                continue;
            }
            let problem = match items.get(account) {
                Ok(Some(stored)) => {
                    *key = ApiKey::Stored(stored);
                    continue;
                }
                Ok(None) => KeyringError::Refused(format!("it has no key for “{account}”")),
                // Asking for the next key would ask the user to unlock the store again.
                Err(KeyringError::Unavailable) => return Err(KeyringError::Unavailable),
                Err(error) => error,
            };
            result = result.and(Err(problem));
        }
        result
    }
}

/// A change the credential store took, and what it held before.
pub struct Changed {
    items: Box<dyn Items>,
    before: Vec<(String, Option<String>)>,
}

impl Changed {
    fn remember(&mut self, account: &str) -> Result<(), KeyringError> {
        let before = self.items.get(account)?;
        self.before.push((account.to_owned(), before));
        Ok(())
    }

    /// Puts back what the store held.
    pub fn undo(self) {
        for (account, before) in self.before.iter().rev() {
            let restored = match before {
                Some(key) => self.items.set(account, key),
                None => self.items.delete(account),
            };
            if let Err(error) = restored {
                tracing::warn!("The stored key of {account} could not be put back: {error}");
            }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn the_credential_manager_keeps_replaces_and_deletes_a_key() {
        let account = format!("test-{}", std::process::id());
        let keyring = Keyring::os("thalvi-test");
        let stored = || (keyring.0)().unwrap().get(&account).unwrap();
        let put = |key: &str| keyring.put(&[(account.clone(), key.to_owned())]).unwrap();

        assert_eq!(stored(), None);
        put("first");
        assert_eq!(stored().as_deref(), Some("first"));
        put("second").undo();
        assert_eq!(stored().as_deref(), Some("first"), "undone");
        keyring.remove(std::slice::from_ref(&account)).unwrap();
        assert_eq!(stored(), None);
        keyring.remove(std::slice::from_ref(&account)).unwrap();
    }
}
