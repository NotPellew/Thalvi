//! The keys Thalvi watches on Hyprland: the hold keys, Enter and the Control key.

use std::sync::{Arc, LazyLock};

use super::Hyprland;
use super::hold_binds::{self, Events, Installed};
use crate::hold::{HoldChange, KeyBind, KeyName, ListKey};
use crate::host::command::SystemRunner;
use crate::host::{HoldReport, HoldSource, HostError};

impl Hyprland {
    /// The keys a config without hold keys gets: the dictate key, then the audio key. Hyprland takes
    /// no modifier on them.
    #[must_use]
    pub fn default_hold_keys() -> (KeyName, KeyName) {
        (KeyName::f9(), KeyName::f10())
    }

    /// Refuses the keys Hyprland cannot bind without binding anything.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when a key has a modifier.
    pub fn check_hold_keys(keys: &[KeyBind]) -> Result<(), HostError> {
        hold_binds::check(keys)
    }

    /// Uses the running program's `key` command outside the picker and ordered events inside it.
    /// `on_enter` hears each press of Enter, which the focused app gets too.
    /// The binds go when the watch is dropped and come back after a reload.
    ///
    /// [`HoldSource::Refused`] when another bind holds a key or Hyprland refuses the binds; its
    /// watch binds them at the next config reload that allows it.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when a key is not F1 to F12 alone or the program path cannot be bound.
    pub fn watch_hold_keys(
        keys: &[KeyBind],
        on_change: impl Fn(usize, HoldChange) + Send + 'static,
        on_list_key: impl Fn(ListKey) + Send + 'static,
        on_enter: impl Fn() + Send + 'static,
        on_problem: impl Fn(HoldReport) + Send + Sync + 'static,
    ) -> Result<HoldSource, HostError> {
        /// Shared by every watch, since a key change has two at once.
        static INSTALLED: LazyLock<Installed> = LazyLock::new(Installed::default);
        // The mounted binary, not `$APPIMAGE`: the AppImage's `AppRun` waits up to 1 s on the desktop portal per press.
        let exe = std::env::current_exe().map_err(|_| {
            HostError::Unsupported(
                "Thalvi could not find its own program file, so the hold keys cannot be bound."
                    .to_owned(),
            )
        })?;
        hold_binds::bind(
            Arc::new(SystemRunner),
            INSTALLED.clone(),
            &exe,
            keys,
            Events::system().map(|events| events.with_picker(on_change, on_list_key, on_enter)),
            on_problem,
        )
    }

    /// Binds the Control key in Hyprland to the running program's `control-toggle` command, which
    /// reports the press to the running app, so `_on_press` is not called. The bind goes when the
    /// watch is dropped, and comes back after a config reload. Later refusals go to `on_problem`.
    ///
    /// [`HoldSource::Refused`] when another bind holds the key or Hyprland refuses the bind; its
    /// watch binds it at the next config reload that allows it.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when the key is not F1 to F12 alone or the program path cannot be bound.
    pub fn watch_control_key(
        key: &KeyName,
        _on_press: impl Fn() + Send + Sync + 'static,
        on_problem: impl Fn(HoldReport) + Send + Sync + 'static,
    ) -> Result<HoldSource, HostError> {
        /// Shared by every Control key watch, since a key change has two at once.
        static INSTALLED: LazyLock<Installed> = LazyLock::new(Installed::default);
        let exe = std::env::current_exe().map_err(|_| {
            HostError::Unsupported(
                "Thalvi could not find its own program file, so the Control key cannot be bound."
                    .to_owned(),
            )
        })?;
        hold_binds::bind_control(
            Arc::new(SystemRunner),
            INSTALLED.clone(),
            &exe,
            key,
            Events::system(),
            on_problem,
        )
    }
}
