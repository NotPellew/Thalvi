//! Scores recorded runs against the fixture phrases' milestones under the stable-prefix rule, with every
//! population counted separately.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use regex::Regex;
use serde::Deserialize;

use crate::play::{Record, Run, TranscriptEvent};
use crate::replay::{Commit, quiet_timer, timeline};
use thalvi_desktop::recognizer::prefix::{keeps, words};

#[derive(Deserialize)]
struct RawPhrases {
    phrases: Vec<RawPhrase>,
}

#[derive(Deserialize)]
struct RawPhrase {
    id: String,
    /// Each milestone: patterns that must all match.
    milestones: Vec<Vec<String>>,
    correction: Option<RawCorrection>,
}

#[derive(Deserialize)]
struct RawCorrection {
    wrong: String,
    marker: String,
}

/// Patterns that must all match the normalized words.
struct Patterns(Vec<Regex>);

impl Patterns {
    fn new(sources: &[String]) -> Result<Self, String> {
        sources
            .iter()
            .map(|source| Regex::new(source).map_err(|error| format!("{source}: {error}")))
            .collect::<Result<_, _>>()
            .map(Self)
    }

    fn found(&self, words: &[String]) -> bool {
        let text = words.join(" ");
        self.0.iter().all(|pattern| pattern.is_match(&text))
    }

    /// Words in the shortest prefix that satisfies every pattern.
    fn reached(&self, words: &[String]) -> Option<usize> {
        if !self.found(words) {
            return None;
        }
        (1..=words.len()).find(|&n| self.found(&words[..n]))
    }
}

/// A fixture phrase: milestones in spoken order, the first actionable one first, and for a spoken correction
/// the object taken back and the word that takes it back.
pub struct Phrase {
    milestones: Vec<Patterns>,
    correction: Option<(Patterns, Patterns)>,
}

/// Reads `phrases.json`.
///
/// # Errors
/// A phrase without milestones, or a pattern that is not a regular expression.
pub fn phrases(json: &str) -> Result<BTreeMap<String, Phrase>, String> {
    let raw: RawPhrases = serde_json::from_str(json).map_err(|error| error.to_string())?;
    raw.phrases
        .into_iter()
        .map(|phrase| {
            if phrase.milestones.is_empty() {
                return Err(format!("{} has no milestone", phrase.id));
            }
            let milestones = phrase
                .milestones
                .iter()
                .map(|m| Patterns::new(m))
                .collect::<Result<_, _>>()?;
            let correction = phrase
                .correction
                .map(|c| Ok::<_, String>((Patterns::new(&[c.wrong])?, Patterns::new(&[c.marker])?)))
                .transpose()?;
            Ok((
                phrase.id,
                Phrase {
                    milestones,
                    correction,
                },
            ))
        })
        .collect()
}

/// What the rule did for one milestone, over runs.
#[derive(Default)]
struct Tally {
    final_has: usize,
    retracted: usize,
    final_lacks: usize,
    false_triggers: usize,
    before_endpoint: Vec<f64>,
    before_final: Vec<f64>,
}

impl Tally {
    /// Counts the first commit that reached `milestone` before the final, and whether a later commit dropped the
    /// prefix it rested on.
    fn add(&mut self, milestone: &Patterns, timeline: &[Commit], last: &[String], run: &Run) {
        let early = timeline.iter().enumerate().find_map(|(i, c)| {
            let n = milestone.reached(&c.words)?;
            let retracted = timeline[i + 1..]
                .iter()
                .any(|later| !keeps(&c.words[..n], &later.words));
            Some((c.at, retracted))
        });
        let early = early.filter(|(at, _)| *at < run.final_at);
        if !milestone.found(last) {
            self.final_lacks += 1;
            self.false_triggers += usize::from(early.is_some());
            return;
        }
        self.final_has += 1;
        if let Some((at, retracted)) = early {
            self.retracted += usize::from(retracted);
            self.before_endpoint.push(run.endpoint - at);
            self.before_final.push(run.final_at - at);
        }
    }
}

/// The `q`th percentile with linear interpolation; `None` for no values.
fn percentile(values: &[f64], q: usize) -> Option<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = q * sorted.len().checked_sub(1)?;
    let (low, high) = (sorted[rank / 100], sorted[rank.div_ceil(100)]);
    Some(low + (high - low) * f64::from(u8::try_from(rank % 100).ok()?) / 100.0)
}

/// Seconds to two places, without a unit.
fn seconds(value: Option<f64>) -> String {
    value.map_or_else(
        || "-".into(),
        |s| format!("{:.2}", (s * 100.0).round() / 100.0 + 0.0),
    )
}

