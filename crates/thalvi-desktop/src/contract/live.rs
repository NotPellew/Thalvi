//! The contract's release row read against the real on-device models, which a scripted run cannot vouch for.

use std::path::PathBuf;
use std::time::Instant;

use crate::device::{Fallback, Step};
use crate::engine::FINISH_LIMIT;
use crate::frame::FRAME_SAMPLES;
use crate::local::{LocalRecognizer, ModelSource};
use crate::metrics::Recorder;
use crate::phrases::WordList;
use crate::recognizer::{Recognizer, RecognizerError, RecognizerEvent, RecognizerSession};
use crate::transducer::{Transducer, TransducerFiles};

/// The installed model files under their store names, opened on the CPU and never written.
struct Installed(TransducerFiles);

impl ModelSource for Installed {
    type Model = Transducer;

    async fn load(
        &self,
        _step: impl Fn(Step) + Send + Sync,
    ) -> Result<Transducer, RecognizerError> {
        let files = self.0.clone();
        tokio::task::spawn_blocking(move || {
            Transducer::load_cpu(&files, &WordList::default(), Fallback::CpuModel)
        })
        .await
        .map_err(|_| RecognizerError::said("The model load stopped."))?
        .map_err(|error| RecognizerError::said(error.to_string()))
    }
}

fn files(name: &str) -> TransducerFiles {
    let dir =
        PathBuf::from(std::env::var("HOME").expect("HOME")).join(".local/share/thalvi/models");
    let file = |part: &str| dir.join(format!("{name}.{part}"));
    TransducerFiles {
        encoder: file("encoder.int8.onnx"),
        decoder: file("decoder.int8.onnx"),
        joiner: file("joiner.int8.onnx"),
        tokens: file("tokens.txt"),
    }
}

#[tokio::test]
#[ignore = "reads the installed Nemotron Streaming and Parakeet files under ~/.local/share/thalvi/models, on the CPU"]
async fn a_release_over_silence_ends_without_a_final_on_the_real_models() {
    for name in ["nemotron_160ms", "parakeet_tdt_v3"] {
        let recognizer = LocalRecognizer::new(
            Installed(files(name)),
            name,
            name,
            Recorder::disabled().metrics(),
        );
        let mut session = recognizer.connect().await.expect("the model loads");
        for _ in 0..25 {
            session
                .send_frame(&[0; FRAME_SAMPLES])
                .await
                .expect("a frame is taken");
        }
        session.hold_released();
        assert!(!session.needs_release_silence(), "{name}");
        session.input_ended();
        let released = Instant::now();
        let mut events = Vec::new();
        loop {
            let event =
                tokio::time::timeout(std::time::Duration::from_secs(30), session.next_event())
                    .await
                    .unwrap_or_else(|_| panic!("{name}: no Ended within 30 s, after {events:?}"))
                    .unwrap_or_else(|error| panic!("{name}: {error}"));
            let ended = event == RecognizerEvent::Ended;
            events.push(event);
            if ended {
                break;
            }
        }
        let took = released.elapsed();
        println!(
            "{name}: Ended {took:?} after the release (the engine waits {FINISH_LIMIT:?} on a session that is behind), events {events:?}, behind {}",
            session.behind()
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, RecognizerEvent::Final(_))),
            "{name}: a Final over silence: {events:?}"
        );
        assert!(!session.behind(), "{name}: behind after Ended");
        assert!(
            took <= FINISH_LIMIT,
            "{name}: Ended came {took:?} after the release, bound {FINISH_LIMIT:?}"
        );
        session.close().await;
    }
}
