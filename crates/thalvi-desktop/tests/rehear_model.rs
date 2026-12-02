//! CPU go/no-go measurement for whole-capture re-hearing on pinned LibriSpeech test-clean.
//!
//! Run with `--ignored`, tar and FFmpeg on PATH, and CPU model folders in
//! `THALVI_SPEECH_MODEL` (Streaming), `THALVI_UNIFIED_MODEL` and `THALVI_TDT_MODEL`.
//! The folders can share the installed, model-prefixed files. Set `THALVI_REHEAR_SMOKE`
//! for two speakers and one seeded case of each kind per model.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use thalvi_desktop::device::Device;
use thalvi_desktop::frame::{FRAME_SAMPLES, Frame};
use thalvi_desktop::local::{SpeechModel, SpeechStream, rehear};
use thalvi_desktop::models::{Asset, ModelKind, ModelStore};
use thalvi_desktop::phrases::WordList;
use thalvi_desktop::recognizer::{RecognizerEvent, TokenFrames};
use thalvi_desktop::transducer::{Transducer, TransducerFiles};
use thalvi_desktop::vad::VadDetector;

const TEST_CLEAN: Asset<'static> = Asset {
    kind: ModelKind::Speech,
    file_name: "librispeech-test-clean.tar.gz",
    url: "https://openslr.elda.org/resources/12/test-clean.tar.gz",
    size: 346_663_984,
    sha256: "39fde525e59672dc6d1551919b1478f724438a95aa55f874b576be21967e6c23",
};
const FRAME_MS: usize = 80;
const BASE_MS: usize = 300;
const LIMIT: Duration = Duration::from_secs(3);
const MODELS: [(&str, &str, &str); 3] = [
    (
        "Nemotron Streaming",
        "THALVI_SPEECH_MODEL",
        "nemotron_160ms",
    ),
    ("Nemotron Unified", "THALVI_UNIFIED_MODEL", "unified_160ms"),
    ("Parakeet TDT", "THALVI_TDT_MODEL", "parakeet_tdt_v3"),
];
const THRESHOLDS: [(usize, usize); 6] = [
    (BASE_MS, BASE_MS),
    (460, BASE_MS),
    (620, BASE_MS),
    (780, BASE_MS),
    (BASE_MS, 460),
    (620, 460),
];

struct Clip {
    frames: Vec<Frame>,
    reference: String,
}

