//! What Thalvi says to a screen reader: the status changes after the microphone stops taking text.

use std::sync::Arc;

use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::host::StatusAnnouncer;

use crate::status::{FailureKind, Status};

const FINISHING: &str = "Finishing";

/// Announces status changes to the desktop's screen reader, in the order they are published.
pub(crate) struct Announcements {
    announcer: Option<Arc<dyn StatusAnnouncer>>,
}

impl Announcements {
    pub(crate) fn new(announcer: Option<Arc<dyn StatusAnnouncer>>) -> Self {
        Self { announcer }
    }

    pub(crate) fn finishing(&self) {
        if let Some(announcer) = self.announcer.as_deref() {
            announcer.announce(FINISHING);
        }
    }

    pub(crate) fn for_change(
        &self,
        previous: &Status,
        next: &Status,
    ) -> Option<(&dyn StatusAnnouncer, String)> {
        Some((self.announcer.as_deref()?, announcement(previous, next)?))
    }
}

/// The words for a change in status, or none while the microphone is still taking text.
fn announcement(previous: &Status, next: &Status) -> Option<String> {
    match next {
        Status::Paused => Some("Paused".to_owned()),
        Status::Finishing { .. } | Status::Transcribing { .. }
            if !matches!(
                previous,
                Status::Finishing { .. } | Status::Transcribing { .. }
            ) =>
        {
            Some(FINISHING.to_owned())
        }
        Status::Writing { .. } | Status::Thinking { .. }
            if !matches!(previous, Status::Writing { .. } | Status::Thinking { .. }) =>
        {
            Some("Writing".to_owned())
        }
        Status::Picking { .. } if !matches!(previous, Status::Picking { .. }) => {
            Some("Paste a recent dictation".to_owned())
        }
        Status::CleaningUp { .. } => Some("Cleaning up".to_owned()),
        Status::Done {
            route: CaptureRoute::Task,
            ..
        } => Some("Task completed".to_owned()),
        Status::Done {
            target: Some(target),
            notice,
            ..
        } => {
            // The text reached the window; name it and keep any extra note (PR not linked,
            // ignored key press) with pull-request numbers masked.
            let extra = notice.strip_prefix("Delivered.").unwrap_or(notice).trim();
            let extra = spoken(extra);
            if extra.is_empty() {
                Some(format!("Sent to {target}"))
            } else {
                Some(format!("Sent to {target}. {extra}"))
            }
        }
        Status::Done { notice, .. } => Some(spoken(notice)),
        Status::Failed {
            notice,
            headline,
            kind,
            ..
        } => Some(failed(previous, *kind, headline, notice)),
        Status::Listening | Status::KeyboardOnly | Status::Loading { .. }
            if matches!(previous, Status::Paused) =>
        {
            Some("Resumed".to_owned())
        }
        _ => None,
    }
}

/// The notice a delivered capture speaks. A pull-request number the app could not link was
/// parsed from the dictated text; mask any digits after a `#` so a screen reader never says
/// dictated words.
fn spoken(notice: &str) -> String {
    let mut parts = notice.split('#');
    let first = parts.next().unwrap_or_default().to_owned();
    parts.fold(first, |said, part| {
        said + "#\u{2026}" + part.trim_start_matches(|c: char| c.is_ascii_digit())
    })
}

/// The settings page a recognizer failure's notice names, taken only from known page titles
/// because the notice can also carry words the recognizer heard. The notice's own pointer is the
/// last one on its first line: the recognizer's name comes before it, dictated text after a break.
fn recognizer_page(notice: &str) -> Option<&'static str> {
    let rest = notice.lines().next()?.rsplit_once("Settings → ")?.1;
    ["Providers", "Speech & spelling"].into_iter().find(|page| {
        rest.strip_prefix(page).is_some_and(|after| {
            after
                .chars()
                .next()
                .is_none_or(|next| !next.is_alphanumeric())
        })
    })
}

