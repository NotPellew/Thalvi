//! Tiny models on ONNX Runtime, loaded from a folder the way a user's own model is.

use super::*;
use crate::frame::FRAME_SAMPLES;
use crate::runtime::onnx_file::{FLOATS, INT32S, INT64S, constant, model, node, value_info};

const CHANNELS: i64 = 4;
const HIDDEN: i64 = 2;
const PIECES: [&str; 3] = ["\u{2581}one", "\u{2581}two", "\u{2581}three"];
const SCORES: usize = PIECES.len() + 1;

/// A tensor of a model that a node gives, declared as an output.
struct Given {
    node: Vec<u8>,
    info: Vec<u8>,
}

fn fixed(name: &str, dims: &[i64], values: &[f32]) -> Given {
    Given {
        node: constant(name, dims, values),
        info: value_info(name, FLOATS, dims),
    }
}

/// The input `from` handed back unchanged.
fn echoed(from: &str, name: &str, elements: i64, dims: &[i64]) -> Given {
    Given {
        node: node("Identity", &[from], name, &[]),
        info: value_info(name, elements, dims),
    }
}

/// A model that works out all of `given` and has the first `count` as its outputs.
fn giving(
    count: usize,
    given: Vec<Given>,
    inputs: &[Vec<u8>],
    metadata: &[(&str, usize)],
) -> Vec<u8> {
    let (nodes, infos): (Vec<_>, Vec<_>) = given
        .into_iter()
        .map(|given| (given.node, given.info))
        .unzip();
    model(&nodes, inputs, &infos[..count], metadata)
}

/// What a model gives; [`Self::fitting`] is one that works.
struct Outputs {
    kind: EncoderKind,
    encoder: usize,
    decoder: usize,
    joiner: usize,
    channels: i64,
    scores: usize,
}

impl Outputs {
    fn fitting(kind: EncoderKind) -> Self {
        let (encoder, scores) = match kind {
            EncoderKind::CacheAware => (5, SCORES),
            EncoderKind::Buffered => (2, SCORES),
            EncoderKind::Tdt => (2, SCORES + DURATIONS),
        };
        Self {
            kind,
            encoder,
            decoder: 4,
            joiner: 1,
            channels: CHANNELS,
            scores,
        }
    }

    fn encoder(&self) -> Vec<u8> {
        let mel = i64::try_from(MEL_BINS).unwrap();
        let audio = |name, window| value_info(name, FLOATS, &[1, mel, window]);
        let count = |name| value_info(name, INT64S, &[1]);
        let (cache, time) = ([1, 1, 1, CHANNELS], [1, 1, 1, 1]);
        let inputs = match self.kind {
            EncoderKind::CacheAware => vec![
                audio("audio_signal", 24),
                count("length"),
                value_info("cache", FLOATS, &cache),
                value_info("time", FLOATS, &time),
                count("cached"),
            ],
            EncoderKind::Buffered => {
                vec![
                    audio("features", 24),
                    count("length"),
                    count("prompt_index"),
                ]
            }
            EncoderKind::Tdt => vec![audio("audio_signal", -1), count("length")],
        };
        let values = vec![0.0; usize::try_from(self.channels * 3).unwrap()];
        let mut given = vec![
            fixed("encoded", &[1, self.channels, 3], &values),
            echoed("length", "encoded_length", INT64S, &[1]),
        ];
        if self.kind == EncoderKind::CacheAware {
            given.push(echoed("cache", "cache_next", FLOATS, &cache));
            given.push(echoed("time", "time_next", FLOATS, &time));
            given.push(echoed("cached", "cached_next", INT64S, &[1]));
        }
        let metadata = [
            ("feat_dim", MEL_BINS),
            ("subsampling_factor", 8),
            ("pred_hidden", 2),
            ("pred_rnn_layers", 1),
            ("vocab_size", PIECES.len()),
            ("window_size", 24),
            ("chunk_shift", 8),
            ("right_context", 8),
            ("prompt_auto", 0),
            ("cache_last_channel_dim1", 1),
            ("cache_last_channel_dim2", 1),
            ("cache_last_channel_dim3", 4),
            ("cache_last_time_dim1", 1),
            ("cache_last_time_dim2", 1),
            ("cache_last_time_dim3", 1),
        ];
        giving(self.encoder, given, &inputs, &metadata)
    }