/// The median with the unit, then p10-p90 in brackets.
fn spread(values: &[f64]) -> String {
    format!(
        "{} s ({}-{})",
        seconds(percentile(values, 50)),
        seconds(percentile(values, 10)),
        seconds(percentile(values, 90))
    )
}

/// The original benchmark discarded normalized duplicates before replay. New
/// recordings keep every step, including progress and segment boundaries.
fn observations(run: &Run) -> impl Iterator<Item = &Record> {
    let mut previous = Vec::new();
    run.partials.iter().filter(move |record| match record {
        Record::Partial(_, text) => {
            let heard = words(text);
            let changed = heard != previous;
            previous = heard;
            changed
        }
        Record::Step { .. } => true,
    })
}

/// A Markdown report of one recognizer's runs; `quiet` overrides the timer the heuristic derives.
///
/// # Errors
/// A run of a phrase `phrases` does not have.
pub fn report(
    runs: &[&Run],
    phrases: &BTreeMap<String, Phrase>,
    quiet: Option<f64>,
) -> Result<String, String> {
    let gaps: Vec<f64> = runs
        .iter()
        .flat_map(|run| {
            observations(run)
                .filter_map(|record| match record {
                    Record::Partial(at, _)
                    | Record::Step {
                        at,
                        event: TranscriptEvent::Partial(_),
                        ..
                    } => Some(*at),
                    Record::Step { .. } => None,
                })
                .collect::<Vec<_>>()
                .windows(2)
                .map(|pair| pair[1] - pair[0])
                .collect::<Vec<_>>()
        })
        .collect();
    let interval = percentile(&gaps, 50);
    let quiet = quiet
        .or_else(|| interval.map(quiet_timer))
        .ok_or("no run has two partials to set the quiet timer from; pass --quiet")?;
    let (mut first, mut last) = (Tally::default(), Tally::default());
    let (mut revised, mut corrections, mut wrong_early, mut deaf) = (0, 0, 0, 0);
    let mut final_after_endpoint = Vec::new();
    for run in runs {
        let phrase = phrases
            .get(&run.phrase)
            .ok_or_else(|| format!("unknown phrase {}", run.phrase))?;
        let final_words = words(&run.final_text);
        let timeline = timeline(quiet, observations(run), run.final_at, &run.final_text)?;
        revised += usize::from(timeline.iter().any(|c| c.revised));
        deaf += usize::from(final_words.is_empty());
        first.add(&phrase.milestones[0], &timeline, &final_words, run);
        last.add(
            &phrase.milestones[phrase.milestones.len() - 1],
            &timeline,
            &final_words,
            run,
        );
        if let Some((wrong, marker)) = &phrase.correction {
            corrections += 1;
            wrong_early +=
                usize::from(timeline.iter().any(|c| {
                    c.at < run.final_at && wrong.found(&c.words) && !marker.found(&c.words)
                }));
        }
        final_after_endpoint.push(run.final_at - run.endpoint);
    }
    let name = runs.first().map_or("", |run| run.recognizer.as_str());
    let mut out = format!(
        "### {name}, {runs} runs, quiet timer {quiet} s

- Partial interval p50: {interval} s
- Final after the scheduled endpoint: {final_after}
- Runs whose final heard no words: {deaf} of {runs}
- Runs whose committed words were revised: {revised} of {runs}
- Corrections whose taken-back object committed early: {wrong_early} of {corrections}

| Milestone | Runs | Final has it | Committed early | Later retracted | Final lacks it | False triggers \
| Lead vs endpoint (estimate) | Lead vs final (estimate) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
",
        runs = runs.len(),
        interval = seconds(interval),
        final_after = spread(&final_after_endpoint),
    );
    for (milestone, t) in [("first actionable", &first), ("last scripted", &last)] {
        let _ = writeln!(
            out,
            "| {milestone} | {} | {} | {} | {} | {} | {} | {} | {} |",
            t.final_has + t.final_lacks,
            t.final_has,
            t.before_final.len(),
            t.retracted,
            t.final_lacks,
            t.false_triggers,
            spread(&t.before_endpoint),
            spread(&t.before_final),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(phrase: &str, partials: &[(f64, &str)], final_text: &str) -> Run {
        Run {
            recognizer: "scripted".into(),
            fixture: format!("{phrase}@voice"),
            phrase: phrase.into(),
            repeat: 0,
            endpoint: 2.0,
            final_at: 2.5,
            partials: partials
                .iter()
                .map(|(at, text)| Record::Partial(*at, (*text).into()))
                .collect(),
            final_text: final_text.into(),
        }
    }

    #[test]
    fn every_phrase_reaches_its_milestones_only_with_the_object_words_together() {
        let phrases = phrases(crate::PHRASES).unwrap_or_else(|error| panic!("{error}"));
        let texts: serde_json::Value =
            serde_json::from_str(crate::PHRASES).unwrap_or_else(|error| panic!("{error}"));
        for phrase in texts["phrases"].as_array().into_iter().flatten() {
            let said = words(phrase["text"].as_str().unwrap_or_default());
            let id = phrase["id"].as_str().unwrap_or_default();
            let scored = &phrases[id];
            assert!(scored.milestones.iter().all(|m| m.found(&said)), "{id}");
            if let Some((wrong, marker)) = &scored.correction {
                assert!(wrong.found(&said) && marker.found(&said), "{id}");
            }
        }
        assert!(!phrases["en_close_tab"].milestones[0].found(&words("close the table")));
        let team = &phrases["en_corr_team"].milestones;
        assert!(
            !team[team.len() - 1]
                .found(&words("send the report to the finance team no the design"))
        );
    }

    #[test]
    fn populations_are_counted_apart_a_retraction_is_a_lost_prefix_and_an_empty_partial_withdraws()
    {
        let phrases = phrases(
            r#"{"phrases": [{"id": "edge", "milestones": [["\\bopen", "\\bedge"]],
                "correction": {"wrong": "\\bnotepad", "marker": "\\bno\\b"}}]}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let runs = [
            run(
                "edge",
                &[(1.0, "open"), (1.2, "open edge"), (1.4, "open edge")],
                "open edge",
            ),
            run(
                "edge",
                &[(1.0, "open"), (1.2, "open edge"), (1.4, "open edge")],
                "often hedge",
            ),
            run(
                "edge",
                &[(1.0, "open notepad"), (1.2, "open notepad no")],
                "open notepad no open edge",
            ),
            run(
                "edge",
                &[(1.0, "open"), (1.2, "open notepad no")],
                "open notepad no open edge",
            ),
            run(
                "edge",
                &[(1.0, "open"), (1.2, "open edge"), (1.6, "open chrome")],
                "open edge",
            ),
            run("edge", &[(1.0, "open"), (1.2, "open")], "open"),
            run("edge", &[(1.0, "open"), (1.2, "open edge"), (1.3, "")], ""),
        ];
        let punctuation = run(
            "edge",
            &[(1.0, "open edge"), (1.1, "Open Edge.")],
            "open edge",
        );
        let unchanged = report(&[&punctuation], &phrases, Some(0.3)).expect("legacy trace");
        assert!(
            unchanged.contains("| first actionable | 1 | 1 | 0 |"),
            "{unchanged}"
        );
        let report = report(&runs.iter().collect::<Vec<_>>(), &phrases, Some(0.3))
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            report.contains("| first actionable | 7 | 4 | 2 | 1 | 3 | 1 |"),
            "{report}"
        );
        assert!(
            report.contains("taken-back object committed early: 1 of 7"),
            "{report}"
        );
    }

    #[test]
    fn decoder_progress_times_an_early_action_at_arrival_and_a_tied_final_cancels_it() {
        use std::time::Duration;
        let phrases = phrases(crate::PHRASES).expect("fixture phrases");
        let trace = |last| {
            let mut run = run("en_edge", &[], "open edge");
            run.partials = [
                (0.1, 80, TranscriptEvent::Partial("open".into())),
                (0.2, 160, TranscriptEvent::Partial("open edge".into())),
                (1.7, 400, TranscriptEvent::Progress),
                (1.8, 480, last),
                (2.4, 560, TranscriptEvent::Final("open edge".into())),
            ]
            .into_iter()
            .map(|(at, ms, event)| Record::Step {
                at,
                decoded: Some(Duration::from_millis(ms)),
                event,
            })
            .collect();
            run
        };
        let early = trace(TranscriptEvent::Progress);
        let tied = trace(TranscriptEvent::Final("open edge".into()));
        let mut catch_up = trace(TranscriptEvent::Partial("open chrome".into()));
        catch_up.partials.remove(2);
        let same_batch = report(&[&catch_up], &phrases, Some(0.3)).expect("report");
        assert!(
            same_batch.contains("| first actionable | 1 | 1 | 0 |"),
            "{same_batch}"
        );
        assert!(
            same_batch.contains("committed words were revised: 0 of 1"),
            "{same_batch}"
        );
        let report = report(&[&early, &tied], &phrases, Some(0.32)).expect("report");
        assert!(
            report.contains("| first actionable | 2 | 2 | 1 | 0 | 0 | 0 | 0.20 s"),
            "{report}"
        );
    }
}