/// A failure's short headline and its plain cause; the clipboard-recovery notice carries the
/// dictated text after a line break, which a screen reader must never say.
fn failed(previous: &Status, kind: FailureKind, headline: &str, notice: &str) -> String {
    if kind == FailureKind::Recognizer {
        // A recognizer's own diagnostics may include words it heard.
        let page = recognizer_page(notice).unwrap_or("Speech & spelling");
        return format!("{headline}. See {page} in Settings for details.");
    }
    if matches!(
        previous,
        Status::Working {
            route: CaptureRoute::Task,
            ..
        }
    ) {
        // A task tool can return a spoken address in its diagnostics.
        return format!("{headline}. The task could not complete.");
    }
    if kind == FailureKind::Delivery && headline == "No words heard" {
        return "Not sent: no words heard".to_owned();
    }
    let cause = notice.lines().next().unwrap_or_default();
    let cause = cause.strip_suffix(" Your text follows:").unwrap_or(cause);
    format!("{headline}. {cause}")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Mutex, PoisonError};

    use thalvi_desktop::engine::SubmitPreview;

    use super::*;
    use crate::status::{FailureKind, STARTING_NOTICE};

    /// A screen reader that records what it hears instead of speaking.
    #[derive(Clone, Default)]
    pub(crate) struct Spoken(Arc<Mutex<Vec<String>>>);

    impl Spoken {
        pub(crate) fn said(&self) -> Vec<String> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl StatusAnnouncer for Spoken {
        fn announce(&self, announcement: &str) {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(announcement.to_owned());
        }
    }

    const SECRET: &str = "the words the user dictated";

    fn loading() -> Status {
        Status::Loading {
            notice: STARTING_NOTICE.to_owned(),
            downloading: false,
        }
    }

    fn starting() -> Status {
        Status::Starting {
            target: Some("Editor".to_owned()),
            loading: false,
        }
    }

    fn capturing() -> Status {
        Status::Capturing {
            target: Some("Editor".to_owned()),
            committed: SECRET.to_owned(),
            partial: Some(SECRET.to_owned()),
            notice: None,
        }
    }

    fn pending() -> Status {
        Status::Pending {
            target: Some("Editor".to_owned()),
            route: CaptureRoute::Paste,
            text: SECRET.to_owned(),
            waiting_for_quiet: false,
            pause_ms: 700,
            copies: false,
            final_confirmation: None,
        }
    }

    fn finishing() -> Status {
        Status::Finishing {
            target: Some("Editor".to_owned()),
            route: CaptureRoute::Paste,
        }
    }

    fn transcribing() -> Status {
        Status::Transcribing {
            target: Some("Editor".to_owned()),
            route: CaptureRoute::Paste,
        }
    }

    fn writing() -> Status {
        Status::Writing {
            target: Some("Editor".to_owned()),
            text: SECRET.to_owned(),
        }
    }

    fn thinking() -> Status {
        Status::Thinking {
            target: Some("Editor".to_owned()),
        }
    }

    fn cleaning_up() -> Status {
        Status::CleaningUp {
            target: Some("Editor".to_owned()),
        }
    }

    fn working() -> Status {
        Status::Working {
            target: Some("Editor".to_owned()),
            route: CaptureRoute::Paste,
        }
    }

    fn done(target: Option<&str>, notice: &str) -> Status {
        Status::Done {
            target: target.map(str::to_owned),
            route: CaptureRoute::Paste,
            notice: notice.to_owned(),
            wake_words: true,
        }
    }

    fn failed(headline: &str, notice: &str) -> Status {
        Status::Failed {
            notice: notice.to_owned(),
            headline: headline.to_owned(),
            causes: Vec::new(),
            kind: FailureKind::Delivery,
            offer: None,
        }
    }

    const UNREACHABLE_SERVER: &str = "Thalvi could not reach the speech server \"Settings → Speech & spelling\" at ws://127.0.0.1:9 (connection refused). Check that it is running, or fix its address under Settings → Providers.";
    const MODEL_NOT_READY: &str = "The speech model \"Settings → Providers\" (nemotron_160ms) was not ready after 8 seconds. Nothing was delivered. Wait for it to finish loading, or pick another under Settings → Speech & spelling.";

    fn recognizer_failed(headline: &str, notice: &str) -> Status {
        Status::Failed {
            notice: notice.to_owned(),
            headline: headline.to_owned(),
            causes: Vec::new(),
            kind: FailureKind::Recognizer,
            offer: None,
        }
    }

    fn spoken_turnaround(
        announcements: &Announcements,
        spoken: &Spoken,
        statuses: &[Status],
    ) -> Vec<String> {
        let mut previous = loading();
        for next in statuses {
            if *next != previous
                && let Some((announcer, words)) = announcements.for_change(&previous, next)
            {
                announcer.announce(&words);
            }
            previous = next.clone();
        }
        spoken.said()
    }

    /// The statuses of a full run: captures delivered to a window, kept on the clipboard, or
    /// failed, and the recognizer's own failures.
    fn statuses() -> Vec<Status> {
        vec![
            loading(),
            Status::Listening,
            starting(),
            capturing(),
            pending(),
            finishing(),
            transcribing(),
            finishing(),
            thinking(),
            writing(),
            thinking(),
            Status::Writing {
                target: Some("Editor".to_owned()),
                text: format!("{SECRET}, more"),
            },
            working(),
            done(Some("kitty"), "Delivered."),
            done(Some("kitty"), "Delivered."),
            done(
                Some("kitty"),
                "Delivered. Cut short: the recognizer repeated itself.",
            ),
            Status::Paused,
            loading(),
            Status::Listening,
            starting(),
            capturing(),
            pending(),
            finishing(),
            cleaning_up(),
            working(),
            done(None, "Copied \u{2014} press Ctrl+V to paste"),
            done(
                None,
                "Copied \u{2014} the desktop was in front. Press Ctrl+V to paste.",
            ),
            done(None, "Paste requested \u{00b7} Check the app"),
            done(None, "Check the app before pasting again"),
            done(
                Some("Editor"),
                "Delivered. PR #1114 wasn\u{2019}t linked: the app offered no matching pull request.",
            ),
            starting(),
            capturing(),
            finishing(),
            failed(
                "Clipboard failed \u{2014} text in Settings",
                &format!("Clipboard recovery failed: locked. Your text follows:\n{SECRET}"),
            ),
            Status::Listening,
            finishing(),
            failed(
                "No words heard",
                "No words were heard while the key was held. Nothing was pasted.",
            ),
            failed("Hold key unavailable", "Hyprland refused F9."),
            Status::Done {
                target: Some(SECRET.to_owned()),
                route: CaptureRoute::Task,
                notice: format!("Asked the browser to open {SECRET}."),
                wake_words: true,
            },
            Status::Working {
                target: None,
                route: CaptureRoute::Task,
            },
            failed("Could not open the address", SECRET),
            recognizer_failed(
                "Speech recognition failed — Settings",
                &format!("The speech server reported: {SECRET}"),
            ),
            recognizer_failed("Can't reach speech server — Settings", UNREACHABLE_SERVER),
            recognizer_failed("Speech model not ready — Settings", MODEL_NOT_READY),
            Status::Paused,
            loading(),
            Status::Listening,
        ]
    }

    #[test]
    fn the_status_sequence_announces_each_post_release_change_once_and_never_the_dictated_text() {
        let spoken = Spoken::default();
        let announcements = Announcements::new(Some(Arc::new(spoken.clone())));
        let said = spoken_turnaround(&announcements, &spoken, &statuses());
        assert_eq!(
            said,
            [
                "Finishing",
                "Writing",
                "Sent to kitty",
                "Sent to kitty. Cut short: the recognizer repeated itself.",
                "Paused",
                "Resumed",
                "Finishing",
                "Cleaning up",
                "Copied \u{2014} press Ctrl+V to paste",
                "Copied \u{2014} the desktop was in front. Press Ctrl+V to paste.",
                "Paste requested \u{00b7} Check the app",
                "Check the app before pasting again",
                "Sent to Editor. PR #\u{2026} wasn\u{2019}t linked: the app offered no matching pull request.",
                "Finishing",
                "Clipboard failed \u{2014} text in Settings. Clipboard recovery failed: locked.",
                "Finishing",
                "Not sent: no words heard",
                "Hold key unavailable. Hyprland refused F9.",
                "Task completed",
                "Could not open the address. The task could not complete.",
                "Speech recognition failed — Settings. See Speech & spelling in Settings for details.",
                "Can't reach speech server — Settings. See Providers in Settings for details.",
                "Speech model not ready — Settings. See Speech & spelling in Settings for details.",
                "Paused",
                "Resumed",
            ],
            "the announcement sequence"
        );
        assert!(
            said.iter()
                .all(|announcement| !announcement.contains(SECRET)),
            "a screen reader heard the dictated text: {said:?}"
        );
    }

    #[test]
    fn resuming_from_a_start_announces_nothing() {
        let spoken = Spoken::default();
        let announcements = Announcements::new(Some(Arc::new(spoken.clone())));
        let said = spoken_turnaround(
            &announcements,
            &spoken,
            &[
                loading(),
                Status::Loading {
                    notice: "Loading the speech model.".to_owned(),
                    downloading: true,
                },
            ],
        );
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn the_engine_submit_preview_is_never_spoken() {
        let spoken = Spoken::default();
        let announcements = Announcements::new(Some(Arc::new(spoken.clone())));
        let said = spoken_turnaround(
            &announcements,
            &spoken,
            &[Status::Pending {
                target: Some("Editor".to_owned()),
                route: CaptureRoute::Submit,
                text: SECRET.to_owned(),
                waiting_for_quiet: false,
                pause_ms: 2_500,
                copies: false,
                final_confirmation: Some(SubmitPreview::default()),
            }],
        );
        assert!(said.is_empty(), "{said:?}");
    }
}
