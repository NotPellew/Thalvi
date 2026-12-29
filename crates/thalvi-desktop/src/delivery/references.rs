//! Pull request references in a dictation: where each one ends, and pasting them so the app links them.

use std::time::Instant;

use serde_json::json;

use super::{Bound, Delivery};
use crate::config::DesktopConfig;
use crate::host::{
    AppMatchLimit, CopyKind, Delivered, Host, HostError, Linking, NO_APP_KNOWN, PasteText,
    Reference, References,
};
use crate::metrics::{Event, Recorder};

/// Whether the bound window links the pull request references in a dictation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Links {
    /// References stay text.
    Plain,
    /// The window belongs to an app that links these references picked from its menu.
    Linking(References),
    /// An app links pull requests, but this desktop can't tell whether the window is one, as the
    /// reason says.
    CannotTell(&'static str),
}

/// Text cut after each `PR #<n>` or `pull request #<n>`: every lead ends with its reference.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Cut<'a> {
    pub(super) leads: Vec<(&'a str, u32)>,
    pub(super) rest: &'a str,
}

/// Cuts `text` after each pull request reference. A reference is `#` and a number above zero,
/// right after the whole word `PR` or the words `pull request` and one space, ignoring case, and
/// not followed by a letter, digit, `_` or `-`, which would make it a different token.
pub(super) fn cut(text: &str) -> Cut<'_> {
    let mut leads = Vec::new();
    let mut start = 0;
    for (hash, _) in text.match_indices('#') {
        if hash < start || !after_pull_request(&text[..hash]) {
            continue;
        }
        let digits = text[hash + 1..]
            .find(|c: char| !c.is_ascii_digit())
            .map_or(text.len(), |end| hash + 1 + end);
        let joined = text[digits..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-'));
        let Ok(number) = text[hash + 1..digits].parse::<u32>() else {
            continue;
        };
        if number == 0 || joined {
            continue;
        }
        leads.push((&text[start..digits], number));
        start = digits;
    }
    Cut {
        leads,
        rest: &text[start..],
    }
}

fn after_pull_request(before: &str) -> bool {
    let Some(before) = before.strip_suffix(' ') else {
        return false;
    };
    ["pr", "pull request"].iter().any(|words| {
        before.len() >= words.len()
            && before.is_char_boundary(before.len() - words.len())
            && before[before.len() - words.len()..].eq_ignore_ascii_case(words)
            && !before[..before.len() - words.len()]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
    })
}

impl<H> Delivery<H>
where
    H: Host + 'static,
{
    /// Whether the bound window belongs to an app configured to link references.
    pub(super) fn links(&self, bound: &Bound<H::Target>, config: &DesktopConfig) -> Links {
        let Ok(target) = &bound.result else {
            return Links::Plain;
        };
        let mut linking = config.apps.values().filter(|app| app.references.is_some());
        match self.host.writing_target(target) {
            Ok(window) => linking
                .find_map(|app| app.references.filter(|_| app.owns(&window)))
                .map_or(Links::Plain, Links::Linking),
            Err(AppMatchLimit::Gnome) if linking.next().is_some() => {
                Links::CannotTell(NO_APP_KNOWN)
            }
            Err(_) => Links::Plain,
        }
    }

    /// Pastes each lead, asks the window to link the reference it ends with, then pastes the
    /// rest. A linked reference already ends in a space, so the next piece loses its own. Says
    /// in plain words what was not linked, and then never presses Enter, which could pick
    /// another entry or send the message without its link.
    pub(super) async fn paste_linking(
        &self,
        recorder: &Recorder,
        bound: &Bound<H::Target>,
        target: &H::Target,
        kind: References,
        cut: &Cut<'_>,
        enter: bool,
    ) -> Result<(Delivered, Option<String>), HostError> {
        let mut unpasted = String::new();
        let mut linked = false;
        let mut pasted = false;
        let mut unlinked = Vec::new();
        let mut cannot: Option<String> = None;
        for &(lead, number) in &cut.leads {
            unpasted.push_str(if linked {
                lead.strip_prefix(' ').unwrap_or(lead)
            } else {
                lead
            });
            linked = false;
            if cannot.is_some() {
                continue;
            }
            let piece = PasteText::new(&unpasted)?;
            let delivered = self
                .deliver_piece(recorder, bound, target, piece, false)
                .await
                .map_err(|error| after_part(error, pasted))?;
            if !delivered.in_window() {
                let whole = cut.leads.iter().map(|(lead, _)| *lead).chain([cut.rest]);
                let whole: String = whole.collect();
                let lock = bound.lock.clone();
                self.call(recorder, "copy", move |host| {
                    lock.check()?;
                    host.copy(&whole, CopyKind::Dictation)
                })
                .await?;
                return Ok((delivered, None));
            }
            pasted = true;
            unpasted.clear();
            let window = target.clone();
            let lock = bound.lock.clone();
            let started = Instant::now();
            match self
                .call(recorder, "link_reference", move |host| {
                    host.link_reference(&window, Reference { kind, number }, &|| lock.stopped())
                })
                .await
            {
                Ok(linking) => {
                    recorder.metric(
                        Event::HostCall,
                        match linking {
                            Linking::Linked => "linked",
                            Linking::NotOffered => "not_offered",
                        },
                        Some(started.elapsed()),
                        json!({"call": "link_reference"}),
                    );
                    match linking {
                        Linking::Linked => linked = true,
                        Linking::NotOffered => unlinked.push(format!("PR #{number}")),
                    }
                }
                Err(HostError::Unsupported(why)) => cannot = Some(why),
                Err(error) => return Err(after_part(error, true)),
            }
        }
        let rest = if linked {
            cut.rest.strip_prefix(' ').unwrap_or(cut.rest)
        } else {
            cut.rest
        };
        unpasted.push_str(rest);
        let note = cannot.or_else(|| {
            (!unlinked.is_empty()).then(|| {
                format!(
                    "{} {} linked: the app offered no matching pull request.",
                    unlinked.join(", "),
                    if unlinked.len() == 1 {
                        "wasn't"
                    } else {
                        "weren't"
                    }
                )
            })
        });
        let held = enter && note.is_some();
        let enter = enter && !held;
        let delivered = if unpasted.is_empty() && !enter {
            Delivered::InWindow
        } else {
            self.deliver_piece(recorder, bound, target, PasteText::new(&unpasted)?, enter)
                .await
                .map_err(|error| after_part(error, true))?
        };
        let unsent = if held {
            " Thalvi didn't press Enter, so you can check it first."
        } else {
            ""
        };
        Ok((delivered, note.map(|note| format!("{note}{unsent}"))))
    }
}

