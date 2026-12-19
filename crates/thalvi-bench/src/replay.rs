//! Replays the product committer on recorded clocks and scores changes at their observable wall times.

use crate::play::{Record, TranscriptEvent};
use std::time::Duration;
use thalvi_desktop::recognizer::prefix::{Committer, Hypothesis, words};

/// A change to the committed words; changes at one instant are merged.
#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    /// Seconds from the first frame.
    pub at: f64,
    pub words: Vec<String>,
    /// This step took back committed letters; a lengthened last word or moved spaces are not a revision.
    pub revised: bool,
}

/// The proposed quiet-timer heuristic: 1.5x the median partial interval, rounded up to 0.1 s.
pub fn quiet_timer(median_interval: f64) -> f64 {
    // Rounding off float noise first keeps 1.5 x 0.2 s at 0.3 s instead of rounding it up to 0.4 s.
    ((15.0 * median_interval * 1e6).round() / 1e6).ceil() / 10.0
}

pub fn timeline<'a>(
    quiet: f64,
    records: impl IntoIterator<Item = &'a Record>,
    final_at: f64,
    last: &str,
) -> Result<Vec<Commit>, String> {
    let seconds = |value| Duration::try_from_secs_f64(value).map_err(|error| error.to_string());
    let mut rule = Committer::replay(seconds(quiet)?);
    let mut steps = Vec::new();
    for record in records {
        let (at, decoded, event) = match record {
            Record::Partial(at, raw) => (*at, None, Some(Hypothesis::Partial(raw))),
            Record::Step { at, decoded, event } => (
                *at,
                *decoded,
                match event {
                    TranscriptEvent::Partial(raw) => Some(Hypothesis::Partial(raw)),
                    TranscriptEvent::Final(raw) => Some(Hypothesis::Final(raw)),
                    TranscriptEvent::Progress => None,
                },
            ),
        };
        steps.push((decoded.unwrap_or(seconds(at)?), decoded.map(|_| at), event));
    }
    let end = match steps.last() {
        Some((position, Some(_), _)) => *position,
        _ => seconds(final_at)?,
    };
    steps.push((end, None, Some(Hypothesis::Final(last))));
    let mut out = Vec::new();
    let mut revised = false;
    for group in steps.chunk_by(|a, b| a.0 == b.0) {
        let (now, arrival, _) = group[0];
        let changes = rule.advance(now, group.iter().filter_map(|step| step.2));
        for change in changes {
            if change.at == end {
                revised |= change.revised;
            } else {
                out.push(Commit {
                    at: arrival.unwrap_or(change.at.as_secs_f64()),
                    words: words(&change.text),
                    revised: change.revised,
                });
            }
        }
    }
    out.push(Commit {
        at: final_at,
        words: words(last),
        revised,
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use thalvi_desktop::recognizer::prefix::keeps;

    fn commits(
        quiet: f64,
        partials: &[(f64, Vec<String>)],
        final_at: f64,
        last: &[String],
    ) -> Vec<Commit> {
        let records = partials
            .iter()
            .map(|(at, words)| Record::Partial(*at, words.join(" ")))
            .collect::<Vec<_>>();
        timeline(quiet, &records, final_at, &last.join(" ")).expect("valid trace")
    }

    fn said(script: &[(f64, &str)]) -> Vec<(f64, Vec<String>)> {
        script.iter().map(|(at, text)| (*at, words(text))).collect()
    }

    fn committed(commits: &[Commit]) -> Vec<(f64, String)> {
        commits.iter().map(|c| (c.at, c.words.join(" "))).collect()
    }

    #[test]
    fn a_word_commits_on_one_more_agreeing_partial_or_after_the_quiet_timer_never_on_the_first() {
        let partials = said(&[(1.0, "open"), (1.2, "open edge"), (2.0, "open edge now")]);
        let out = commits(0.3, &partials, 3.0, &words("Open Edge now."));
        assert_eq!(
            committed(&out),
            [
                (1.2, "open".into()),
                (1.5, "open edge".into()),
                (2.3, "open edge now".into()),
                (3.0, "open edge now".into())
            ]
        );
        let duplicate = commits(
            0.3,
            &said(&[(1.0, "open"), (1.1, "open")]),
            3.0,
            &words("open"),
        );
        assert_eq!(committed(&duplicate), [(3.0, "open".into())]);
        let lone = commits(0.3, &said(&[(1.0, "open edge")]), 3.0, &words("open edge"));
        assert_eq!(committed(&lone), [(3.0, "open edge".into())]);
    }

    #[test]
    fn a_lengthened_last_word_or_moved_spaces_are_no_revision_and_a_changed_word_is() {
        let partials = said(&[
            (1.0, "open the back"),
            (1.1, "open the back please"),
            (1.2, "open the backup job"),
        ]);
        let grown = commits(0.3, &partials, 2.0, &words("open the backup job"));
        assert!(grown.iter().all(|c| !c.revised), "{grown:?}");
        let partials = said(&[(1.0, "open"), (1.2, "open edge"), (1.6, "openedge go")]);
        let respaced = commits(0.3, &partials, 2.0, &words("openedge go"));
        assert!(respaced.iter().all(|c| !c.revised), "{respaced:?}");
        assert!(
            respaced
                .iter()
                .all(|c| c.words.join(" ") != "openedge go" || c.at >= 1.6),
            "{respaced:?}"
        );
        let partials = said(&[
            (1.0, "open notepad"),
            (1.1, "open notepad please"),
            (1.2, "open calculator"),
        ]);
        let changed = commits(0.3, &partials, 2.0, &words("open calculator"));
        assert!(
            changed
                .iter()
                .any(|c| c.revised && c.words == words("open")),
            "{changed:?}"
        );
    }

    #[test]
    fn new_letters_wait_for_agreement_or_the_timer_wherever_the_spaces_fall() {
        let joined = commits(
            0.3,
            &said(&[(1.0, "open"), (1.2, "op en"), (1.3, "openedge")]),
            3.0,
            &words("openedge"),
        );
        let spaced = commits(
            0.3,
            &said(&[(1.0, "open"), (1.2, "open"), (1.3, "open edge")]),
            3.0,
            &words("open edge"),
        );
        let first = |commits: &[Commit]| {
            commits
                .iter()
                .find(|c| c.words.concat().len() == 8)
                .map(|c| c.at)
        };
        assert_eq!(first(&joined), Some(1.6), "{joined:?}");
        assert_eq!(first(&joined), first(&spaced), "{spaced:?}");
    }

    #[test]
    fn shared_letters_agree_and_survive_a_revision_whatever_the_word_boundaries() {
        let grown = commits(
            0.3,
            &said(&[(1.0, "open edge"), (1.1, "open edgenow")]),
            3.0,
            &words("open edge now"),
        );
        let spaced = commits(
            0.3,
            &said(&[(1.0, "open edge"), (1.1, "open edge now")]),
            3.0,
            &words("open edge now"),
        );
        let at_1_1 = |commits: &[Commit]| {
            commits
                .iter()
                .find(|c| c.at.total_cmp(&1.1).is_eq())
                .map(|c| c.words.concat())
        };
        assert_eq!(at_1_1(&grown), Some("openedge".into()), "{grown:?}");
        assert_eq!(at_1_1(&grown), at_1_1(&spaced), "{spaced:?}");
        let partials = said(&[
            (1.0, "open edge now"),
            (1.1, "open edge now please"),
            (1.2, "openedgelater"),
        ]);
        let revised = commits(0.3, &partials, 3.0, &words("openedgelater"));
        let kept = revised.iter().find(|c| c.revised).map(|c| c.words.concat());
        assert_eq!(kept, Some("openedge".into()), "{revised:?}");
    }

    #[test]
    fn committed_word_ends_survive_respacing() {
        let partials = said(&[
            (1.0, "open edge"),
            (1.1, "open edge now"),
            (1.2, "openedgenowplease"),
            (1.3, "openedgelater"),
        ]);
        let out = commits(0.3, &partials, 3.0, &words("openedgelater"));
        let revision = out.iter().find(|c| c.revised).map(|c| c.words.concat());
        assert_eq!(revision, Some("openedge".into()), "{out:?}");
        let partials = said(&[
            (1.0, "close this tabnow"),
            (1.1, "close this tabnow please"),
            (1.2, "close this tab now please"),
            (1.3, "close this tabnow please go"),
            (1.4, "close this tablater"),
        ]);
        let out = commits(0.3, &partials, 3.0, &words("close this tab later"));
        let revision = out.iter().find(|c| c.revised).map(|c| c.words.concat());
        assert_eq!(revision, Some("closethistab".into()), "{out:?}");
    }

    #[test]
    fn a_stem_two_partials_share_is_not_a_word() {
        let partials = said(&[(1.0, "close this tablet"), (1.1, "close this taboo")]);
        let stem = commits(0.3, &partials, 3.0, &words("close this taboo"));
        assert!(
            stem.iter()
                .all(|c| c.words.last().is_none_or(|w| w != "tab")),
            "{stem:?}"
        );
        let partials = said(&[
            (1.0, "close this tablet"),
            (1.1, "close this tablet please"),
            (1.2, "close this taboo"),
        ]);
        let revised = commits(0.3, &partials, 3.0, &words("close this taboo"));
        assert!(
            revised
                .iter()
                .all(|c| c.words.last().is_none_or(|w| w != "tab")),
            "{revised:?}"
        );
    }

    /// Hypotheses spelled from `steps`: each keeps some of the previous letters, adds some, and spaces them by a
    /// bit mask, as recognizers respace and rewrite text.
    fn spelled(steps: &[(usize, String, u16, u8)]) -> Vec<(f64, Vec<String>)> {
        let mut letters = String::new();
        let mut tenths = 10;
        let mut out: Vec<(f64, Vec<String>)> = Vec::new();
        for (keep, added, spaces, gap) in steps {
            letters.truncate((*keep).min(letters.len()));
            letters.push_str(added);
            tenths += u32::from(*gap);
            let text: String = letters
                .chars()
                .enumerate()
                .flat_map(|(i, c)| [Some(c), (spaces >> (i % 16) & 1 == 1).then_some(' ')])
                .flatten()
                .collect();
            let hypothesis = words(&text);
            if out.last().is_none_or(|(_, last)| *last != hypothesis) {
                out.push((f64::from(tenths) / 10.0, hypothesis));
            }
        }
        out
    }

    fn steps(
        keep: impl Strategy<Value = usize>,
    ) -> impl Strategy<Value = Vec<(usize, String, u16, u8)>> {
        prop::collection::vec((keep, "[ab]{0,3}", any::<u16>(), 1u8..6), 2..9)
    }

    proptest! {
        #[test]
        fn growing_letters_are_never_revised_whatever_the_spacing(steps in steps(Just(usize::MAX))) {
            let partials = spelled(&steps);
            let (at, last) = &partials[partials.len() - 1];
            let out = commits(0.3, &partials[..partials.len() - 1], at + 0.5, last);
            prop_assert!(out.iter().all(|c| !c.revised), "{partials:?} {out:?}");
        }

        #[test]
        fn committed_words_that_every_later_hypothesis_keeps_are_never_dropped(steps in steps(0usize..12)) {
            let partials = spelled(&steps);
            let (at, last) = &partials[partials.len() - 1];
            let (heard, final_at) = (&partials[..partials.len() - 1], at + 0.5);
            let out = commits(0.3, heard, final_at, last);
            for (i, c) in out.iter().enumerate() {
                for n in 1..=c.words.len() {
                    let words = &c.words[..n];
                    let kept = heard.iter().filter(|(at, _)| *at >= c.at).all(|(_, h)| keeps(words, h))
                        && keeps(words, last);
                    prop_assert!(
                        !kept || out[i..].iter().all(|later| keeps(words, &later.words)),
                        "{partials:?} {out:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_quiet_timer_is_one_and_a_half_median_intervals_rounded_up_to_a_tenth() {
        for (interval, timer) in [(0.18, 0.3), (0.2, 0.3), (0.3, 0.5), (0.34, 0.6)] {
            assert!(
                (quiet_timer(interval) - timer).abs() < 1e-9,
                "{interval} -> {}",
                quiet_timer(interval)
            );
        }
    }

    #[test]
    fn text_is_compared_without_case_punctuation_or_sharp_s() {
        assert_eq!(
            words("Öffne den Backup-Job, ja? Straße don't"),
            ["öffne", "den", "backup", "job", "ja", "strasse", "don", "t"]
        );
    }
}