fn output(command: &mut Command) -> Vec<u8> {
    let output = command.output().expect("tar and FFmpeg are installed");
    assert!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

async fn clips(count: usize) -> Vec<Clip> {
    let cache = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("rehear");
    let store = ModelStore::in_dir(cache.join("assets"));
    let archive = store
        .fetch(&TEST_CLEAN)
        .await
        .expect("pinned LibriSpeech archive");
    let entries = String::from_utf8(output(Command::new("tar").arg("-tzf").arg(&archive)))
        .expect("LibriSpeech paths are UTF-8");
    let mut speakers = BTreeMap::<_, Vec<_>>::new();
    for path in entries.lines().filter(|path| path.ends_with(".flac")) {
        let speaker = path
            .split('/')
            .nth(2)
            .expect("LibriSpeech speaker directory");
        speakers.entry(speaker).or_default().push(path);
    }
    assert_eq!(speakers.len(), 40, "test-clean's forty speakers");
    let mut requested = BTreeSet::new();
    let mut selected = Vec::new();
    for mut takes in speakers.into_values().take(count) {
        takes.sort_unstable();
        let path = takes[takes.len() / 2];
        let (directory, file) = path.rsplit_once('/').expect("chapter directory");
        let (chapter, _) = file.rsplit_once('-').expect("chapter and utterance IDs");
        let transcript = format!("{directory}/{chapter}.trans.txt");
        requested.insert(path.to_owned());
        requested.insert(transcript.clone());
        selected.push((path, transcript));
    }
    let corpus = cache.join("corpus");
    std::fs::create_dir_all(&corpus).expect("target scratch directory");
    output(
        Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(&corpus)
            .arg("--")
            .args(requested),
    );
    selected
        .into_iter()
        .map(|(path, transcript)| {
            let id = Path::new(path)
                .file_stem()
                .and_then(|id| id.to_str())
                .expect("utterance ID");
            let refs =
                std::fs::read_to_string(corpus.join(transcript)).expect("chapter transcript");
            let reference = refs
                .lines()
                .filter_map(|line| line.split_once(' '))
                .find_map(|(key, text)| (key == id).then_some(text))
                .expect("utterance has a reference")
                .to_owned();
            let pcm = output(
                Command::new("ffmpeg")
                    .args(["-nostdin", "-v", "error", "-i"])
                    .arg(corpus.join(path))
                    .args(["-f", "s16le", "-ac", "1", "-ar", "16000", "-"]),
            );
            let (pairs, remainder) = pcm.as_chunks::<2>();
            assert!(remainder.is_empty());
            let mut samples: Vec<_> = pairs
                .iter()
                .map(|bytes| i16::from_le_bytes(*bytes))
                .collect();
            samples.resize(samples.len().next_multiple_of(FRAME_SAMPLES), 0);
            let frames = samples.as_chunks::<FRAME_SAMPLES>().0.to_vec();
            assert!(!frames.is_empty(), "{id} has audio");
            Clip { frames, reference }
        })
        .collect()
}

fn model(var: &str, prefix: &str) -> Transducer {
    let folder = PathBuf::from(std::env::var(var).unwrap_or_else(|_| panic!("missing {var}")));
    let encoder = folder.join(format!("{prefix}.encoder.int8.onnx"));
    let path = |name| {
        if encoder.is_file() {
            folder.join(format!("{prefix}.{name}"))
        } else {
            folder.join(name)
        }
    };
    let model = Transducer::load(
        &TransducerFiles {
            encoder: path("encoder.int8.onnx"),
            decoder: path("decoder.int8.onnx"),
            joiner: path("joiner.int8.onnx"),
            tokens: path("tokens.txt"),
        },
        &WordList::default(),
    )
    .expect("the installed CPU model loads");
    assert!(matches!(model.device(), Device::Cpu(_)));
    model
}

fn streamed(model: &Transducer, frames: &[Frame]) -> (String, Option<TokenFrames>) {
    let mut stream = model.stream();
    let mut texts = Vec::new();
    let mut span: Option<TokenFrames> = None;
    let mut collect = |events: Vec<RecognizerEvent>| {
        for event in events {
            if let RecognizerEvent::Final(heard) = event
                && !heard.text().is_empty()
            {
                let current = heard.frames().expect("on-device text has a token span");
                span = span.map_or(Some(current), |prior| {
                    TokenFrames::new(
                        prior.first().min(current.first()),
                        prior.last().max(current.last()),
                    )
                });
                texts.push(heard.into_text());
            }
        }
    };
    for frame in frames {
        collect(stream.accept(frame).expect("the next frame is recognized"));
    }
    collect(stream.end_input().expect("end of input is recognized"));
    (texts.join(" "), span)
}

struct Voice {
    before: usize,
    after: usize,
    wordless: usize,
}

impl Voice {
    fn new(frames: &[Frame], tokens: Option<TokenFrames>) -> Self {
        let mut vad = VadDetector::new();
        let mut voice = Self {
            before: 0,
            after: 0,
            wordless: 0,
        };
        for (index, frame) in frames.iter().enumerate() {
            if vad.speech(frame, false) {
                match tokens {
                    Some(span) if index < span.first() => voice.before += FRAME_MS,
                    Some(span) if index > span.last() => voice.after += FRAME_MS,
                    Some(_) => {}
                    None => voice.wordless += FRAME_MS,
                }
            }
        }
        voice
    }

    fn triggers(&self, before: usize, after: usize) -> bool {
        self.before >= before || self.after >= after || self.wordless >= BASE_MS
    }
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split_whitespace()
        .map(|word| {
            word.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
        })
        .filter(|word| !word.is_empty())
        .collect()
}

fn errors(reference: &[String], guess: &str) -> usize {
    let mut row: Vec<usize> = (0..=reference.len()).collect();
    for (number, word) in words(guess).iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = number + 1;
        for (column, expected) in reference.iter().enumerate() {
            let above = row[column + 1];
            row[column + 1] =
                (diagonal + usize::from(word != expected)).min(1 + above.min(row[column]));
            diagonal = above;
        }
    }
    row[reference.len()]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Clean,
    Stall,
    Long,
}

struct ResultRow {
    case: Case,
    voice: Voice,
    words: usize,
    streamed_errors: usize,
    reheard: Option<(Option<usize>, Duration)>,
}

fn measure(model: &Transducer, clip: &Clip, case: Case) -> ResultRow {
    let available = if case == Case::Stall {
        clip.frames.len() * 3 / 5
    } else {
        clip.frames.len()
    };
    let (text, span) = streamed(model, &clip.frames[..available]);
    let voice = Voice::new(&clip.frames, span);
    let reference = words(&clip.reference);
    let reheard = voice.triggers(BASE_MS, BASE_MS).then(|| {
        let start = Instant::now();
        let text = rehear(model, &clip.frames).expect("the loaded model re-hears the capture");
        let elapsed = start.elapsed();
        (
            (!text.is_empty()).then(|| errors(&reference, &text)),
            elapsed,
        )
    });
    ResultRow {
        case,
        voice,
        words: reference.len(),
        streamed_errors: errors(&reference, &text),
        reheard,
    }
}

