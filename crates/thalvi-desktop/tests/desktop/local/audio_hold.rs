//! Audio holds on a real local recognizer.

use std::sync::atomic::Ordering;
use std::time::Duration;

use thalvi_desktop::audio::InputGate;
use thalvi_desktop::chosen::Preload;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeFrames, FakeWake};
use thalvi_desktop::engine::{AudioHoldOutcome, Engine, EngineState, Parts, WakeTrigger};
use thalvi_desktop::frame::FRAME_SAMPLES;
use thalvi_desktop::hold::{Action, HoldInput};
use thalvi_desktop::metrics::Recorder;
use thalvi_desktop::secondary::client::ProviderClient;

use super::{WAIT, fails_on_the_third_frame, gate, rig};

#[tokio::test(start_paused = true)]
async fn losing_the_preview_never_delays_release_or_loses_audio() {
    for stalled in [false, true] {
        let (worker, block) = gate();
        let rig = rig(
            &format!("preview-stalled-{stalled}"),
            fails_on_the_third_frame,
            Some(block),
            0,
        );
        rig.recognizer.load().await.unwrap();
        let gate = InputGate::default();
        let (mut frames, feed) = FakeFrames::new(&gate);
        let (key, hold) = HoldInput::new();
        let (mut engine, handle) = Engine::new(
            Parts {
                recognizer: rig.recognizer,
                wake: FakeWake::new().0,
                cues: FakeCuePlayer::new().0,
                gate,
                chat: None,
                http: ProviderClient::new().unwrap(),
                hold,
                notice: Box::new(|_| {}),
                status: Box::new(|_| {}),
            },
            &DesktopConfig::from_json_str("{}").unwrap(),
            Recorder::disabled(),
        );
        let mut state = handle.state();
        let mut level = handle.level();
        let record = async {
            let WakeTrigger::Audio(audio) = engine.listen(&mut frames).await.unwrap() else {
                panic!("expected an audio hold");
            };
            let AudioHoldOutcome::Released(clip) =
                engine.record_audio(&mut frames, audio, true).await
            else {
                panic!("expected the hold to be released");
            };
            clip
        };
        let speak = async {
            key.set_action(Action::Audio, true);
            state
                .wait_for(|s| matches!(s, EngineState::RecordingAudio { preview: Some(_) }))
                .await
                .unwrap();
            for n in 1..=42 {
                feed.send([n; FRAME_SAMPLES]);
                level.changed().await.unwrap();
                if n == 1 {
                    worker.model_started();
                }
                if n == 3 && !stalled {
                    worker.release();
                    rig.done.recv_timeout(WAIT).unwrap();
                }
                tokio::time::advance(Duration::from_millis(80)).await;
            }
            assert_eq!(
                *state.borrow(),
                EngineState::RecordingAudio { preview: None }
            );
            key.set_action(Action::Audio, false);
        };
        let (clip, ()) = tokio::time::timeout(WAIT, async { tokio::join!(biased; record, speak) })
            .await
            .unwrap();
        if stalled {
            worker.release();
            rig.done.recv_timeout(WAIT).unwrap();
        }
        assert_eq!(
            clip.samples(),
            (1..=42)
                .flat_map(|n| [n; FRAME_SAMPLES])
                .collect::<Vec<_>>()
        );
        assert_eq!(rig.ends.load(Ordering::SeqCst), 0);
        rig.recorder.finish().await;
    }
}
