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

/// Leading words of `b` and of `a` that spell the same letters, ignoring spacing: `(words of b, words of a)`.
fn agree(a: &[String], b: &[String]) -> (usize, usize) {
    let joined = a.concat();
    let ends: Vec<usize> = a
        .iter()
        .scan(0, |end, word| {
            *end += word.len();
            Some(*end)
        })
        .collect();
    let mut spelled = String::new();
    let mut best = (0, 0);
    for (n, word) in b.iter().enumerate() {
        spelled.push_str(word);
        if !joined.starts_with(&spelled) {
            break;
        }
        if let Some(m) = ends.iter().position(|&end| end == spelled.len()) {
            best = (n + 1, m + 1);
        }
    }
    best
}

/// How many leading words of `hypothesis` carry the committed words, ignoring spacing; a lengthened last word
/// still carries them. `None` when the hypothesis changes a committed letter.
pub fn keeps(committed: &[String], hypothesis: &[String]) -> Option<usize> {
    let joined = committed.concat();
    if !hypothesis.concat().starts_with(&joined) {
        return None;
    }
    let mut spelled = 0;
    Some(
        hypothesis
            .iter()
            .take_while(|word| {
                let before = spelled;
                spelled += word.len();
                before < joined.len()
            })
            .count(),
    )
}

/// Commits a word prefix once one more partial agrees with it, or once it has been unchanged for `quiet`
/// seconds; never on the first partial. `partials` are distinct hypotheses with their arrival times; the final
/// commits everything.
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
    let mut commit = |committed: &mut Vec<String>, at: f64, words: &[String], revised: bool| {
        *committed = words.to_vec();
        // Steps at one instant are one commit: nothing can act between them.
        match out.last_mut() {
            Some(last) if last.at.total_cmp(&at).is_eq() => {
                last.words = words.to_vec();
                last.revised |= revised;
            }
            _ => out.push(Commit {
                at,
                words: words.to_vec(),
                revised,
            }),
        }
    };
    for (k, (at, hypothesis)) in partials.iter().enumerate() {
        let (agreed, _) = agree(previous, hypothesis);
        // A word keeps the time since its letters last changed, wherever the spaces moved.
        let mut spelled = 0;
        let mut was = previous.iter().zip(&since).scan(0, |end, (word, at)| {
            *end += word.len();
            Some((*end, *at))
        });
        let mut carried: Vec<f64> = Vec::with_capacity(hypothesis.len());
        for word in &hypothesis[..agreed] {
            spelled += word.len();
            carried.push(
                was.find(|(end, _)| *end >= spelled)
                    .map_or(*at, |(_, at)| at),
            );
        }
        carried.resize(hypothesis.len(), *at);
        since = carried;
        match keeps(&committed, hypothesis) {
            None => {
                let held = agree(&committed, hypothesis).0;
                commit(&mut committed, *at, &hypothesis[..held], true);
            }
            Some(n) if committed[..] != hypothesis[..n] => {
                commit(&mut committed, *at, &hypothesis[..n], false);
            }
            Some(_) => {}
        }
        previous = hypothesis;
        if k == 0 {
            continue;
        }
        if agreed > committed.len() {
            commit(&mut committed, *at, &hypothesis[..agreed], false);
        }
        let next = partials.get(k + 1).map_or(final_at, |(at, _)| *at);
        for i in committed.len()..hypothesis.len() {
            let quiet_at = at.max(since[i] + quiet);
            if quiet_at >= next {
                break;
            }
            commit(&mut committed, quiet_at, &hypothesis[..=i], false);
        }
    }
    let revised = keeps(&committed, last).is_none();
    commit(&mut committed, final_at, last, revised);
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