fn long_capture(clips: &[Clip], start: usize) -> Clip {
    let mut frames = Vec::new();
    let mut reference = Vec::new();
    for clip in clips.iter().cycle().skip(start) {
        frames.extend_from_slice(&clip.frames);
        reference.push(clip.reference.as_str());
        if frames.len() * FRAME_MS > 30_000 {
            break;
        }
        frames.extend([[0; FRAME_SAMPLES]; 2]);
    }
    Clip {
        frames,
        reference: reference.join(" "),
    }
}

fn rate(errors: usize, words: usize) -> f64 {
    let convert = |n| f64::from(u32::try_from(n).expect("small corpus"));
    100.0 * convert(errors) / convert(words)
}

fn report(name: &str, rows: &[ResultRow], before: usize, after: usize) {
    let mut clean = 0;
    let mut clean_total = 0;
    let mut clean_reasons = [0; 3];
    let mut recovered = [0; 2];
    let mut seeded_total = [0; 2];
    let mut bounded = 0;
    let mut times = Vec::new();
    let mut totals = [0; 3];
    for row in rows {
        let fires = row.voice.triggers(before, after);
        let mut chosen = row.streamed_errors;
        let seeded = match row.case {
            Case::Clean => {
                clean += usize::from(fires);
                clean_total += 1;
                clean_reasons[0] += usize::from(row.voice.before >= before);
                clean_reasons[1] += usize::from(row.voice.after >= after);
                clean_reasons[2] += usize::from(row.voice.wordless >= BASE_MS);
                None
            }
            Case::Stall => Some(0),
            Case::Long => Some(1),
        };
        if let Some(index) = seeded {
            seeded_total[index] += 1;
        }
        if fires {
            let (errors, elapsed) = row.reheard.expect("base threshold is the most sensitive");
            times.push(elapsed);
            if let Some(errors) = errors {
                if let Some(index) = seeded {
                    let improved = errors < row.streamed_errors;
                    recovered[index] += usize::from(improved);
                    bounded += usize::from(improved && elapsed <= LIMIT);
                }
                if elapsed <= LIMIT {
                    chosen = errors;
                }
            }
        }
        totals[0] += row.words;
        totals[1] += row.streamed_errors;
        totals[2] += chosen;
    }
    times.sort_unstable();
    let timing = times.last().map_or_else(
        || "n/a".to_owned(),
        |max| {
            format!(
                "{}/{}",
                times[(times.len() - 1) / 2].as_millis(),
                max.as_millis()
            )
        },
    );
    let [stall, long] = recovered;
    let [stall_total, long_total] = seeded_total;
    let recovered = stall + long;
    let seeded_total = stall_total + long_total;
    let go = if recovered * 2 >= seeded_total && clean * 20 <= clean_total {
        "go"
    } else {
        "no-go"
    };
    let [early, late, empty] = clean_reasons;
    println!(
        "| {name} | {before}/{after} | {clean}/{clean_total} ({early}/{late}/{empty}) | {recovered}/{seeded_total} ({stall}/{stall_total}, {long}/{long_total}) | {bounded}/{seeded_total} | {timing} | {:.2}% → {:.2}% | {go} |",
        rate(totals[1], totals[0]),
        rate(totals[2], totals[0])
    );
}

#[tokio::test]
#[ignore = "needs CPU models in THALVI_SPEECH_MODEL, THALVI_UNIFIED_MODEL and THALVI_TDT_MODEL, plus tar and FFmpeg"]
async fn rehearing_recovers_seeded_loss_without_rehearing_clean_captures() {
    let smoke = std::env::var_os("THALVI_REHEAR_SMOKE").is_some();
    let clips = clips(if smoke { 2 } else { 40 }).await;
    let seeded = if smoke { 1 } else { 10 };
    let mut results = Vec::new();
    for (name, var, prefix) in MODELS {
        let model = model(var, prefix);
        eprintln!(
            "Measuring {name} on {} clean clips, {seeded} stalls and {seeded} long captures",
            clips.len()
        );
        let mut rows: Vec<_> = clips
            .iter()
            .map(|clip| measure(&model, clip, Case::Clean))
            .collect();
        for index in (0..clips.len()).step_by(clips.len() / seeded).take(seeded) {
            rows.push(measure(&model, &clips[index], Case::Stall));
            rows.push(measure(&model, &long_capture(&clips, index), Case::Long));
        }
        results.push((name, rows));
    }
    println!(
        "| CPU model | Early/late ms | Clean fires (early/late/empty) | Seeded recovered (stall, long) | Recovered ≤3 s | Re-hear p50/max ms | Streamed → chosen WER | Gate |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|---|");
    for (name, rows) in &results {
        for (before, after) in THRESHOLDS {
            report(name, rows, before, after);
        }
    }
}
