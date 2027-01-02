//! Thalvi's speech-to-action bench. Stage one: how early partial transcripts make a spoken command actionable.

mod play;
mod replay;
mod report;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use thalvi_desktop::chosen::Preload;
use thalvi_desktop::device::{Adapter, Adapters, Attempt, Gpu, Step};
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
  thalvi-bench --fixtures DIR --out RUNS.jsonl [--lang en] [--repeat N] [--quiet S] --model PREFIX [--gpu]
  thalvi-bench --fixtures DIR --out RUNS.jsonl [--lang en] [--repeat N] [--quiet S] --url WS_URL --name NAME
  thalvi-bench --replay RUNS.jsonl [--quiet S]
PREFIX names a local model's files without their suffix, such as MODELS/nemotron_160ms; --gpu runs its fp16
export in PREFIX.gpu on this computer's GPU, as Thalvi does, and fails rather than fall back to the CPU. A server gets its key
from THALVI_BENCH_API_KEY when set. RUNS.jsonl is appended to; --replay only reports it.";

/// A local transducer model loaded from its files, on the CPU or on a GPU.
enum Files {
    Cpu(TransducerFiles),
    Gpu(TransducerFiles, Gpu),
}

impl ModelSource for Files {
    type Model = Transducer;

    fn load(
        &self,
        _step: impl Fn(Step) + Send + Sync,
    ) -> impl Future<Output = Result<Transducer, RecognizerError>> + Send {
        let phrases = WordList::default();
        std::future::ready(match self {
            Self::Cpu(files) => Transducer::load(files, &phrases)
                .map_err(|error| RecognizerError::said(error.to_string())),
            Self::Gpu(files, gpu) => Transducer::load_gpu(files, &phrases, gpu.clone()).map_err(
                |attempt| match attempt {
                    Attempt::Fallback(reason) => RecognizerError::said(format!(
                        "{} would run it on the CPU ({reason:?}); the warning above says why",
                        gpu.name
                    )),
                    Attempt::Failed(error) => RecognizerError::said(error.to_string()),
                },
            ),
        })
    }
}

/// Where the runs come from.
enum Mode {
    /// Report runs recorded earlier.
    Replay(PathBuf),
    /// Play fixtures and append each run to `out`.
    Play {
        fixtures: PathBuf,
        out: PathBuf,
        lang: Option<String>,
        repeat: usize,
        recognizer: Source,
    },
}

enum Source {
    /// A local transducer, by the path prefix of its files, on a GPU when `gpu`.
    Model {
        prefix: String,
        gpu: bool,
    },
    Server {
        url: String,
        name: String,
    },
}

/// The command line; `quiet` is a positive number of seconds when given.
fn args() -> Result<(Mode, Option<f64>), String> {
    let mut flags = std::collections::BTreeMap::new();
    let mut given = std::env::args().skip(1);
    while let Some(flag) = given.next() {
        let value = if flag == "--gpu" {
            String::new()
        } else {
            given
                .next()
                .ok_or(format!("{flag} needs a value\n{USAGE}"))?
        };
        if flags.insert(flag.clone(), value).is_some() {
            return Err(format!("{flag} is given twice"));
        }
    }
    let quiet = flags
        .remove("--quiet")
        .map(|value| {
            value
                .parse()
                .ok()
                .filter(|seconds: &f64| seconds.is_finite() && *seconds > 0.0)
                .ok_or("--quiet takes a positive number of seconds")
        })
        .transpose()?;
    let mode = if let Some(file) = flags.remove("--replay") {
        Mode::Replay(file.into())
    } else {
        let recognizer = match (
            flags.remove("--model"),
            flags.remove("--url"),
            flags.remove("--name"),
        ) {
            (Some(prefix), None, None) => Source::Model {
                prefix,
                gpu: flags.remove("--gpu").is_some(),
            },
            (None, Some(url), Some(name)) => Source::Server { url, name },
            _ => return Err(USAGE.into()),
        };
        Mode::Play {
            fixtures: flags.remove("--fixtures").ok_or(USAGE)?.into(),
            out: flags.remove("--out").ok_or(USAGE)?.into(),
            lang: flags.remove("--lang"),
            repeat: flags.remove("--repeat").map_or(Ok(1), |count| {
                count
                    .parse()
                    .ok()
                    .filter(|&count| count > 0)
                    .ok_or("--repeat takes a positive count")
            })?,
            recognizer,
        }
    };
    if let Some(flag) = flags.keys().next() {
        return Err(format!("{flag} does not fit here\n{USAGE}"));
    }
    Ok((mode, quiet))
}

