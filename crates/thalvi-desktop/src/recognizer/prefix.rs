//! Settles leading words of full-capture hypotheses on the recognizer's clock.

use crate::models::CatalogSpeech;
use std::collections::BTreeSet;
use std::time::Duration;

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

/// Only measured recognizers can settle words before the capture ends.
#[derive(Clone, Copy)]
pub enum Source {
    Local(CatalogSpeech),
    Qwen3AsrServer,
    Unmeasured,
}

/// All finished segments followed by the current segment, in the recognizer's spelling.
#[derive(Clone, Copy)]
pub enum Hypothesis<'a> {
    Partial(&'a str),
    Final(&'a str),
}

/// The display prefix after growth or withdrawal at one instant.
#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub at: Duration,
    pub text: String,
    pub revised: bool,
}

/// Arrival deadlines can fire between events. Decoded time advances only with a worker result.
#[derive(Clone, Copy)]
pub enum Timer {
    Arrival(Duration),
    Decoded(Duration),
}

/// A single capture. Only the caller settling the capture may commit its complete final.
pub struct Committer {
    timer: Option<Timer>,
    deadline: Option<Duration>,
    committed: Committed,
    previous: Vec<String>,
    last: Option<String>,
}

impl Committer {
    #[must_use]
    pub fn new(source: Source) -> Self {
        let timer = match source {
            Source::Local(CatalogSpeech::Nemotron160ms | CatalogSpeech::Unified160ms) => {
                Some(Timer::Decoded(Duration::from_millis(300)))
            }
            Source::Qwen3AsrServer => Some(Timer::Arrival(Duration::from_millis(500))),
            Source::Local(CatalogSpeech::ParakeetTdtV3) | Source::Unmeasured => None,
        };
        Self {
            timer,
            deadline: None,
            committed: Committed::default(),
            previous: Vec::new(),
            last: None,
        }
    }

    /// Replay a measured trace with a benchmark timer override.
    #[must_use]
    pub fn replay(timer: Timer) -> Self {
        Self {
            timer: Some(timer),
            ..Self::new(Source::Unmeasured)
        }
    }

    #[must_use]
    pub fn deadline(&self) -> Option<Duration> {
        self.deadline
    }

    /// Supply all events at one instant together, or none for a clock tick. Local times
    /// are decoded positions, server times elapsed since capture start.
    pub fn advance<'a>(
        &mut self,
        at: Duration,
        events: impl IntoIterator<Item = Hypothesis<'a>>,
    ) -> Vec<Change> {
        let mut out = Vec::new();
        let quiet = match self.timer {
            None => return out,
            Some(Timer::Decoded(delay)) => delay,
            Some(Timer::Arrival(delay)) => {
                if let Some(due) = self.deadline.filter(|due| *due < at) {
                    out.push(self.expire(due));
                }
                delay
            }
        };
        let mut changed = None;
        let mut revised = false;
        for event in events {
            let raw = match event {
                Hypothesis::Partial(text) if self.last.as_deref() == Some(text) => continue,
                Hypothesis::Partial(text) | Hypothesis::Final(text) => text,
            };
            let hypothesis = words(raw);
            let text = hypothesis.concat();
            let kept = same(&self.committed.letters, &text);
            self.committed.see(&hypothesis, kept);
            let before = self.committed.letters.len();
            let mut to = before;
            if kept < before {
                revised = true;
                to = self.committed.cut(kept, std::iter::empty());
            }
            self.deadline = None;
            if let Hypothesis::Partial(_) = event {
                if self.last.is_some() {
                    let agreed = same(&self.previous.concat(), &text);
                    to = to.max(
                        self.committed
                            .cut(agreed, ends(&self.previous).chain(ends(&hypothesis))),
                    );
                    if to < text.len() {
                        self.deadline = Some(at.saturating_add(quiet));
                    }
                } else if text.is_empty() {
                    continue;
                }
            }
            if matches!(event, Hypothesis::Partial(_)) || self.last.is_some() {
                self.last = Some(raw.to_owned());
            }
            if to != before {
                self.committed.set(&hypothesis, to);
                changed = Some(display(raw, to));
            }
            self.previous = hypothesis;
        }
        if let Some(due) = self.deadline.filter(|due| *due <= at) {
            let mut change = self.expire(due);
            change.revised = revised;
            out.push(change);
        } else if let Some(text) = changed {
            out.push(Change { at, text, revised });
        }
        out
    }

    fn expire(&mut self, at: Duration) -> Change {
        self.deadline = None;
        self.committed
            .set(&self.previous, self.previous.concat().len());
        Change {
            at,
            text: self.last.as_deref().unwrap_or_default().to_owned(),
            revised: false,
        }
    }
}

