//! The decided stable-prefix rule, replayed over recorded partials: which words would have been committed, and when.

use std::collections::BTreeSet;

/// Words in the shape the rule compares them: lowercase, no punctuation, hyphens and apostrophes as spaces, ß as ss.
pub fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace('ß', "ss")
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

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

/// Where each word of `words` ends, counted in letters without spaces.
fn ends(words: &[String]) -> impl Iterator<Item = usize> + '_ {
    words.iter().scan(0, |end, word| {
        *end += word.len();
        Some(*end)
    })
}

/// How many leading letters `a` and `b` share.
fn same(a: &str, b: &str) -> usize {
    a.chars()
        .zip(b.chars())
        .take_while(|(x, y)| x == y)
        .map(|(c, _)| c.len_utf8())
        .sum()
}

/// Whether `hypothesis` still spells every committed letter, wherever its spaces fall.
pub fn keeps(committed: &[String], hypothesis: &[String]) -> bool {
    hypothesis.concat().starts_with(&committed.concat())
}

/// Committed letters and every word end a hypothesis has shown inside them since. Such a word end stays a cut point
/// whatever spacing later hypotheses use, so respacing can neither move nor erase it.
#[derive(Default)]
struct Committed {
    letters: String,
    ends: BTreeSet<usize>,
}

impl Committed {
    /// The committed letters in the spacing of `hypothesis`, which spells them.
    fn words(&self, hypothesis: &[String]) -> Vec<String> {
        let held = self.letters.len();
        let mut start = 0;
        ends(hypothesis)
            .filter(|&end| end < held)
            .chain((held > 0).then_some(held))
            .map(|end| {
                let word = self.letters[start..end].to_owned();
                start = end;
                word
            })
            .collect()
    }

    /// The last word end at or before `limit` among the committed ends and `more`.
    fn cut(&self, limit: usize, more: impl Iterator<Item = usize>) -> usize {
        self.ends
            .iter()
            .copied()
            .chain(more)
            .filter(|&end| end <= limit)
            .max()
            .unwrap_or(0)
    }

    /// Keeps the word ends `hypothesis` shows within its first `count` letters.
    fn see(&mut self, hypothesis: &[String], count: usize) {
        self.ends
            .extend(ends(hypothesis).take_while(|&end| end <= count));
    }

    /// Commits the first `to` letters of `hypothesis`, where a word ends.
    fn set(&mut self, hypothesis: &[String], to: usize) {
        hypothesis.concat()[..to].clone_into(&mut self.letters);
        self.ends.retain(|&end| end <= to);
        self.see(hypothesis, to);
        if to > 0 {
            self.ends.insert(to);
        }
    }
}

/// Commits letters once one more partial agrees with them, or once they have been unchanged for `quiet` seconds;
/// never on the first partial. Commits end at word ends: committed ones, or those of the partials compared, so a
/// stem two partials share is no word, and moved spaces never retract anything. `partials` are distinct
/// hypotheses with their arrival times; the final commits everything.
pub fn commits(
    quiet: f64,
    partials: &[(f64, Vec<String>)],
    final_at: f64,
    last: &[String],
) -> Vec<Commit> {
    let mut out: Vec<Commit> = Vec::new();
    let mut committed = Committed::default();
    let mut previous: &[String] = &[];
    let mut commit = |at: f64, words: Vec<String>, revised: bool| {
        // Steps at one instant are one commit: nothing can act between them.
        match out.last_mut() {
            Some(last) if last.at.total_cmp(&at).is_eq() => {
                last.words = words;
                last.revised |= revised;
            }
            Some(last) if last.words == words && !revised => {}
            _ => out.push(Commit { at, words, revised }),
        }
    };
    for (k, (at, hypothesis)) in partials.iter().enumerate() {
        let text = hypothesis.concat();
        let agreed = same(&previous.concat(), &text);
        let kept = same(&committed.letters, &text);
        committed.see(hypothesis, kept);
        if kept < committed.letters.len() {
            let held = committed.cut(kept, std::iter::empty());
            committed.set(hypothesis, held);
            commit(*at, committed.words(hypothesis), true);
        } else if !committed.letters.is_empty() {
            // Moved spaces respell the committed words without taking any letter back.
            commit(*at, committed.words(hypothesis), false);
        }
        let shown = previous;
        previous = hypothesis;
        if k == 0 {
            continue;
        }
        let to = committed.cut(agreed, ends(shown).chain(ends(hypothesis)));
        if to > committed.letters.len() {
            committed.set(hypothesis, to);
            commit(*at, committed.words(hypothesis), false);
        }
        // Agreement committed every word that did not change, so the rest has been unchanged since now.
        let next = partials.get(k + 1).map_or(final_at, |(at, _)| *at);
        if at + quiet < next && text.len() > committed.letters.len() {
            committed.set(hypothesis, text.len());
            commit(at + quiet, committed.words(hypothesis), false);
        }
    }
    let revised = !last.concat().starts_with(&committed.letters);
    out.push(Commit {
        at: final_at,
        words: last.to_vec(),
        revised,
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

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
            (1.1, "open the back"),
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
            (1.1, "open notepad"),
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
            (1.1, "open edge now"),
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
            (1.1, "close this tablet"),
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
