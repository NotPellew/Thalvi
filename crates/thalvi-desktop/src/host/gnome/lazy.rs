//! The lazy portal connection: connects on the first call only, so with the paste-keys switch
//! off the app never touches the portal.

use std::sync::{Mutex, PoisonError};

use super::portal::{Portal, PortalFailure, RemoteDesktop};

/// Connects to the portal on the first call only, so with the paste-keys switch off the app
/// never touches the portal. A failed connect is not remembered: the next call tries again,
/// so a portal that was not ready yet can answer later. [`reset`](Portal::reset) drops the
/// cached connection, so turning the switch off and on connects again.
pub struct LazyPortal {
    connect: fn() -> Result<std::sync::Arc<dyn Portal>, PortalFailure>,
    connection: Mutex<Option<std::sync::Arc<dyn Portal>>>,
}

impl Default for LazyPortal {
    fn default() -> Self {
        Self::new(|| {
            RemoteDesktop::connect()
                .map(|portal| std::sync::Arc::new(portal) as std::sync::Arc<dyn Portal>)
        })
    }
}

impl LazyPortal {
    pub(super) fn new(connect: fn() -> Result<std::sync::Arc<dyn Portal>, PortalFailure>) -> Self {
        Self {
            connect,
            connection: Mutex::new(None),
        }
    }

    fn get(&self) -> Result<std::sync::Arc<dyn Portal>, PortalFailure> {
        let mut slot = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(portal) = slot.as_ref() {
            return Ok(portal.clone());
        }
        let portal = (self.connect)()?;
        *slot = Some(portal.clone());
        Ok(portal)
    }
}

impl Portal for LazyPortal {
    fn open(&self, restore_token: Option<&str>) -> Result<super::portal::Opened, PortalFailure> {
        self.get()?.open(restore_token)
    }

    fn key(
        &self,
        session: &super::portal::Session,
        keycode: i32,
        pressed: bool,
    ) -> Result<(), PortalFailure> {
        self.get()?.key(session, keycode, pressed)
    }

    fn close(&self, session: &super::portal::Session) -> Result<(), PortalFailure> {
        self.get()?.close(session)
    }

    fn reset(&self) {
        let mut slot = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = None;
    }
}
