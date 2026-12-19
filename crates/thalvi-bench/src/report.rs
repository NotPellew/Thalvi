//! Scores recorded runs against the fixture phrases' milestones under the stable-prefix rule, with every
//! population counted separately.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use regex::Regex;
use serde::Deserialize;

use crate::play::Run;
use crate::prefix::{Commit, commits, quiet_timer, words};

#[derive(Deserialize)]
struct RawPhrases {
    phrases: Vec<RawPhrase>,
}

#[derive(Deserialize)]
struct RawPhrase {
    id: String,
    milestones: Vec<RawMilestone>,
    correction: Option<RawCorrection>,
}

#[derive(Deserialize)]
struct RawMilestone {
    all: Vec<String>,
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
                .map(|m| Patterns::new(&m.all))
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

/// What the rule did for one milestone of one run.
struct Outcome {
    final_has: bool,
    /// When the committed words first reached the milestone, and whether words it rests on were taken back later.
    commit: Option<(f64, bool)>,
}

fn outcome(milestone: &Patterns, timeline: &[Commit], last: &[String]) -> Outcome {
    let commit = timeline.iter().enumerate().find_map(|(i, c)| {
        let n = milestone.reached(&c.words)?;
        let retracted = timeline[i + 1..]
            .iter()
            .any(|later| later.revised && later.words.len() < n);
        Some((c.at, retracted))
    });
    Outcome {
        final_has: milestone.found(last),
        commit,
    }
}

#[derive(Default)]
struct Tally {
    runs: usize,
    final_has: usize,
    early: usize,
    retracted: usize,
    final_lacks: usize,
    false_triggers: usize,
    before_endpoint: Vec<f64>,
    before_final: Vec<f64>,
}

impl Tally {
    fn add(&mut self, outcome: &Outcome, run: &Run) {
        self.runs += 1;
        let early = outcome.commit.filter(|(at, _)| *at < run.final_at);
        if !outcome.final_has {
            self.final_lacks += 1;
            self.false_triggers += usize::from(early.is_some());
            return;
        }
        self.final_has += 1;
        if let Some((at, retracted)) = early {
            self.early += 1;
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

fn seconds(value: Option<f64>) -> String {
    value.map_or_else(|| "-".into(), |s| format!("{s:.2} s"))
}

fn spread(values: &[f64]) -> String {
    format!(
        "{} ({}-{})",
        seconds(percentile(values, 50)),
        seconds(percentile(values, 10)),
        seconds(percentile(values, 90))
    )
}

/// The runs' distinct normalized hypotheses with their times.
fn hypotheses(run: &Run) -> Vec<(f64, Vec<String>)> {
    let mut out: Vec<(f64, Vec<String>)> = Vec::new();
    for (at, text) in &run.partials {
        let heard = words(text);
        if !heard.is_empty() && out.last().is_none_or(|(_, last)| *last != heard) {
            out.push((*at, heard));
        }
    }
    out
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
        .flat_map(|run| run.partials.windows(2).map(|pair| pair[1].0 - pair[0].0))
        .collect();
    let interval = percentile(&gaps, 50).ok_or("no run has two partials")?;
    let quiet = quiet.unwrap_or_else(|| quiet_timer(interval));
    let (mut first, mut last) = (Tally::default(), Tally::default());
    let (mut revised, mut corrections, mut wrong_early, mut deaf) = (0, 0, 0, 0);
    let mut final_after_endpoint = Vec::new();
    for run in runs {
        let phrase = phrases
            .get(&run.phrase)
            .ok_or_else(|| format!("unknown phrase {}", run.phrase))?;
        let final_words = words(&run.final_text);
        let timeline = commits(quiet, &hypotheses(run), run.final_at, &final_words);
        revised += usize::from(timeline.iter().any(|c| c.revised));
        deaf += usize::from(final_words.is_empty());
        first.add(
            &outcome(&phrase.milestones[0], &timeline, &final_words),
            run,
        );
        last.add(
            &outcome(
                &phrase.milestones[phrase.milestones.len() - 1],
                &timeline,
                &final_words,
            ),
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
        "### {name}, {runs} runs, quiet timer {quiet:.1} s

- Partial interval p50: {interval}
- Final after the scheduled endpoint: {final_after}
- Runs whose final heard no words: {deaf} of {runs}
- Runs whose committed words were revised: {revised} of {runs}
- Corrections whose taken-back object committed early: {wrong_early} of {corrections}

| Milestone | Runs | Final has it | Committed early | Later retracted | Final lacks it | False triggers \
| Lead vs endpoint (estimate) | Lead vs final (estimate) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
",
        runs = runs.len(),
        interval = seconds(Some(interval)),
        final_after = spread(&final_after_endpoint),
    );
    for (milestone, t) in [("first actionable", &first), ("last scripted", &last)] {
        let _ = writeln!(
            out,
            "| {milestone} | {} | {} | {} | {} | {} | {} | {} | {} |",
            t.runs,
            t.final_has,
            t.early,
            t.retracted,
            t.final_lacks,
            t.false_triggers,
            spread(&t.before_endpoint),
            seconds(percentile(&t.before_final, 50)),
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
                .map(|(at, text)| (*at, (*text).into()))
                .collect(),
            final_text: final_text.into(),
        }
    }

    #[test]
    fn every_fixture_phrase_has_milestones_whose_patterns_compile() {
        let phrases = phrases(crate::PHRASES).unwrap_or_else(|error| panic!("{error}"));
        assert!(phrases.len() >= 20, "{}", phrases.len());
    }

    #[test]
    fn false_triggers_count_only_runs_whose_final_lacks_the_milestone() {
        let phrases = phrases(
            r#"{"phrases": [{"id": "edge", "milestones": [{"all": ["\\bopen", "\\bedge"]}],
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
            run("edge", &[(1.0, "open"), (1.2, "open")], "open"),
        ];
        let report = report(&runs.iter().collect::<Vec<_>>(), &phrases, Some(0.3))
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(
            report.contains("| first actionable | 4 | 2 | 1 | 0 | 2 | 1 |"),
            "{report}"
        );
        assert!(
            report.contains("taken-back object committed early: 1 of 4"),
            "{report}"
        );
    }
}
