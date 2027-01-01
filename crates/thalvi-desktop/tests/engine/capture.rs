//! The microphone level, the audio a buffered capture uploads, waiting for a model and the wake cue.

use thalvi_desktop::audio::AudioError;
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::cues::Cue;
use thalvi_desktop::device::{Download, Export, Step};
use thalvi_desktop::engine::fakes::CueLog;
use thalvi_desktop::engine::{CaptureError, CaptureOutcome, EngineState, ListenError, WakeTrigger};
use thalvi_desktop::frame::{FRAME_SAMPLES, Frame};
use thalvi_desktop::metrics::Recorder;
use thalvi_desktop::models::CatalogSpeech;
use thalvi_desktop::recognizer::{FakeCall, RecognizerError, SpeechSource};
use tokio::sync::oneshot;
use tokio::task::LocalSet;

use super::*;

/// Low-level room noise that fools a voice detector already hearing a spoken capture.
fn low_noise(state: &mut u32) -> Frame {
    std::array::from_fn(|_| {
        *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        i16::try_from((i32::try_from((*state >> 16) % 2001).unwrap() - 1000) * 60 / 100).unwrap()
    })
}

#[tokio::test(start_paused = true)]
async fn the_microphone_level_follows_the_capture_frames_and_is_zero_outside_it() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let level = rig.handle.level();
            let task = capture_task(engine, frames);
            rig.open().await;
            assert_eq!(*level.borrow(), 0.0, "nothing is loud before a frame");

            // -30 dBFS sits 60% of the way from -60 dBFS to -10 dBFS.
            rig.feed.send([1036; FRAME_SAMPLES]);
            settle().await;
            assert!((*level.borrow() - 0.6).abs() < 0.01, "{}", *level.borrow());
            rig.feed.send([i16::MAX; FRAME_SAMPLES]);
            settle().await;
            assert_eq!(*level.borrow(), 1.0);
            rig.feed.send(quiet(1));
            settle().await;
            assert_eq!(*level.borrow(), 0.0);

            rig.feed.send([i16::MAX; FRAME_SAMPLES]);
            settle().await;
            rig.finals("never mind").await;
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled { dictated: None }
            );
            assert_eq!(*level.borrow(), 0.0, "the level ends with the capture");
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_capture_keeps_the_servers_cut_short_mark_until_the_caller_takes_it() {
    struct Final {
        marked: bool,
        text: &'static str,
    }
    struct Case {
        name: &'static str,
        finals: &'static [Final],
        delivered: &'static str,
        marked: bool,
    }
    let cases = [
        Case {
            name: "unflagged",
            finals: &[Final {
                marked: false,
                text: "live words",
            }],
            delivered: "live words",
            marked: false,
        },
        Case {
            name: "flagged",
            finals: &[Final {
                marked: true,
                text: "live words",
            }],
            delivered: "live words",
            marked: true,
        },
        Case {
            name: "flagged then unflagged",
            finals: &[
                Final {
                    marked: true,
                    text: "first phrase",
                },
                Final {
                    marked: false,
                    text: "live words",
                },
            ],
            delivered: "first phrase live words",
            marked: true,
        },
        Case {
            name: "unflagged then flagged",
            finals: &[
                Final {
                    marked: false,
                    text: "first phrase",
                },
                Final {
                    marked: true,
                    text: "live words",
                },
            ],
            delivered: "first phrase live words",
            marked: true,
        },
    ];
    LocalSet::new()
        .run_until(async {
            for Case {
                name,
                finals,
                delivered,
                marked: expected,
            } in cases
            {
                let (mut rig, mut engine, mut frames) = Rig::new("{}");
                let task = tokio::task::spawn_local(async move {
                    assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                    let Captured::Finishing(step) = engine.capture(&mut frames, None).await else {
                        panic!("a paste is finished outside the capture");
                    };
                    let Settled { outcome, .. } =
                        step.finish(frames.locked(), || engine.end_capture()).await;
                    let marked = engine.take_length_stop();
                    let again = engine.take_length_stop();
                    engine.finish().await;
                    (outcome, marked, again)
                });
                rig.hold().await;
                rig.release(320).await;
                for (index, final_) in finals.iter().enumerate() {
                    rig.server.length_stop(final_.marked);
                    rig.server.behind(index + 1 < finals.len());
                    rig.finals(final_.text).await;
                }
                let (outcome, marked, again) = finished(task).await;
                assert_eq!(outcome, accepted(CaptureRoute::Paste, delivered), "{name}");
                assert_eq!(marked, expected, "{name}");
                assert!(!again, "{name}: the mark is taken once");
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_buffered_wake_capture_uploads_only_after_enough_voice() {
    // Three 80 ms voiced frames are the 240 ms a whole-clip call needs; quiet speech needs
    // longer for the normal detector to count three frames.
    // (case, frame kind, milliseconds of that kind, whether the whole capture is uploaded)
    let cases: [(&str, Kind, u64, bool); 5] = [
        ("silence", Kind::Quiet, 400, false),
        ("room hiss", Kind::Hiss, 400, false),
        ("three voiced frames", Kind::Voice, 400, true),
        ("a quiet word at -40 dBFS", Kind::QuietWord, 560, true),
        (
            "a quiet passage at -40 dBFS",
            Kind::QuietPassage,
            1_200,
            true,
        ),
    ];
    LocalSet::new()
        .run_until(async {
            for (case, kind, voice_ms, uploads) in cases {
                let config = r#"{"ending_pause":{"paste":1.0}}"#;
                let (mut rig, engine, frames) = Rig::new(config);
                rig.server.buffer_audio();
                let task = capture_task(engine, frames);
                rig.open().await;

                if uploads {
                    rig.feed_until(voice_ms, kind).await;
                    rig.feed_until(voice_ms + 400, Kind::Silence).await;
                    assert!(
                        !rig.server.calls().contains(&FakeCall::FinishAudio),
                        "{case}: no upload inside the 1 s ending pause"
                    );
                    rig.feed_until(voice_ms + 1_200, Kind::Silence).await;
                } else {
                    rig.feed_until(1_600, kind).await;
                    assert!(
                        rig.sent().is_empty(),
                        "{case}: no frames reach the recognizer"
                    );
                    assert!(
                        !rig.server.calls().contains(&FakeCall::FinishAudio),
                        "{case}: no upload"
                    );
                    assert_eq!(
                        finished(task).await,
                        failed(CaptureError::NothingHeard),
                        "{case}"
                    );
                    continue;
                }

                assert_eq!(
                    rig.state(),
                    EngineState::TranscribingLive {
                        route: CaptureRoute::Paste
                    },
                    "{case}"
                );
                assert_eq!(
                    rig.server
                        .calls()
                        .iter()
                        .filter(|call| matches!(call, FakeCall::FinishAudio))
                        .count(),
                    1,
                    "{case}"
                );
                rig.at(8_000).await;
                assert_eq!(
                    rig.state(),
                    EngineState::TranscribingLive {
                        route: CaptureRoute::Paste
                    },
                    "{case}: a buffered upload does not use the microphone watchdog"
                );
                assert!(
                    !task.is_finished(),
                    "{case}: the pending upload can still answer"
                );
                rig.feed_until(9_000, Kind::Silence).await;
                let calls = rig.server.calls();
                let end = calls
                    .iter()
                    .position(|call| matches!(call, FakeCall::FinishAudio))
                    .unwrap();
                assert!(
                    calls[end..]
                        .iter()
                        .all(|call| !matches!(call, FakeCall::Frame(_))),
                    "{case}: no frame follows the end of the audio"
                );
                rig.finals("voice after a pause").await;
                assert_eq!(
                    finished(task).await,
                    accepted(CaptureRoute::Paste, "voice after a pause"),
                    "{case}"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_long_silent_hold_keeps_only_the_last_two_seconds_before_voice() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            rig.server.buffer_audio();
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.feed_until(3_360, Kind::Quiet).await;
            rig.feed_until(3_600, Kind::Voice).await;
            let sent = tags(&rig.sent());
            assert_eq!(
                sent.len(),
                28,
                "the last 25 silent frames and all three voice frames"
            );
            assert_eq!(sent[0], 18, "only the last 2 s of the silent lead is kept");
            rig.release(3_680).await;
            rig.finals("words after a long silence").await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "words after a long silence")
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_buffered_capture_sends_every_voiced_frame_once_three_are_buffered() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            rig.server.buffer_audio();
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.feed_until(480, Kind::Voice).await;
            assert_eq!(
                rig.sent(),
                vec![voiced(3), voiced(4), voiced(5), voiced(6)],
                "the three buffered frames flush, and the fourth is sent, not held back"
            );
            rig.release(560).await;
            rig.finals("words").await;
            assert_eq!(finished(task).await, accepted(CaptureRoute::Paste, "words"));
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_released_hold_reports_a_streaming_release_only_to_a_streaming_recognizer() {
    LocalSet::new()
        .run_until(async {
            for (buffered, expected) in [(false, 1), (true, 0)] {
                let (mut rig, engine, frames) = Rig::new("{}");
                if buffered {
                    rig.server.buffer_audio();
                }
                let task = hold_task(engine, frames);
                rig.hold().await;
                rig.feed_until(1000, Kind::Voice).await;
                rig.release(1200).await;
                rig.finals("words after the release").await;
                assert_eq!(
                    finished(task).await,
                    accepted(CaptureRoute::Paste, "words after the release"),
                    "buffered={buffered}"
                );
                assert_eq!(
                    rig.status_log.releases.get(),
                    expected,
                    "buffered={buffered}: only a streaming release is reported"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_second_capture_does_not_inherit_the_voice_gate_state() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, mut engine, mut frames) = Rig::new("{}");
            rig.server.buffer_audio();
            let (first_tx, first_rx) = oneshot::channel();
            let task = tokio::task::spawn_local(async move {
                assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                let first = capture(&mut engine, &mut frames, None).await;
                first_tx.send(first).unwrap();
                assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                let second = capture(&mut engine, &mut frames, None).await;
                engine.finish().await;
                second
            });

            rig.hold().await;
            rig.feed_until(560, Kind::Voice).await;
            rig.release(640).await;
            let uploads = rig
                .server
                .calls()
                .iter()
                .filter(|call| matches!(call, FakeCall::FinishAudio))
                .count();
            assert_eq!(uploads, 1, "the spoken hold uploads");
            rig.finals("Thank you.").await;
            assert_eq!(
                tokio::time::timeout(ms(5_000), first_rx)
                    .await
                    .unwrap()
                    .unwrap(),
                accepted(CaptureRoute::Paste, "Thank you."),
                "the spoken hold is pasted"
            );

            rig.at(rig.now() + 800).await;
            rig.server.connect_again();
            rig.press().await;
            rig.server.ready();
            settle().await;
            rig.at(rig.now() + 230).await;
            let before = rig.sent().len();
            let mut state = 12_345;
            for _ in 0..20 {
                rig.at(rig.now() + FRAME_MS).await;
                rig.feed.send(low_noise(&mut state));
                settle().await;
            }
            rig.release(rig.now() + FRAME_MS).await;
            assert_eq!(
                rig.sent().len(),
                before,
                "the noise-only hold sends no frames after a spoken one"
            );
            assert_eq!(
                rig.server
                    .calls()
                    .iter()
                    .filter(|call| matches!(call, FakeCall::FinishAudio))
                    .count(),
                1,
                "the noise-only hold makes no second upload"
            );
            assert_eq!(
                finished(task).await,
                failed(CaptureError::NothingHeard),
                "a fresh gate ignores noise that followed speech"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_buffered_hold_reports_a_microphone_stall_before_release() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            rig.server.buffer_audio();
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.feed_until(1000, Kind::Voice).await;
            rig.at(3960).await;
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Failed {
                    error: CaptureError::MicStopped,
                    recoverable_text: None,
                },
                "a buffered upload starts only after release and cannot disable the live microphone watchdog"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_microphone_level_follows_wake_listening_and_resets_when_it_stops() {
    LocalSet::new()
        .run_until(async {
            let (rig, mut engine, mut frames) = Rig::new("{}");
            let level = rig.handle.level();
            let task = tokio::task::spawn_local(async move { engine.listen(&mut frames).await });
            rig.feed.send([i16::MAX; FRAME_SAMPLES]);
            settle().await;
            assert_eq!(*level.borrow(), 1.0, "listening frames move the level");
            rig.feed.send(quiet(1));
            settle().await;
            assert_eq!(*level.borrow(), 0.0);
            rig.feed.send([1036; FRAME_SAMPLES]);
            settle().await;
            assert!((*level.borrow() - 0.6).abs() < 0.01, "{}", *level.borrow());
            rig.feed.fail(AudioError::DeviceLost);
            let error = finished(task).await.unwrap_err();
            assert!(matches!(error, ListenError::Audio(AudioError::DeviceLost)));
            assert_eq!(
                *level.borrow(),
                0.0,
                "the level resets when the microphone stops"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_wake_cue_and_the_connection_overlap_and_only_audio_after_both_is_sent() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.wake_word().await;
            assert!(!rig.gate.is_enabled(), "the gate closes at the wake word");
            assert_eq!(rig.state(), EngineState::StartingCapture);
            rig.feed.send(quiet(100));

            rig.at(229).await;
            assert!(
                !rig.gate.is_enabled(),
                "the gate stays closed during the cue"
            );
            rig.at(230).await;
            assert!(rig.gate.is_enabled(), "the gate opens when the cue ends");

            rig.at(310).await;
            rig.feed.send(quiet(31));
            rig.at(390).await;
            rig.feed.send(quiet(39));
            rig.at(600).await;
            assert_eq!(
                rig.sent().len(),
                0,
                "nothing is sent before the recognizer is ready"
            );
            assert_eq!(rig.state(), EngineState::StartingCapture);
            rig.server.ready();
            settle().await;
            assert_eq!(tags(&rig.sent()), tags(&[quiet(31), quiet(39)]));
            assert_eq!(
                rig.state(),
                EngineState::Capturing {
                    committed: String::new(),
                    partial: None,
                    notice: None,
                }
            );

            rig.at(800).await;
            rig.finals("never mind").await;
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled { dictated: None }
            );
            assert_eq!(
                rig.cue_log(),
                [
                    (0, CueLog::Started(Cue::Wake)),
                    (230, CueLog::Finished(Cue::Wake)),
                    (800, CueLog::Started(Cue::Cancelled)),
                    (900, CueLog::Finished(Cue::Cancelled)),
                ]
            );
            assert_eq!(
                rig.server.calls(),
                [
                    FakeCall::Frame(Box::new(quiet(31))),
                    FakeCall::Frame(Box::new(quiet(39))),
                    FakeCall::Cancel
                ]
            );
            assert!(rig.gate.is_enabled());
            assert_eq!(rig.state(), EngineState::Listening);
        })
        .await;
}

const LOAD_FAILED: &str = "Could not load the speech model.";

#[tokio::test(start_paused = true)]
async fn a_dictation_waits_for_a_model_read_from_disk_and_sends_what_was_said_meanwhile() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::loading("{}", Recorder::disabled());
            let task = capture_task(engine, frames);
            rig.wake_word().await;
            rig.at(230).await;
            assert_eq!(rig.state(), EngineState::LoadingModel);
            rig.feed_until(20_000, Kind::Quiet).await;
            assert!(
                !task.is_finished(),
                "no fixed limit while the model is read"
            );
            assert_eq!(rig.state(), EngineState::LoadingModel);
            assert_eq!(rig.sent().len(), 0);

            rig.server.ready();
            settle().await;
            let said: Vec<Frame> = (3..=250).map(quiet).collect();
            assert_eq!(tags(&rig.sent()), tags(&said));
            assert_eq!(
                rig.state(),
                EngineState::Capturing {
                    committed: String::new(),
                    partial: None,
                    notice: None,
                }
            );
            rig.finals("Hello paste that").await;
            rig.feed_until(21_500, Kind::Quiet).await;
            assert_eq!(finished(task).await, accepted(CaptureRoute::Paste, "Hello"));
        })
        .await;
}

fn speech_download(export: Export) -> Download {
    let model = CatalogSpeech::Unified160ms;
    Download {
        export,
        size: match export {
            Export::Gpu => model.gpu_assets().expect("unified gpu files").size(),
            Export::Cpu => model.assets().size(),
        },
    }
}

#[tokio::test(start_paused = true)]
async fn a_dictation_that_cannot_wait_for_the_model_ends_when_it_does_and_says_why() {
    #[derive(Clone, Copy)]
    enum Happens {
        /// The load is already at this step when the wake word comes.
        DownloadingAtWake(Step),
        /// The load reads from disk for 12 s, then this happens.
        Download(Step),
        LoadFails,
        Cancel,
    }
    let downloading = |percent| CaptureError::ModelDownloading {
        speech: SpeechSource::on_device("On this computer", "nemotron_160ms".to_owned()),
        percent,
    };
    // What happens, how the dictation ends, and when the error cue plays.
    let cases = [
        (
            Happens::DownloadingAtWake(Step::Fetching(speech_download(Export::Gpu))),
            failed(downloading(0)),
            Some(0),
        ),
        (
            Happens::DownloadingAtWake(Step::Downloading(speech_download(Export::Cpu), 45)),
            failed(downloading(45)),
            Some(0),
        ),
        (
            Happens::Download(Step::Downloading(speech_download(Export::Gpu), 7)),
            failed(downloading(7)),
            Some(12_000),
        ),
        (
            Happens::LoadFails,
            failed(CaptureError::Recognizer(RecognizerError::said(LOAD_FAILED))),
            Some(12_000),
        ),
        (
            Happens::Cancel,
            CaptureOutcome::Cancelled { dictated: None },
            None,
        ),
    ];
    LocalSet::new()
        .run_until(async {
            for (case, (happens, expected, error_cue)) in cases.into_iter().enumerate() {
                let label = format!("case {case}");
                let dir = record_dir(&format!("loading-{case}"));
                let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
                let (mut rig, engine, frames) = Rig::loading("{}", recorder);
                let task = capture_task(engine, frames);
                if let Happens::DownloadingAtWake(step) = happens {
                    rig.server.step(step);
                }
                rig.wake_word().await;
                if !matches!(happens, Happens::DownloadingAtWake(_)) {
                    rig.at(11_999).await;
                    assert!(!task.is_finished(), "{label}: still waiting");
                    rig.at(12_000).await;
                }
                match happens {
                    Happens::DownloadingAtWake(_) => {}
                    Happens::Download(step) => rig.server.step(step),
                    Happens::LoadFails => rig.server.fail(LOAD_FAILED),
                    Happens::Cancel => rig.handle.cancel(),
                }
                settle().await;
                assert_eq!(finished(task).await, expected, "{label}");
                assert_eq!(
                    rig.started(Cue::Error).first().copied(),
                    error_cue,
                    "{label}"
                );
                assert!(rig.gate.is_enabled(), "{label}");
                assert_eq!(rig.state(), EngineState::Listening, "{label}");
                let lines = read_lines(&dir.join("metrics.jsonl"));
                let ready = lines
                    .iter()
                    .find(|line| line["event"] == "desktop_transcription_ready")
                    .unwrap();
                let (outcome, waited) = match happens {
                    Happens::DownloadingAtWake(_) => ("downloading", 0.0),
                    Happens::Download(_) => ("downloading", 12_000.0),
                    Happens::LoadFails => ("error", 12_000.0),
                    Happens::Cancel => ("cancelled", 12_000.0),
                };
                assert_eq!(ready["outcome"], outcome, "{label}");
                assert!(
                    (ready["duration_ms"].as_f64().unwrap() - waited).abs() < 0.5,
                    "{label}: the wait is what the user waited"
                );
            }
        })
        .await;
}

/// Unread 80 ms frames the microphone queue holds before the next one is dropped: 10 s.
const MICROPHONE_QUEUE: u64 = 125;

#[tokio::test(start_paused = true)]
async fn a_hold_released_during_a_long_model_load_is_delivered_and_the_microphone_is_not_dropped() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::loading_with_queue(
                "{}",
                Recorder::disabled(),
                usize::try_from(MICROPHONE_QUEUE).unwrap(),
            );
            let task = hold_task(engine, frames);
            rig.press().await;
            rig.feed_until(1_000, Kind::Voice).await;
            rig.release(1_000).await;
            // 1040 ms is the first frame after the release. One past the queue, still unread
            // while the model loads, is what stops the capture.
            let overflow_at = 1_040 + MICROPHONE_QUEUE * FRAME_MS;
            rig.feed_until(overflow_at, Kind::Quiet).await;
            assert!(
                !task.is_finished(),
                "the load is still running when the queue would have overflowed"
            );
            rig.server.ready();
            settle().await;
            rig.partial("hello world").await;
            rig.at(overflow_at + 250).await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "hello world")
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_wake_cue_that_is_off_or_fails_still_reopens_the_gate_and_the_capture_goes_on() {
    LocalSet::new()
        .run_until(async {
            for (config, fails, open_at) in [
                (r#"{"cues": {"wake": false}}"#, false, 0),
                ("{}", true, 230),
            ] {
                let (mut rig, engine, frames) = Rig::new(config);
                if fails {
                    rig.cues.fail(Cue::Wake);
                }
                let task = capture_task(engine, frames);
                rig.wake_word().await;
                rig.server.ready();
                rig.at(open_at.max(1) - 1).await;
                assert_eq!(rig.gate.is_enabled(), open_at == 0, "{config}");
                rig.at(open_at.max(1)).await;
                assert!(rig.gate.is_enabled(), "{config}");
                rig.feed.send(quiet(5));
                settle().await;
                assert_eq!(tags(&rig.sent()), tags(&[quiet(5)]), "{config}");
                let expected: &[&str] = if fails {
                    &["Audio feedback failed. Check the output device. The capture continues."]
                } else {
                    &[]
                };
                assert_eq!(rig.notices(), expected, "{config}");
                rig.handle.cancel();
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Cancelled { dictated: None }
                );
            }
        })
        .await;
}