fn fixtures(dir: &Path, lang: Option<&str>) -> Result<Vec<Fixture>, String> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|error| format!("{}: {error}", dir.display()))?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|e| e == "wav"))
        .collect();
    paths.sort();
    let prefix = lang.map(|lang| format!("{lang}_"));
    let chosen = paths
        .iter()
        .filter(|path| {
            prefix.as_ref().is_none_or(|prefix| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(prefix))
            })
        })
        .map(|path| Fixture::read(path))
        .collect::<Result<Vec<_>, _>>()?;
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
    let (mode, quiet) = args()?;
    let phrases = report::phrases(PHRASES)?;
    let runs: Vec<Run> = match mode {
        Mode::Replay(file) => {
            let input = std::fs::read_to_string(&file)
                .map_err(|error| format!("{}: {error}", file.display()))?;
            let failed = |error| format!("{}: {error}", file.display());
            if input.trim_start().starts_with('[') {
                serde_json::from_str(&input).map_err(failed)?
            } else {
                input
                    .lines()
                    .map(serde_json::from_str)
                    .collect::<Result<_, _>>()
                    .map_err(failed)?
            }
        }
        Mode::Play {
            fixtures: dir,
            out,
            lang,
            repeat,
            recognizer,
        } => {
            let fixtures = fixtures(&dir, lang.as_deref())?;
            match recognizer {
                Source::Model { prefix, gpu } => {
                    let file = |part: &str| PathBuf::from(format!("{prefix}.{part}"));
                    let tokens = file("tokens.txt");
                    let mut name = Path::new(&prefix)
                        .file_name()
                        .map_or_else(|| prefix.clone(), |n| n.to_string_lossy().into_owned());
                    let files = if gpu {
                        let Adapter::Discrete(gpu) = Adapters::default().check() else {
                            return Err("this computer has no GPU that Thalvi would use".into());
                        };
                        eprintln!("GPU: {} ({})", gpu.name, gpu.api);
                        name.push_str(".gpu");
                        let file = |part: &str| PathBuf::from(format!("{prefix}.gpu/{part}"));
                        if let Some(missing) = [
                            "encoder.fp16.onnx",
                            "encoder.fp16.onnx.data",
                            "decoder.fp32.onnx",
                            "joiner.fp32.onnx",
                        ]
                        .map(file)
                        .iter()
                        .chain([&tokens])
                        .find(|path| !path.is_file())
                        {
                            return Err(format!(
                                "{} is missing; --gpu needs Thalvi's GPU download in {prefix}.gpu",
                                missing.display()
                            ));
                        }
                        let files = TransducerFiles {
                            encoder: file("encoder.fp16.onnx"),
                            decoder: file("decoder.fp32.onnx"),
                            joiner: file("joiner.fp32.onnx"),
                            tokens,
                        };
                        Files::Gpu(files, gpu)
                    } else {
                        Files::Cpu(TransducerFiles {
                            encoder: file("encoder.int8.onnx"),
                            decoder: file("decoder.int8.onnx"),
                            joiner: file("joiner.int8.onnx"),
                            tokens,
                        })
                    };
                    let local =
                        LocalRecognizer::new(files, &name, &name, Recorder::disabled().metrics());
                    local.load().await.map_err(|error| error.to_string())?;
                    bench(&local, &name, &fixtures, repeat, &out).await?
                }
                Source::Server { url, name } => {
                    let key = std::env::var("THALVI_BENCH_API_KEY").unwrap_or_default();
                    let server = Realtime::new(&url, &name, key)?;
                    let server = RealtimeRecognizer::new(&name, &server, &WordList::default());
                    bench(&server, &name, &fixtures, repeat, &out).await?
                }
            }
        }
    };
    let mut by_recognizer: std::collections::BTreeMap<&str, Vec<&Run>> =
        std::collections::BTreeMap::new();
    for run in &runs {
        by_recognizer.entry(&run.recognizer).or_default().push(run);
    }
    let reports = by_recognizer
        .values()
        .map(|runs| report::report(runs, &phrases, quiet))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(reports.join("\n"))
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(tracing_subscriber::filter::LevelFilter::WARN)
        .init();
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
