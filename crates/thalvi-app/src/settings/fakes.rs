//! A credential store in memory for tests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use thalvi_desktop::keyring::{Items, Keyring, KeyringError};

/// What the store does wrong.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Fault {
    #[default]
    None,
    /// No store is running.
    Unavailable,
    /// Writing the key of this account fails.
    Write(&'static str),
    /// This account's key is cut short when it is written.
    Cut(&'static str),
    /// Deleting fails.
    Delete,
}

#[derive(Default)]
struct State {
    items: BTreeMap<String, String>,
    fault: Fault,
}

#[derive(Clone, Default)]
pub(crate) struct FakeKeyring(Arc<Mutex<State>>);

impl FakeKeyring {
    pub(crate) fn keyring(&self) -> Keyring {
        let fake = self.clone();
        Keyring::new(move || match fake.state().fault {
            Fault::Unavailable => Err(KeyringError::Unavailable),
            _ => Ok(Box::new(fake.clone())),
        })
    }

    pub(crate) fn fail(&self, fault: Fault) {
        self.state().fault = fault;
    }

    /// Every account and its key.
    pub(crate) fn items(&self) -> Vec<(String, String)> {
        self.state().items.clone().into_iter().collect()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Items for FakeKeyring {
    fn get(&self, account: &str) -> Result<Option<String>, KeyringError> {
        Ok(self.state().items.get(account).cloned())
    }

    fn set(&self, account: &str, key: &str) -> Result<(), KeyringError> {
        let mut state = self.state();
        let key = match state.fault {
            Fault::Write(refused) if refused == account => {
                return Err(KeyringError::Refused("the disk is full".to_owned()));
            }
            Fault::Cut(cut) if cut == account => key.chars().take(3).collect(),
            _ => key.to_owned(),
        };
        state.items.insert(account.to_owned(), key);
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), KeyringError> {
        let mut state = self.state();
        if state.fault == Fault::Delete {
            return Err(KeyringError::Refused("the item is in use".to_owned()));
        }
        state.items.remove(account);
        Ok(())
    }
}
