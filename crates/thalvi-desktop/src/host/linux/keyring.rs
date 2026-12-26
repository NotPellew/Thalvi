//! The Secret Service: GNOME Keyring or `KWallet`.

use std::sync::Arc;

use keyring_core::CredentialStore;

use super::Desktop;

impl Desktop {
    /// What messages call the credential store.
    pub const KEYRING: &str = "keyring";

    /// Why a key is not in the credential store when there is none.
    pub const NO_KEYRING: &str = "no keyring (GNOME Keyring or KWallet) is running";

    /// The Secret Service of this session.
    ///
    /// # Errors
    /// Why none answers.
    pub fn open_keyring() -> keyring_core::Result<Arc<CredentialStore>> {
        let store = zbus_secret_service_keyring_store::Store::new()?;
        Ok(store)
    }

    /// The attribute to add with an item's account: the store crate calls it `username`, and tools
    /// such as `secret-tool` look for `account`.
    pub const KEYRING_ACCOUNT: Option<&str> = Some("account");
}
