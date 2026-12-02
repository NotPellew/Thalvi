//! A clipboard a test holds, reads and replaces, standing in for the data-control protocols.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use super::{Format, Offer, Raw, Set, Why};

/// A clipboard with a fake desktop behind it.
#[derive(Clone)]
pub struct FakeClipboard {
    state: Arc<Mutex<State>>,
}

struct State {
    /// Every format the selection holds.
    formats: Vec<Format>,
    /// Thalvi's offer of it, while Thalvi owns the selection.
    offer: Option<Offer>,
    /// The MIME types of an offer whose owner exited without a `selection(null)` reaching the
    /// long-lived device: it still lists them and reads them as empty.
    dead: Option<Vec<String>>,
    /// Formats that cannot be read, and why.
    unreadable: HashMap<String, Why>,
    /// Every selection Thalvi offered, in order.
    writes: Vec<Vec<Format>>,
    /// Whether this desktop speaks a data-control protocol at all.
    protocol: bool,
}

impl Default for FakeClipboard {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                formats: Vec::new(),
                offer: None,
                dead: None,
                unreadable: HashMap::new(),
                writes: Vec::new(),
                protocol: false,
            })),
        }
    }
}

impl FakeClipboard {
    /// A desktop with neither data-control protocol.
    #[must_use]
    pub fn absent() -> Self {
        Self::default()
    }

    /// A desktop whose clipboard holds `formats`.
    #[must_use]
    pub fn holding(formats: Vec<Format>) -> Self {
        let clipboard = Self::default();
        {
            let mut state = clipboard.state();
            state.protocol = true;
            state.formats = formats;
        }
        clipboard
    }

    /// Another program copies `formats`, so Thalvi no longer owns the selection.
    pub fn copied(&self, formats: Vec<Format>) {
        let mut state = self.state();
        if let Some(offer) = state.offer.take() {
            offer.take();
        }
        state.dead = None;
        state.formats = formats;
    }

    /// The program that owns the selection exits: the clipboard is empty, but the long-lived
    /// device is not told, as on Hyprland.
    pub fn owner_exited(&self) {
        let mut state = self.state();
        let mimes = state
            .formats
            .iter()
            .map(|format| format.mime().to_owned())
            .collect();
        state.dead = Some(mimes);
        state.formats = Vec::new();
    }

    /// Leaves `mime` out of what can be read, as a program that does not answer it.
    #[must_use]
    pub fn unreadable(self, mime: &str) -> Self {
        self.state()
            .unreadable
            .insert(mime.to_owned(), Why::Unreadable);
        self
    }

    /// What the clipboard holds now.
    #[must_use]
    pub fn formats(&self) -> Vec<Format> {
        self.state().formats.clone()
    }

    /// Every selection Thalvi offered, in order.
    #[must_use]
    pub fn writes(&self) -> Vec<Vec<Format>> {
        self.state().writes.clone()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Raw for FakeClipboard {
    fn look(&self) -> Result<(), Why> {
        self.state().dead = None;
        Ok(())
    }

    fn offered(&self) -> Result<Vec<String>, Why> {
        let state = self.state();
        if let Some(dead) = &state.dead {
            return Ok(dead.clone());
        }
        if state.protocol {
            Ok(state
                .formats
                .iter()
                .map(|format| format.mime().to_owned())
                .collect())
        } else {
            Err(Why::NoProtocol)
        }
    }

    fn read(&self, mime: &str, limit: usize, _deadline: Instant) -> Result<Vec<u8>, Why> {
        let state = self.state();
        if let Some(why) = state.unreadable.get(mime) {
            return Err(*why);
        }
        if state
            .dead
            .as_ref()
            .is_some_and(|dead| dead.iter().any(|dead| dead == mime))
        {
            return Ok(Vec::new());
        }
        let format = state
            .formats
            .iter()
            .find(|format| format.mime() == mime)
            .ok_or(Why::Unreadable)?;
        if format.bytes().len() > limit {
            return Err(Why::TooLarge);
        }
        Ok(format.bytes().to_vec())
    }

    fn set(&self, gate: Option<&Offer>, formats: Vec<Format>) -> Result<Set, Why> {
        let mut state = self.state();
        if !state.protocol {
            return Err(Why::NoProtocol);
        }
        if let Some(gate) = gate {
            let owned = state
                .offer
                .as_ref()
                .is_some_and(|offer| offer.same(gate) && offer.is_current());
            if !owned {
                return Ok(Set::Newer);
            }
        }
        if let Some(offer) = state.offer.take() {
            offer.take();
        }
        state.dead = None;
        state.formats = formats.clone();
        state.writes.push(formats.clone());
        if formats.is_empty() {
            return Ok(Set::Offered(None));
        }
        let offer = Offer::new();
        state.offer = Some(offer.clone());
        Ok(Set::Offered(Some(offer)))
    }

    fn current(&self, offer: &Offer) -> bool {
        offer.is_current()
    }
}

impl Offer {
    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.taken, &other.taken)
    }
}