/// An error after part of a dictation reached the window says so, since the window holds that part.
fn after_part(error: HostError, pasted: bool) -> HostError {
    match error {
        HostError::NothingTyped(why) | HostError::Unsupported(why) if pasted => {
            let why = why.strip_suffix(" Nothing was pasted.").unwrap_or(&why);
            HostError::MaybePartial(format!("{why} Part of the text was already pasted."))
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CaptureRequest, CaptureRoute};
    use crate::delivery::fakes::FakeHost;
    use crate::engine::CaptureOutcome;

    fn accepted(route: CaptureRoute, text: &str) -> CaptureOutcome {
        CaptureOutcome::Accepted(CaptureRequest {
            route,
            text: text.to_owned(),
        })
    }

    type LinkCase = (
        &'static str,
        FakeHost,
        CaptureRoute,
        &'static str,
        (&'static str, &'static str),
        &'static [&'static str],
    );

    const T3: &str = r#"{"stt": {"learn_from_corrections": true}, "apps": {"t3": {"classes": ["the editor"], "references": "t3-pull-request"}}}"#;
    const PLAIN: &str = r#"{"apps": {"t3": {"classes": ["the editor"]}}}"#;
    const NOT_OFFERED: (&str, &str) = (
        UNLINKED,
        "Delivered. PR #1114 wasn't linked: the app offered no matching pull request.",
    );
    const UNLINKED: &str = "Delivered — PR not linked";
    const PARTIAL: (&str, &str) = (
        "Some text may have been pasted",
        "The window changed. Part of the text was already pasted. Captured text is on the clipboard.",
    );
    const UNREADABLE: &str = "Thalvi can't read this app's pull request menu.";

    fn link_cases() -> Vec<LinkCase> {
        vec![
            (
                T3,
                FakeHost::default().offering(&[1114]),
                CaptureRoute::Paste,
                "look at PR #1114 please",
                ("Delivered", "Delivered."),
                &[
                    "deliver:the editor:\"look at PR #1114\":enter=false",
                    "link:the editor:1114",
                    "deliver:the editor:\"please\":enter=false",
                ][..],
            ),
            (
                T3,
                FakeHost::default(),
                CaptureRoute::Paste,
                "look at PR #1114 please",
                NOT_OFFERED,
                &[
                    "deliver:the editor:\"look at PR #1114\":enter=false",
                    "link:the editor:1114",
                    "deliver:the editor:\" please\":enter=false",
                ],
            ),
            (
                T3,
                FakeHost::default().offering(&[3, 4]),
                CaptureRoute::Submit,
                "PR #3 and pull request #4",
                ("Delivered", "Delivered."),
                &[
                    "deliver:the editor:\"PR #3\":enter=false",
                    "link:the editor:3",
                    "deliver:the editor:\"and pull request #4\":enter=false",
                    "link:the editor:4",
                    "deliver:the editor:\"\":enter=true",
                ],
            ),
            (
                T3,
                FakeHost::default().offering(&[3]),
                CaptureRoute::Submit,
                "PR #3 and pull request #4",
                (
                    UNLINKED,
                    "Delivered. PR #4 wasn't linked: the app offered no matching pull request. Thalvi didn't press Enter, so you can check it first.",
                ),
                &[
                    "deliver:the editor:\"PR #3\":enter=false",
                    "link:the editor:3",
                    "deliver:the editor:\"and pull request #4\":enter=false",
                    "link:the editor:4",
                ],
            ),
            (
                T3,
                FakeHost::default().offering(&[1114]),
                CaptureRoute::Paste,
                "PR #1114",
                ("Delivered", "Delivered."),
                &[
                    "deliver:the editor:\"PR #1114\":enter=false",
                    "link:the editor:1114",
                ],
            ),
            (
                T3,
                FakeHost::default().failing(
                    "link_reference",
                    HostError::Unsupported(UNREADABLE.to_owned()),
                ),
                CaptureRoute::Paste,
                "PR #1 and PR #2 done",
                (
                    UNLINKED,
                    "Delivered. Thalvi can't read this app's pull request menu.",
                ),
                &[
                    "deliver:the editor:\"PR #1\":enter=false",
                    "link:the editor:1",
                    "deliver:the editor:\" and PR #2 done\":enter=false",
                ],
            ),
            (
                T3,
                FakeHost::default().failing(
                    "link_reference",
                    HostError::NothingTyped("The window changed. Nothing was pasted.".to_owned()),
                ),
                CaptureRoute::Paste,
                "PR #1 done",
                PARTIAL,
                &[
                    "deliver:the editor:\"PR #1\":enter=false",
                    "link:the editor:1",
                    "copy:\"PR #1 done\"",
                ],
            ),
        ]
    }

    /// Cases that paste the text whole: the user still hears why a reference stayed text.
    fn whole_cases() -> Vec<LinkCase> {
        vec![
            (
                T3,
                FakeHost::default().portal(),
                CaptureRoute::Paste,
                "look at PR #1114 please",
                (
                    UNLINKED,
                    "Delivered. GNOME doesn't say which app you're in, so Thalvi can't link pull requests here.",
                ),
                &[
                    "watch_field",
                    "deliver:the editor:\"look at PR #1114 please\":enter=false",
                ],
            ),
            (
                T3,
                FakeHost::default().portal(),
                CaptureRoute::Paste,
                "look at #1114 please",
                ("Delivered", "Delivered."),
                &[
                    "watch_field",
                    "deliver:the editor:\"look at #1114 please\":enter=false",
                ],
            ),
            (
                PLAIN,
                FakeHost::default().offering(&[1114]),
                CaptureRoute::Paste,
                "look at PR #1114 please",
                ("Delivered", "Delivered."),
                &["deliver:the editor:\"look at PR #1114 please\":enter=false"],
            ),
            (
                T3,
                FakeHost::default().offering(&[1114]),
                CaptureRoute::Paste,
                "see hashtag #1114",
                ("Delivered", "Delivered."),
                &[
                    "watch_field",
                    "deliver:the editor:\"see hashtag #1114\":enter=false",
                ],
            ),
        ]
    }

    #[tokio::test]
    async fn an_app_that_links_pull_requests_gets_each_one_picked_and_the_user_hears_what_was_not()
    {
        for (config, host, route, text, notice, expected) in
            link_cases().into_iter().chain(whole_cases())
        {
            let delivery = Delivery::new(host);
            let recorder = Recorder::disabled();
            let config = DesktopConfig::from_json_str(config).unwrap();
            let bound = delivery.bind(&recorder).await;
            let finished = delivery
                .finish(&accepted(route, text), &bound, &config, &recorder)
                .await
                .unwrap();
            assert_eq!(
                (finished.headline.as_str(), finished.notice.as_str()),
                notice,
                "{text}"
            );
            assert_eq!(
                delivery.host.calls(),
                [&["capture_target"][..], expected].concat(),
                "{text}"
            );
        }
    }

    #[test]
    fn only_a_pull_request_number_ends_a_lead() {
        for (text, leads, rest) in [
            (
                "look at PR #1114 please",
                &[("look at PR #1114", 1114)][..],
                " please",
            ),
            ("pull request #7.", &[("pull request #7", 7)], "."),
            (
                "Pr #3 and PULL REQUEST #4",
                &[("Pr #3", 3), (" and PULL REQUEST #4", 4)],
                "",
            ),
            ("PR #1114", &[("PR #1114", 1114)], ""),
            ("see #12 and issue #5", &[], "see #12 and issue #5"),
            (
                "SPR #12 and PR#12 and PR  #12",
                &[],
                "SPR #12 and PR#12 and PR  #12",
            ),
            (
                "PR #12abc, PR #12-3, PR #0, PR #",
                &[],
                "PR #12abc, PR #12-3, PR #0, PR #",
            ),
            ("PR #99999999999", &[], "PR #99999999999"),
            ("über PR #5", &[("über PR #5", 5)], ""),
        ] {
            assert_eq!(
                cut(text),
                Cut {
                    leads: leads.to_vec(),
                    rest
                },
                "{text:?}"
            );
        }
    }
}
