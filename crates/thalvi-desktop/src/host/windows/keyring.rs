//! The Windows Credential Manager.

use std::sync::Arc;

use keyring_core::CredentialStore;

use super::Windows;

impl Windows {
    /// What messages call the credential store.
    pub const KEYRING: &str = "Windows Credential Manager";

    /// Why a key is not in the credential store when there is none.
    pub const NO_KEYRING: &str = "the Windows Credential Manager is not available";

    /// The Credential Manager of this user.
    ///
    /// # Errors
    /// Why it cannot be used.
    pub fn open_keyring() -> keyring_core::Result<Arc<CredentialStore>> {
        let store = windows_native_keyring_store::Store::new()?;
        Ok(store)
    }

    /// The attribute to add with an item's account: none, a credential shows it as its user name.
    pub const KEYRING_ACCOUNT: Option<&str> = None;
}
