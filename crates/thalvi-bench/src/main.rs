//! Thalvi's speech-to-action bench. Stage one: how early partial transcripts make a spoken command actionable.

mod play;
mod prefix;
mod report;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use thalvi_desktop::device::Step;
use thalvi_desktop::entries::Realtime;
use thalvi_desktop::local::{LocalRecognizer, ModelSource};
use thalvi_desktop::metrics::Recorder;
use thalvi_desktop::phrases::WordList;
use thalvi_desktop::realtime::RealtimeRecognizer;
use thalvi_desktop::recognizer::{Recognizer, RecognizerError};
use thalvi_desktop::transducer::{Transducer, TransducerFiles};

use crate::play::{Fixture, Run, play};

const PHRASES: &str = include_str!("../phrases.json");

const USAGE: &str = "usage:
  thalvi-bench --fixtures DIR --out RUNS.jsonl [--lang en] [--repeat N] [--quiet S] --model PREFIX
  thalvi-bench --fixtures DIR --out RUNS.jsonl [--lang en] [--repeat N] [--quiet S] --url WS_URL --name NAME
  thalvi-bench --replay RUNS.jsonl [--quiet S]
PREFIX names a local model's files without their suffix, such as MODELS/nemotron_160ms. A server gets its key
from THALVI_BENCH_API_KEY when set. RUNS.jsonl is appended to; --replay only reports it.";

/// A local transducer model loaded from its files, on the CPU.
struct Files(TransducerFiles);

impl ModelSource for Files {
    type Model = Transducer;

    fn load(
        &self,
        _step: impl Fn(Step) + Send + Sync,
    ) -> impl Future<Output = Result<Transducer, RecognizerError>> + Send {
        std::future::ready(
            Transducer::load(&self.0, &WordList::default())
                .map_err(|error| RecognizerError::said(error.to_string())),
        )
    }
}

#[derive(Default)]
struct Args {
    fixtures: Option<PathBuf>,
    out: Option<PathBuf>,
    replay: Option<PathBuf>,
    lang: Option<String>,
    repeat: usize,
    quiet: Option<f64>,
    model: Option<String>,
    url: Option<String>,
    name: Option<String>,
}

fn args() -> Result<Args, String> {
    let mut args = Args {
        repeat: 1,
        ..Args::default()
    };
    let mut given = std::env::args().skip(1);
    while let Some(flag) = given.next() {
        let mut value = || given.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--fixtures" => args.fixtures = Some(value()?.into()),
            "--out" => args.out = Some(value()?.into()),
            "--replay" => args.replay = Some(value()?.into()),
            "--lang" => args.lang = Some(value()?),
            "--repeat" => args.repeat = value()?.parse().map_err(|_| "--repeat takes a count")?,
            "--quiet" => args.quiet = Some(value()?.parse().map_err(|_| "--quiet takes seconds")?),
            "--model" => args.model = Some(value()?),
            "--url" => args.url = Some(value()?),
            "--name" => args.name = Some(value()?),
            _ => return Err(format!("unknown argument {flag}")),
        }
    }
    Ok(args)
}

fn fixtures(dir: &Path, lang: Option<&str>) -> Result<Vec<Fixture>, String> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|error| format!("{}: {error}", dir.display()))?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|e| e == "wav"))
        .collect();
    paths.sort();
    let mut chosen = paths
        .iter()
        .map(|path| Fixture::read(path))
        .collect::<Result<Vec<_>, _>>()?;
    chosen
        .retain(|fixture| lang.is_none_or(|lang| fixture.phrase.starts_with(&format!("{lang}_"))));
    if chosen.is_empty() {
        return Err(format!("no fixture in {}", dir.display()));
    }
    Ok(chosen)
}

/// Plays every fixture `repeat` times, rotating the order each round, and appends each run to `out` as it ends.
async fn bench<R: Recognizer>(
    recognizer: &R,
    name: &str,
    fixtures: &[Fixture],
    repeat: usize,
    out: &Path,
) -> Result<Vec<Run>, String> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out)
        .map_err(|error| format!("{}: {error}", out.display()))?;
    let mut runs = Vec::new();
    for round in 0..repeat {
        for k in 0..fixtures.len() {
            let fixture = &fixtures[(k + round) % fixtures.len()];
            let session = recognizer
                .connect()
                .await
                .map_err(|error| error.to_string())?;
            let run = play(session, fixture, name, round)
                .await
                .map_err(|error| format!("{}: {error}", fixture.name))?;
            println!("{name} r{round} {}: {}", fixture.name, run.final_text);
            let line = serde_json::to_string(&run).map_err(|error| error.to_string())?;
            writeln!(file, "{line}").map_err(|error| error.to_string())?;
            runs.push(run);
        }
    }
    Ok(runs)
}

async fn run() -> Result<String, String> {
    let args = args()?;
    let phrases = report::phrases(PHRASES)?;
    let runs: Vec<Run> = if let Some(replay) = &args.replay {
        std::fs::read_to_string(replay)
            .map_err(|error| format!("{}: {error}", replay.display()))?
            .lines()
            .map(|line| {
                serde_json::from_str(line).map_err(|error| format!("{}: {error}", replay.display()))
            })
            .collect::<Result<_, _>>()?
    } else {
        let (Some(dir), Some(out)) = (&args.fixtures, &args.out) else {
            return Err(USAGE.into());
        };
        let fixtures = fixtures(dir, args.lang.as_deref())?;
        if let Some(prefix) = &args.model {
            let file = |part: &str| PathBuf::from(format!("{prefix}.{part}"));
            let files = TransducerFiles {
                encoder: file("encoder.int8.onnx"),
                decoder: file("decoder.int8.onnx"),
                joiner: file("joiner.int8.onnx"),
                tokens: file("tokens.txt"),
            };
            let name = Path::new(prefix)
                .file_name()
                .map_or_else(|| prefix.clone(), |n| n.to_string_lossy().into_owned());
            let local =
                LocalRecognizer::new(Files(files), &name, &name, Recorder::disabled().metrics());
            local.load().await.map_err(|error| error.to_string())?;
            bench(&local, &name, &fixtures, args.repeat, out).await?
        } else if let (Some(url), Some(name)) = (&args.url, &args.name) {
            let key = std::env::var("THALVI_BENCH_API_KEY").unwrap_or_default();
            let server = Realtime::new(url, name, key)?;
            bench(
                &RealtimeRecognizer::new(name, &server, &WordList::default()),
                name,
                &fixtures,
                args.repeat,
                out,
            )
            .await?
        } else {
            return Err(USAGE.into());
        }
    };
    let mut by_recognizer: std::collections::BTreeMap<&str, Vec<&Run>> =
        std::collections::BTreeMap::new();
    for run in &runs {
        by_recognizer.entry(&run.recognizer).or_default().push(run);
    }
    by_recognizer
        .values()
        .map(|runs| report::report(runs, &phrases, args.quiet))
        .collect()
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(report) => {
            println!("\n{report}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
