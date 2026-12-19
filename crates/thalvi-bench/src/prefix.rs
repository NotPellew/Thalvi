//! The decided stable-prefix rule, replayed over recorded partials: which words would have been committed, and when.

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

/// The letters of `words`, without the spaces between them.
fn letters(words: &[String]) -> usize {
    words.iter().map(String::len).sum()
}

/// The letters `a` and `b` share from the start, ignoring spacing, cut back to the last point that ends a word in
/// either, so a shared stem such as "tab" in "tablet" and "taboo" is never a word of its own.
fn shared(a: &[String], b: &[String]) -> usize {
    let same: usize = a
        .concat()
        .chars()
        .zip(b.concat().chars())
        .take_while(|(x, y)| x == y)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let ends = |words: &[String]| {
        words
            .iter()
            .scan(0, |end, word| {
                *end += word.len();
                Some(*end)
            })
            .collect::<Vec<_>>()
    };
    ends(a)
        .into_iter()
        .chain(ends(b))
        .filter(|end| *end <= same)
        .max()
        .unwrap_or(0)
}

/// Whether `hypothesis` still spells every committed letter, wherever its spaces fall.
pub fn keeps(committed: &[String], hypothesis: &[String]) -> bool {
    hypothesis.concat().starts_with(&committed.concat())
}

/// The first `count` letters of `hypothesis`, in its words; the last word may be cut short.
fn cut(hypothesis: &[String], mut count: usize) -> Vec<String> {
    let mut out = Vec::new();
    for word in hypothesis {
        if count == 0 {
            break;
        }
        let take = word.len().min(count);
        out.push(word[..take].to_owned());
        count -= take;
    }
    out
}

/// Commits letters once one more partial agrees with them, or once they have been unchanged for `quiet` seconds;
/// never on the first partial. Committed letters keep their place when spaces move or the last word grows; new
/// letters wait like new words. `partials` are distinct hypotheses with their arrival times; the final commits
/// everything.
pub fn commits(
    quiet: f64,
    partials: &[(f64, Vec<String>)],
    final_at: f64,
    last: &[String],
) -> Vec<Commit> {
    let mut out: Vec<Commit> = Vec::new();
    let mut committed: Vec<String> = Vec::new();
    let mut since: Vec<f64> = Vec::new();
    let mut previous: &[String] = &[];
    let mut commit = |committed: &mut Vec<String>, at: f64, words: Vec<String>, revised: bool| {
        // Steps at one instant are one commit: nothing can act between them.
        match out.last_mut() {
            Some(last) if last.at.total_cmp(&at).is_eq() => {
                last.words.clone_from(&words);
                last.revised |= revised;
            }
            _ => out.push(Commit {
                at,
                words: words.clone(),
                revised,
            }),
        }
        *committed = words;
    };
    for (k, (at, hypothesis)) in partials.iter().enumerate() {
        let agreed = shared(previous, hypothesis);
        // A word keeps the time since its letters last changed, wherever the spaces moved.
        let mut was = previous.iter().zip(&since).scan(0, |end, (word, at)| {
            *end += word.len();
            Some((*end, *at))
        });
        let mut spelled = 0;
        since = hypothesis
            .iter()
            .map(|word| {
                spelled += word.len();
                if spelled > agreed {
                    return *at;
                }
                was.find(|(end, _)| *end >= spelled)
                    .map_or(*at, |(_, at)| at)
            })
            .collect();
        if keeps(&committed, hypothesis) {
            let respaced = cut(hypothesis, letters(&committed));
            if respaced != committed {
                commit(&mut committed, *at, respaced, false);
            }
        } else {
            let held = shared(&committed, hypothesis);
            commit(&mut committed, *at, cut(hypothesis, held), true);
        }
        previous = hypothesis;
        if k == 0 {
            continue;
        }
        if agreed > letters(&committed) {
            commit(&mut committed, *at, cut(hypothesis, agreed), false);
        }
        let next = partials.get(k + 1).map_or(final_at, |(at, _)| *at);
        for i in 0..hypothesis.len() {
            if letters(&hypothesis[..=i]) <= letters(&committed) {
                continue;
            }
            let quiet_at = at.max(since[i] + quiet);
            if quiet_at >= next {
                break;
            }
            commit(&mut committed, quiet_at, hypothesis[..=i].to_vec(), false);
        }
    }
    let revised = !keeps(&committed, last);
    commit(&mut committed, final_at, last.to_vec(), revised);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
                .find(|c| letters(&c.words) == 8)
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