    fn decoder(&self) -> Vec<u8> {
        let state = [1, 1, HIDDEN];
        let inputs = [
            value_info("token", INT32S, &[1, 1]),
            value_info("length", INT32S, &[1]),
            value_info("first", FLOATS, &state),
            value_info("second", FLOATS, &state),
        ];
        let given = vec![
            fixed("predicted", &[1, HIDDEN, 1], &[0.0; 2]),
            echoed("length", "predicted_length", INT32S, &[1]),
            echoed("first", "first_next", FLOATS, &state),
            echoed("second", "second_next", FLOATS, &state),
        ];
        giving(self.decoder, given, &inputs, &[])
    }

    /// The joiner's scores favour the first piece at every frame; the word list lifts the third above it.
    fn joiner(&self) -> Vec<u8> {
        let mut scores = vec![0.0; self.scores];
        scores[0] = 1.0;
        let dims = [1, 1, 1, i64::try_from(self.scores).unwrap()];
        let inputs = [
            value_info("encoded", FLOATS, &[1, CHANNELS, 1]),
            value_info("predicted", FLOATS, &[1, HIDDEN, 1]),
        ];
        let given = vec![fixed("scores", &dims, &scores)];
        giving(self.joiner, given, &inputs, &[])
    }

    /// Loads the model from a folder and has it hear a second of a voice-like buzz.
    fn hear(&self, dir: &Path) -> Result<Vec<RecognizerEvent>, String> {
        let files = TransducerFiles::in_folder(dir);
        std::fs::write(&files.encoder, self.encoder()).unwrap();
        std::fs::write(&files.decoder, self.decoder()).unwrap();
        std::fs::write(&files.joiner, self.joiner()).unwrap();
        std::fs::write(&files.tokens, [&PIECES[..], &["<blk>"]].concat().join("\n")).unwrap();
        let phrases = WordList::new(vec!["three".to_owned()]).unwrap();
        let model = Transducer::load(&files, &phrases).map_err(|error| error.to_string())?;
        let mut stream = model.stream();
        let mut events = Vec::new();
        for at in 0..13 {
            let frame = std::array::from_fn(|n| {
                i16::try_from((at * FRAME_SAMPLES + n) % 133 * 100).unwrap()
            });
            events.extend(stream.accept(&frame).map_err(|error| error.to_string())?);
        }
        Ok(events)
    }
}

#[test]
fn a_model_that_gives_too_little_or_the_wrong_sizes_is_refused_or_fails_the_recognition() {
    use EncoderKind::{Buffered, CacheAware, Tdt};
    let dir = std::env::temp_dir().join(format!("thalvi-loaded-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    for kind in [CacheAware, Buffered, Tdt] {
        let name = format!("{kind:?}");
        let events = Outputs::fitting(kind).hear(&dir).unwrap();
        assert!(
            events.iter().any(
                |event| matches!(event, RecognizerEvent::Partial(text) if text.starts_with("three"))
            ),
            "{name}: {events:?}"
        );
    }

    let refused = |file: &str| {
        format!(
            "The speech model {} cannot be used here: it is not a streaming NeMo transducer",
            dir.join(file).display()
        )
    };
    let failed = || "Local speech recognition failed. Nothing was delivered.".to_owned();
    let encoder = |kind, encoder| Outputs {
        encoder,
        ..Outputs::fitting(kind)
    };
    let channels = |channels| Outputs {
        channels,
        ..Outputs::fitting(CacheAware)
    };
    let scores = |kind, scores| Outputs {
        scores,
        ..Outputs::fitting(kind)
    };
    let decoder = Outputs {
        decoder: 3,
        ..Outputs::fitting(CacheAware)
    };
    let joiner = Outputs {
        joiner: 0,
        ..Outputs::fitting(CacheAware)
    };
    for (name, outputs, message) in [
        (
            "no cache length",
            encoder(CacheAware, 4),
            refused("encoder.int8.onnx"),
        ),
        (
            "no buffered length",
            encoder(Buffered, 1),
            refused("encoder.int8.onnx"),
        ),
        (
            "no TDT length",
            encoder(Tdt, 1),
            refused("encoder.int8.onnx"),
        ),
        ("no second state", decoder, refused("decoder.int8.onnx")),
        ("no scores", joiner, refused("joiner.int8.onnx")),
        ("a channel short", channels(CHANNELS - 1), failed()),
        ("a channel over", channels(CHANNELS + 1), failed()),
        ("too few scores", scores(CacheAware, SCORES - 2), failed()),
        ("a score over", scores(CacheAware, SCORES + 1), failed()),
        (
            "too few buffered scores",
            scores(Buffered, SCORES - 2),
            failed(),
        ),
    ] {
        assert_eq!(outputs.hear(&dir), Err(message), "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
