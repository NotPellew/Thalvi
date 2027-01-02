//! Tiny models on ONNX Runtime, loaded from a folder the way a user's own model is.

use super::*;
use crate::frame::FRAME_SAMPLES;
use crate::wake::tests::{
    FLOATS, attribute_ints, bytes_field, graph_onnx, node, str_field, value_info,
};

/// ONNX's numbers for the other element types the models take and give.
const INT32S: i64 = 6;
const INT64S: i64 = 7;
const CHANNELS: i64 = 8;
const PIECES: usize = 3;

type Input<'a> = (&'a str, i64, &'a [i64]);

/// A model whose outputs are each the start of an input, cut to the sizes given; it declares only
/// the first `count` of them.
fn cutting(
    inputs: &[Input<'_>],
    outputs: &[(usize, &[i64])],
    count: usize,
    metadata: &[(&str, usize)],
) -> Vec<u8> {
    let mut graph = Vec::new();
    str_field(2, "cutting", &mut graph);
    for (name, elements, dims) in inputs {
        bytes_field(11, &value_info(name, *elements, dims), &mut graph);
    }
    for (n, (from, dims)) in outputs.iter().enumerate() {
        let (input, elements, _) = inputs[*from];
        let name = format!("output_{n}");
        let cut = [
            attribute_ints("starts", &vec![0; dims.len()]),
            attribute_ints("ends", dims),
        ];
        bytes_field(1, &node("Slice", input, &name, &cut), &mut graph);
        if n < count {
            bytes_field(12, &value_info(&name, elements, dims), &mut graph);
        }
    }
    let mut model = graph_onnx(&graph);
    for (key, value) in metadata {
        let mut entry = Vec::new();
        str_field(1, key, &mut entry);
        str_field(2, &value.to_string(), &mut entry);
        bytes_field(14, &entry, &mut model);
    }
    model
}

/// Loads a model of `kind` from `dir`, its files declaring `counts` outputs, and has it hear a second.
fn hear(
    dir: &Path,
    kind: &EncoderKind,
    counts: [usize; 3],
    channels: i64,
    scores: i64,
) -> Result<(), String> {
    let (cache, state) = ([1, 1, 1, CHANNELS], [1, 1, 2]);
    let audio = [1, i64::try_from(MEL_BINS).unwrap(), 24];
    let frames = [1, channels, 3];
    let mut inputs: Vec<Input<'_>> = vec![("features", FLOATS, &audio), ("length", INT64S, &[1])];
    let mut outputs: Vec<(usize, &[i64])> = vec![(0, &frames), (1, &[1])];
    if *kind == EncoderKind::CacheAware {
        inputs.push(("channel", FLOATS, &cache));
        inputs.push(("time", FLOATS, &[1, 1, 1, 1]));
        inputs.push(("cached", INT64S, &[1]));
        outputs.extend([(2, &cache[..]), (3, &[1, 1, 1, 1]), (4, &[1])]);
    } else {
        inputs.push(("prompt_index", INT64S, &[1]));
    }
    let metadata = [
        ("feat_dim", MEL_BINS),
        ("subsampling_factor", 8),
        ("pred_hidden", 2),
        ("pred_rnn_layers", 1),
        ("vocab_size", PIECES),
        ("window_size", 24),
        ("chunk_shift", 8),
        ("right_context", 8),
        ("prompt_auto", 0),
        ("cache_last_channel_dim1", 1),
        ("cache_last_channel_dim2", 1),
        ("cache_last_channel_dim3", 8),
        ("cache_last_time_dim1", 1),
        ("cache_last_time_dim2", 1),
        ("cache_last_time_dim3", 1),
    ];
    let encoder = cutting(&inputs, &outputs, counts[0], &metadata);
    let decoder = cutting(
        &[
            ("token", INT32S, &[1, 1]),
            ("length", INT32S, &[1]),
            ("first", FLOATS, &state),
            ("second", FLOATS, &state),
        ],
        &[(2, &state), (1, &[1]), (2, &state), (3, &state)],
        counts[1],
        &[],
    );
    let joiner = cutting(
        &[
            ("encoded", FLOATS, &[1, CHANNELS, 1]),
            ("predicted", FLOATS, &[1, 2, 1]),
        ],
        &[(0, &[1, scores, 1])],
        counts[2],
        &[],
    );
    let files = TransducerFiles::in_folder(dir);
    std::fs::write(&files.encoder, encoder).unwrap();
    std::fs::write(&files.decoder, decoder).unwrap();
    std::fs::write(&files.joiner, joiner).unwrap();
    std::fs::write(&files.tokens, "one\ntwo\nthree\n<blk>").unwrap();
    let model = Transducer::load(&files, &WordList::default()).map_err(|e| e.to_string())?;
    let mut stream = model.stream();
    let buzz =
        std::array::from_fn::<_, FRAME_SAMPLES, _>(|n| i16::try_from(n % 133 * 100).unwrap());
    for _ in 0..13 {
        stream.accept(&[buzz]).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[test]
fn a_model_that_gives_too_little_or_the_wrong_sizes_is_refused_or_fails_the_recognition() {
    use EncoderKind::{Buffered, CacheAware};
    let dir = std::env::temp_dir().join(format!("thalvi-loaded-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let refused = |file: &str| {
        let file = dir.join(format!("{file}.int8.onnx"));
        Err(unsupported(&file, &"it is not a streaming NeMo transducer").to_string())
    };
    let failed = || Err("Local speech recognition failed. Nothing was delivered.".to_owned());
    for (kind, counts, channels, scores, heard) in [
        (CacheAware, [5, 4, 1], 8, 4, Ok(())),
        (CacheAware, [4, 4, 1], 8, 4, refused("encoder")),
        (CacheAware, [5, 3, 1], 8, 4, refused("decoder")),
        (CacheAware, [5, 4, 0], 8, 4, refused("joiner")),
        (CacheAware, [5, 4, 1], 7, 4, failed()),
        (CacheAware, [5, 4, 1], 9, 4, failed()),
        (CacheAware, [5, 4, 1], 8, 2, failed()),
        (CacheAware, [5, 4, 1], 8, 5, failed()),
        (Buffered, [2, 4, 1], 8, 4, Ok(())),
        (Buffered, [1, 4, 1], 8, 4, refused("encoder")),
        (Buffered, [2, 4, 1], 8, 2, failed()),
    ] {
        assert_eq!(
            hear(&dir, &kind, counts, channels, scores),
            heard,
            "{kind:?}: {counts:?} outputs, {channels} channels, {scores} scores"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
