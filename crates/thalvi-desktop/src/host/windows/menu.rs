//! Picks a pull request from an app's open menu, only once UI Automation shows it selected.

use std::time::{Duration, Instant};

use super::{Target, VK_TAB, Win32, Windows, nothing_typed, tap};
use crate::host::{HostError, Linking};

/// T3 Code's accessible name for its pull request menu; in another language nothing matches.
pub(super) const PULL_REQUESTS: &str = "Pull requests";
/// T3 Code waits 180 ms before it looks a pull request up, and Chromium shares its page only a
/// moment after the first read.
const LINK_WAIT: Duration = Duration::from_secs(3);
const LINK_POLL: Duration = Duration::from_millis(50);
/// Caps the polls when reads return at once, as the test seam's do.
const LINK_POLLS: u32 = 60;

impl<A: Win32> Windows<A> {
    /// Polls the bound window's pull request menu and presses Tab once it selects exactly #`number`.
    pub(super) fn pick_reference(
        &self,
        target: &Target,
        number: u32,
    ) -> Result<Linking, HostError> {
        let window = target
            .window()
            .ok_or_else(|| nothing_typed("There was no window to link the pull request in."))?;
        let process = self.live_process(target)?;
        self.check_input_reaches(&process)?;
        let token = format!("#{number}");
        let started = Instant::now();
        for _ in 0..LINK_POLLS {
            let offered = self
                .api
                .selected_in_list(window, PULL_REQUESTS)
                .is_some_and(|name| name.split_whitespace().any(|word| word == token));
            if offered {
                if !self.in_front(window) {
                    return Err(nothing_typed(
                        "The window changed before Thalvi could link the pull request.",
                    ));
                }
                self.send(
                    &tap(VK_TAB),
                    "Thalvi may or may not have picked the pull request. Check the window.",
                )?;
                return Ok(Linking::Linked);
            }
            if started.elapsed() >= LINK_WAIT {
                break;
            }
            self.api.sleep(LINK_POLL);
        }
        Ok(Linking::NotOffered)
    }
}