/// Map the normalized byte boundary back to the original spelling, including ß → ss.
fn display(raw: &str, to: usize) -> String {
    if to == 0 {
        return String::new();
    }
    let mut count = 0;
    for (i, c) in raw.char_indices() {
        count += c
            .to_lowercase()
            .filter(|c| c.is_alphanumeric())
            .map(|c| if c == 'ß' { 2 } else { c.len_utf8() })
            .sum::<usize>();
        if count >= to {
            return raw[..i + c.len_utf8()].to_owned();
        }
    }
    raw.to_owned()
}

#[cfg(test)]
mod tests {
    use super::Hypothesis::{Final, Partial};
    use super::*;
    use crate::recognizer::{
        FakeRecognizer, Observation, Recognizer, RecognizerEvent, RecognizerSession,
    };
    use proptest::prelude::*;

    const STREAMING: Source = Source::Local(CatalogSpeech::Nemotron160ms);

    #[test]
    fn only_measured_recognizers_settle_after_a_second_distinct_partial() {
        for (source, delay) in [
            (STREAMING, Some(300)),
            (Source::Local(CatalogSpeech::Unified160ms), Some(300)),
            (Source::Qwen3AsrServer, Some(500)),
            (Source::Local(CatalogSpeech::ParakeetTdtV3), None),
            (Source::Unmeasured, None),
        ] {
            let mut rule = Committer::new(source);
            assert_eq!(rule.advance(Duration::ZERO, [Partial("Öffne")]), []);
            assert_eq!(rule.advance(Duration::from_secs(5), [Partial("Öffne")]), []);
            assert_eq!(rule.deadline(), None);
            let start = Duration::from_secs(6);
            let changes = rule.advance(start, [Partial("Öffne Straße")]);
            let Some(delay) = delay else {
                assert_eq!(changes, []);
                assert_eq!(
                    rule.advance(Duration::from_secs(20), [Partial("Öffne Straße jetzt")]),
                    []
                );
                assert_eq!(rule.deadline(), None);
                continue;
            };
            assert_eq!(
                changes,
                [Change {
                    at: start,
                    text: "Öffne".into(),
                    revised: false
                }]
            );
            let due = start + Duration::from_millis(delay);
            assert_eq!(
                rule.advance(
                    due.saturating_sub(Duration::from_nanos(1)),
                    [Partial("Öffne Straße")]
                ),
                []
            );
            assert_eq!(
                rule.advance(due, []),
                [Change {
                    at: due,
                    text: "Öffne Straße".into(),
                    revised: false
                }]
            );
            assert_eq!(
                rule.advance(
                    due + Duration::from_secs(1),
                    [Partial("öffnestrasse jetzt")]
                ),
                []
            );
        }
    }

    #[test]
    fn revisions_and_segment_finals_precede_a_simultaneous_timer() {
        let ms = Duration::from_millis;
        for (source, next, expected) in [
            (STREAMING, ms(480), vec![]),
            (
                Source::Qwen3AsrServer,
                ms(720),
                vec![
                    Change {
                        at: ms(660),
                        text: "open edge".into(),
                        revised: false,
                    },
                    Change {
                        at: ms(720),
                        text: "open".into(),
                        revised: true,
                    },
                ],
            ),
        ] {
            let mut rule = Committer::new(source);
            rule.advance(ms(80), [Partial("open")]);
            rule.advance(ms(160), [Partial("open edge")]);
            assert_eq!(rule.advance(ms(400), []), []);
            assert_eq!(rule.advance(next, [Partial("open chrome")]), expected);
        }
        for (events, expected) in [
            (vec![Partial("open chrome")], None),
            (vec![Final("open edge")], None),
            (
                vec![Partial("open edge."), Partial("open chrome")],
                Some(("open", true)),
            ),
            (
                vec![Partial("open edge now"), Partial("open edge now please")],
                Some(("open edge now", false)),
            ),
            (vec![Partial("")], Some(("", true))),
        ] {
            let mut rule = Committer::new(STREAMING);
            rule.advance(ms(0), [Partial("open")]);
            rule.advance(ms(100), [Partial("open edge")]);
            let changes = rule.advance(ms(400), events);
            assert_eq!(
                changes,
                expected
                    .map(|(text, revised)| Change {
                        at: ms(400),
                        text: text.into(),
                        revised
                    })
                    .as_slice()
            );
        }
        let mut rule = Committer::new(STREAMING);
        for (at, event, expected) in [
            (0, Partial("open"), None),
            (100, Partial("open edge"), Some(("open", false))),
            (150, Final("open edge"), None),
            (700, Partial("open edge and"), Some(("open edge", false))),
            (
                800,
                Partial("open edge and go"),
                Some(("open edge and", false)),
            ),
            (900, Final("open edge instead"), Some(("open edge", true))),
        ] {
            let changes = rule.advance(ms(at), [event]);
            assert_eq!(
                changes,
                expected
                    .map(|(text, revised)| Change {
                        at: ms(at),
                        text: text.into(),
                        revised
                    })
                    .as_slice()
            );
        }
        assert_eq!(rule.advance(ms(2000), []), []);
    }

