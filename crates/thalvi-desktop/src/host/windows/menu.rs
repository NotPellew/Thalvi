//! Picks a pull request from an app's open menu, only once UI Automation shows it selected.

use std::convert::Infallible;

use super::keys::{VK_TAB, tap};
use super::{Target, Win32, Windows, nothing_typed};
use crate::host::{HostError, Linking, Reference};

impl<A: Win32> Windows<A> {
    /// Polls the bound window's menu and presses Tab once it selects exactly `reference`.
    pub(super) fn pick_reference(
        &self,
        target: &Target,
        reference: Reference,
        locked: &dyn Fn() -> bool,
    ) -> Result<Linking, HostError> {
        let window = target
            .window()
            .ok_or_else(|| nothing_typed("There was no window to link the pull request in."))?;
        let process = self.live_process(target)?;
        self.check_input_reaches(&process)?;
        let offered = super::super::offered(
            reference,
            locked,
            |list, _remaining| Ok::<_, Infallible>(self.api.selected_in_list(window, list)),
            |pause| self.api.sleep(pause),
        )
        .unwrap_or_else(|never| match never {});
        if !offered {
            return Ok(Linking::NotOffered);
        }
        if self.api.foreground() != Some(window) {
            return Err(nothing_typed(
                "The window changed before Thalvi could link the pull request.",
            ));
        }
        self.send(
            &tap(VK_TAB),
            "Thalvi may or may not have picked the pull request. Check the window.",
        )?;
        Ok(Linking::Linked)
    }
}