    #[tokio::test(start_paused = true)]
    async fn decoded_time_alone_drives_quiet_even_when_progress_arrives_in_a_batch() {
        let ms = Duration::from_millis;
        for wall in [
            [80, 160, 400, 480],
            [480, 560, 800, 880],
            [80, 160, 5400, 5480],
            [80, 160, 800, 800],
        ] {
            let (recognizer, mut control) = FakeRecognizer::new();
            control.ready();
            let mut session = recognizer.connect().await.expect("connected");
            for (position, text) in [
                (80, Some("open")),
                (160, Some("open edge")),
                (400, None),
                (480, None),
            ] {
                control.decoded(
                    ms(position),
                    text.map(|s| RecognizerEvent::Partial(s.into())),
                );
            }
            let mut rule = Committer::new(STREAMING);
            let start = tokio::time::Instant::now();
            let mut changes = Vec::new();
            for elapsed in wall {
                tokio::time::advance(ms(elapsed).saturating_sub(start.elapsed())).await;
                let Observation::Decoded { position, event } =
                    session.next_observation().await.expect("observation")
                else {
                    panic!("no position")
                };
                let partial = event.as_ref().map(|event| match event {
                    RecognizerEvent::Partial(text) => Partial(text),
                    _ => panic!("unexpected event"),
                });
                changes.extend(rule.advance(position, partial));
            }
            assert_eq!(
                changes,
                [
                    Change {
                        at: ms(160),
                        text: "open".into(),
                        revised: false
                    },
                    Change {
                        at: ms(460),
                        text: "open edge".into(),
                        revised: false
                    },
                ]
            );
        }
    }
    #[test]
    fn growth_and_respacing_preserve_words_until_the_spelling_changes() {
        for (first, next, expected) in [
            ("back", "backup", None),
            ("open edge", "openedge", None),
            ("open edge", "open chrome", Some("open")),
            ("open edge", "", Some("")),
            ("close this tablet", "close this taboo", Some("close this")),
            ("open edge now", "openedgelater", Some("openedge")),
        ] {
            let mut rule = Committer::new(STREAMING);
            rule.advance(Duration::ZERO, [Partial(first)]);
            let at = Duration::from_millis(80);
            assert_eq!(
                rule.advance(at, [Partial(&format!("{first} please"))]),
                [Change {
                    at,
                    text: first.into(),
                    revised: false
                }]
            );
            let at = Duration::from_millis(160);
            assert_eq!(
                rule.advance(at, [Partial(next)]),
                expected
                    .map(|text| Change {
                        at,
                        text: text.into(),
                        revised: true
                    })
                    .as_slice(),
                "{first} to {next}"
            );
        }
    }

    /// Hypotheses spelled from `steps`: each keeps some of the previous letters, adds some, and spaces them by a
    /// bit mask, as recognizers respace and rewrite text.
    fn spelled(steps: &[(usize, String, u16, u8)]) -> Vec<(Duration, Vec<String>)> {
        let mut letters = String::new();
        let mut tenths = 10;
        let mut out: Vec<(Duration, Vec<String>)> = Vec::new();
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
                out.push((Duration::from_millis(u64::from(tenths) * 100), hypothesis));
            }
        }
        out
    }

    fn steps(
        keep: impl Strategy<Value = usize>,
    ) -> impl Strategy<Value = Vec<(usize, String, u16, u8)>> {
        prop::collection::vec((keep, "[ab]{0,3}", any::<u16>(), 1u8..6), 2..9)
    }

    fn changes(trace: &[(Duration, Vec<String>)]) -> Vec<Change> {
        let mut rule = Committer::new(STREAMING);
        let ((at, last), heard) = trace.split_last().expect("nonempty trace");
        let mut out = Vec::new();
        for (time, hypothesis) in heard {
            out.extend(rule.advance(*time, [Partial(&hypothesis.join(" "))]));
        }
        out.extend(rule.advance(*at + Duration::from_millis(500), [Final(&last.join(" "))]));
        out
    }

    proptest! {
        #[test]
        fn growing_letters_are_never_revised_whatever_the_spacing(steps in steps(Just(usize::MAX))) {
            let partials = spelled(&steps);
            let out = changes(&partials);
            prop_assert!(out.iter().all(|c| !c.revised), "{partials:?} {out:?}");
        }

        #[test]
        fn committed_words_that_every_later_hypothesis_keeps_are_never_dropped(steps in steps(0usize..12)) {
            let partials = spelled(&steps);
            let out = changes(&partials);
            for (i, c) in out.iter().enumerate() {
                let committed = words(&c.text);
                for n in 1..=committed.len() {
                    let prefix = &committed[..n];
                    let kept = partials.iter().filter(|(at, _)| *at >= c.at).all(|(_, h)| keeps(prefix, h))
                        && keeps(prefix, &partials.last().expect("nonempty trace").1);
                    prop_assert!(
                        !kept || out[i..].iter().all(|later| keeps(prefix, &words(&later.text))),
                        "{partials:?} {out:?}"
                    );
                }
            }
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
