//! The metrics lines of model calls, failed captures and wake listening.

use std::time::Duration;

use serde_json::json;
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::engine::{CaptureError, CaptureOutcome};
use thalvi_desktop::metrics::{RecordKinds, Recorder};
use thalvi_desktop::recognizer::RecognizerError;
use thalvi_desktop::report::UserError;
use thalvi_desktop::wake::WakeEvent;
use tokio::task::LocalSet;

use super::*;

#[tokio::test(start_paused = true)]
async fn every_model_call_records_its_latency_and_outcome_apart_from_what_the_user_perceives() {
    LocalSet::new()
        .run_until(async {
            let all = RecordKinds {
                metrics: true,
                text: true,
                audio: true,
            };

            let dir = record_dir("accepted");
            let (chat_url, _asked, _feed) = chat(Chat::Stream(says!("Polished words"))).await;
            let recorder = Recorder::in_dir(all, &dir).unwrap();
            let (mut rig, engine, frames) = Rig::recording(&cleaning(&chat_url), recorder);
            let task = capture_task(engine, frames);
            say_the_line(&mut rig).await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "Polished words")
            );
            let metrics = read_lines(&dir.join("metrics.jsonl"));
            assert_eq!(capture_flow_sources(&dir), ["microphone"]);
            let flow = metrics
                .iter()
                .find(|line| line["event"] == "desktop_capture_flow")
                .unwrap();
            assert_eq!(flow["route"], "paste");
            let seen = events(&metrics);
            for expected in [
                ("desktop_wake_reset", "ok"),
                ("desktop_ready_cue", "ok"),
                ("desktop_transcription_ready", "ok"),
                ("desktop_cue", "ok"),
                ("desktop_ending_state", "pending"),
                ("desktop_ending_state", "accepted"),
                ("desktop_ending_pause", "ok"),
                ("desktop_end_cue", "ok"),
                ("desktop_cleanup", "cleaned"),
                ("desktop_capture_flow", "ok"),
            ] {
                assert!(
                    seen.contains(&(expected.0.to_owned(), expected.1.to_owned())),
                    "{expected:?} missing from {seen:?}"
                );
            }
            // The connection took no time; the wake cue the user waited through took 230 ms.
            assert!(duration_of(&metrics, "desktop_transcription_ready").abs() < 0.5);
            assert!((duration_of(&metrics, "desktop_ready_cue") - 230.0).abs() < 0.5);
            assert!((duration_of(&metrics, "desktop_ending_pause") - 2500.0).abs() < 0.5);
            let ready = metrics
                .iter()
                .find(|line| line["event"] == "desktop_transcription_ready")
                .unwrap();
            assert_eq!(ready["entry"], "On this computer");

            let folder = dictation_dirs(&dir).pop().unwrap();
            let text = std::fs::read_to_string(folder.join("text.txt")).unwrap();
            assert!(text.starts_with("heard: live words paste that\n"), "{text}");
            assert!(text.contains("Polished words"), "{text}");
            assert_eq!(
                std::fs::metadata(folder.join("speech.wav")).unwrap().len(),
                44 + 2560 * u64::try_from(rig.sent().len()).unwrap(),
                "only audio sent after the cue is recorded"
            );
            assert!(folder.join("wake.wav").exists());
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_skipped_buffered_upload_records_why_no_call_was_made() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("silence-skip");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (mut rig, engine, frames) = Rig::recording("{}", recorder);
            rig.server.buffer_audio();
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1_600, Kind::Quiet).await;
            assert_eq!(finished(task).await, failed(CaptureError::NothingHeard));
            let lines = read_lines(&dir.join("metrics.jsonl"));
            let skipped: Vec<_> = lines
                .iter()
                .filter(|line| line["event"] == "desktop_recognition_skipped")
                .collect();
            assert_eq!(skipped.len(), 1, "{skipped:?}");
            assert_eq!(skipped[0]["outcome"], "silence");
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_delay_from_speech_to_the_recognizers_words_is_recorded_once_for_partials_and_per_final()
 {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("lags");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (mut rig, engine, frames) = Rig::recording(
                r#"{"stt":{"entries":[{"kind":"realtime","id":"test","name":"Metrics recognizer","active":true,"address":"ws://127.0.0.1:8080","model":"m"}]}}"#,
                recorder,
            );
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.feed_until(1500, Kind::Voice).await;
            rig.partial("live").await;
            rig.feed_until(1900, Kind::Voice).await;
            rig.partial("live words").await;
            rig.feed_until(2200, Kind::Quiet).await;
            rig.finals("live words paste that").await;
            rig.feed_until(3499, Kind::Quiet).await;
            rig.at(3500).await;
            finished(task).await;
            let lines = read_lines(&dir.join("metrics.jsonl"));
            let ready = lines
                .iter()
                .find(|line| line["event"] == "desktop_transcription_ready")
                .unwrap();
            assert_eq!(ready["entry"], "Metrics recognizer");
            let lags = |event: &str| -> Vec<f64> {
                lines
                    .iter()
                    .filter(|line| line["event"] == event)
                    .map(|line| line["duration_ms"].as_f64().unwrap())
                    .collect()
            };
            // The detector flags speech by its own rules, so only the span it can lie in is known.
            let first_voice = (1000 / FRAME_MS + 1) * FRAME_MS;
            let partial = lags("desktop_partial_lag");
            let last = lags("desktop_final_lag");
            assert_eq!(partial.len(), 1, "two partials, one lag: {partial:?}");
            assert_eq!(last.len(), 1, "{last:?}");
            #[expect(clippy::cast_precision_loss, reason = "small test times")]
            let ms = |at: u64| at as f64;
            assert!(
                (0.0..=ms(1500 - first_voice)).contains(&partial[0]),
                "{partial:?}"
            );
            assert!(
                (0.0..=ms(2200 - first_voice)).contains(&last[0]) && last[0] > 0.0,
                "{last:?}"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_failed_capture_records_which_kind_of_failure_and_its_calls() {
    LocalSet::new()
        .run_until(async {
            for (behind, reason) in [(false, "recognizer"), (true, "cant_keep_up")] {
                let dir = record_dir(if behind { "cant-keep-up" } else { "failed" });
                let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
                let (mut rig, engine, frames) = Rig::recording("{}", recorder);
                let task = capture_task(engine, frames);
                if behind {
                    rig.open().await;
                    rig.feed_until(1_000, Kind::Quiet).await;
                    rig.server.emit(Err(RecognizerError::Behind {
                        model: "Nemotron 160ms".to_owned(),
                        lag: Duration::from_millis(3_040),
                    }));
                } else {
                    rig.wake_word().await;
                    rig.server
                        .fail("Thalvi could not reach speech recognition.");
                }
                let outcome = finished(task).await;
                let CaptureOutcome::Failed { error, .. } = &outcome else {
                    panic!("the capture fails: {outcome:?}");
                };
                let lines = read_lines(&dir.join("metrics.jsonl"));
                let flow = lines
                    .iter()
                    .find(|line| line["event"] == "desktop_capture_flow")
                    .unwrap();
                assert_eq!(
                    (flow["outcome"].as_str(), flow["reason"].as_str()),
                    (Some("failed"), Some(reason)),
                    "a failure says which kind"
                );
                if behind {
                    assert_eq!(
                        error.to_string(),
                        "This computer can't keep up with Nemotron 160ms. Nothing was delivered."
                    );
                    assert_eq!(error.headline(), "Nemotron 160ms is too slow");
                    assert!(rig.gate.is_enabled(), "listening goes on");
                    continue;
                }
                let seen = events(&lines);
                for expected in [
                    ("desktop_transcription_ready", "error"),
                    ("desktop_end_cue", "ok"),
                    ("desktop_capture_flow", "failed"),
                ] {
                    assert!(
                        seen.contains(&(expected.0.to_owned(), expected.1.to_owned())),
                        "{expected:?} missing from {seen:?}"
                    );
                }
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_near_miss_is_one_line_per_episode_with_its_peak_and_a_crossing_is_none() {
    LocalSet::new()
        .run_until(async {
            // Per-frame dictation scores; the threshold is set to 0.5.
            let frames = [0.0, 0.1, 0.2, 0.3004, 0.2, 0.0, 0.15, 0.1, 0.0, 0.0, 0.3];
            let dir = record_dir("near-miss");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let config = r#"{"wake":{"capture":{"model":"hey_thalvi","threshold":0.5}}}"#;
            let (rig, engine, frames_in) = Rig::recording(config, recorder);
            let task = listen_task(engine, frames_in, 1);
            for (id, score) in frames.into_iter().enumerate() {
                rig.wake.score(score);
                hear(&rig, id, id).await;
            }
            rig.wake.score(0.6);
            rig.wake.fire(WakeEvent::Capture);
            hear(&rig, 99, 99).await;
            finished(task).await;

            let misses: Vec<_> = wake_lines(&dir, "desktop_wake_near_miss")
                .iter()
                .map(|line| {
                    (
                        line["outcome"].as_str().unwrap().to_owned(),
                        line["peak"].clone(),
                        line["threshold"].clone(),
                    )
                })
                .collect();
            assert_eq!(
                misses,
                [
                    ("capture".to_owned(), json!(0.3), json!(0.5)),
                    ("capture".to_owned(), json!(0.15), json!(0.5)),
                ],
                "a rise that ends in a wake is not a near miss"
            );
            assert!(
                wake_lines(&dir, "desktop_wake_inference")
                    .iter()
                    .all(|line| line["outcome"] == "summary"),
                "no line per frame"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_wake_needs_a_sample_peak_of_1500_within_the_last_16_frames() {
    LocalSet::new()
        .run_until(async {
            // (name, event, peak of the frame k frames before the wake frame (0 = the wake
            // frame), the peak elsewhere, the peak the refusal records or None for a wake)
            type Case = (&'static str, WakeEvent, usize, i16, i16, Option<u16>);
            let cases: [Case; 6] = [
                ("faint", WakeEvent::Capture, 0, 1_499, 0, Some(1_499)),
                ("at the floor", WakeEvent::Capture, 0, 1_500, 0, None),
                (
                    "negative faint",
                    WakeEvent::Capture,
                    0,
                    -1_499,
                    0,
                    Some(1_499),
                ),
                (
                    "negative at the floor",
                    WakeEvent::Capture,
                    0,
                    -1_500,
                    0,
                    None,
                ),
                (
                    "loud 15 frames back",
                    WakeEvent::Capture,
                    15,
                    20_000,
                    100,
                    None,
                ),
                (
                    "loud 16 frames back",
                    WakeEvent::Capture,
                    16,
                    20_000,
                    100,
                    Some(100),
                ),
            ];
            for (name, event, back, peak, elsewhere, refused) in cases {
                let dir = record_dir("wake-floor");
                let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
                let (rig, engine, frames) = Rig::recording("{}", recorder);
                let task = listen_task(engine, frames, 1);
                rig.wake.score(0.9);
                for id in 0..=20 {
                    let loud = 20 - id == back;
                    rig.feed
                        .send(peaking(id, if loud { peak } else { elsewhere }));
                    if id == 20 {
                        rig.wake.fire(event);
                    }
                    settle().await;
                }
                match refused {
                    None => assert!(finished(task).await.len() == 1, "{name}: the wake counts"),
                    Some(level) => {
                        assert!(!task.is_finished(), "{name}: the wake is refused");
                        assert!(rig.gate.is_enabled(), "{name}: the capture never began");
                        rig.wake.fire(event);
                        rig.feed.send(peaking(21, elsewhere));
                        settle().await;
                        assert!(!task.is_finished(), "{name}: still refused");
                        rig.wake.score(0.0);
                        rig.feed.send(audible(22));
                        settle().await;
                        rig.wake.score_and_detect(0.9, 0.7);
                        rig.feed.send(audible(23));
                        finished(task).await;
                        let lines = wake_lines(&dir, "desktop_wake_refused");
                        assert_eq!(lines.len(), 1, "{name}: one line for the run of frames");
                        assert_eq!(lines[0]["level"], json!(level), "{name}");
                        assert_eq!(lines[0]["floor"], json!(1_500), "{name}");
                        assert_eq!(lines[0]["capture"], json!(0.9), "{name}");
                        assert_eq!(lines[0]["outcome"], "capture", "{name}");
                    }
                }
                if refused.is_none() {
                    assert!(
                        wake_lines(&dir, "desktop_wake_refused").is_empty(),
                        "{name}: a wake is no refusal"
                    );
                }
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn wake_latency_is_summarized_once_a_minute_and_when_listening_ends() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("latency");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (rig, engine, frames) = Rig::recording("{}", recorder);
            let task = listen_task(engine, frames, 1);
            for (id, took) in [10, 20, 30, 40].into_iter().enumerate() {
                rig.wake.inference(ms(took));
                hear(&rig, id, id).await;
            }
            tokio::time::advance(Duration::from_secs(59)).await;
            rig.wake.inference(ms(99));
            hear(&rig, 4, 4).await;
            rig.wake.inference(ms(50));
            tokio::time::advance(Duration::from_secs(1)).await;
            hear(&rig, 5, 5).await;
            rig.wake.inference(ms(7));
            rig.wake.fire(WakeEvent::Capture);
            hear(&rig, 6, 6).await;
            finished(task).await;

            let summaries: Vec<_> = wake_lines(&dir, "desktop_wake_inference")
                .iter()
                .map(|line| {
                    (
                        line["count"].as_u64().unwrap(),
                        line["p50_ms"].as_f64().unwrap(),
                        line["p95_ms"].as_f64().unwrap(),
                        line["max_ms"].as_f64().unwrap(),
                    )
                })
                .collect();
            assert_eq!(
                summaries,
                [(6, 30.0, 99.0, 99.0), (1, 7.0, 7.0, 7.0)],
                "the first minute's frames, then what the wake cut short"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_minute_line_counts_seconds_of_sound_and_quiet_and_switches_between_them() {
    LocalSet::new()
        .run_until(async {
            // Per 2 s of microphone audio, whether it held sound.
            let cases: [(&str, &[bool], f64, f64, u64); 3] = [
                (
                    "several switches",
                    &[true, false, false, true, false],
                    4.0,
                    6.0,
                    3,
                ),
                ("one quiet stretch", &[false, false, false], 0.0, 6.0, 0),
                ("one loud stretch", &[true, true], 4.0, 0.0, 0),
            ];
            for (name, windows, sound_s, quiet_s, switches) in cases {
                let dir = record_dir("level");
                let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
                let (rig, engine, frames) = Rig::recording("{}", recorder);
                let task = listen_task(engine, frames, 1);
                for (index, sound) in windows.iter().enumerate() {
                    for id in 0..25 {
                        let id = index * 25 + id;
                        rig.feed.send(if *sound { voiced(id) } else { quiet(id) });
                        settle().await;
                    }
                }
                rig.wake.fire(WakeEvent::Capture);
                hear(&rig, 999, 999).await;
                finished(task).await;

                let lines = wake_lines(&dir, "desktop_wake_inference");
                let [summary] = lines.as_slice() else {
                    panic!("{name}: expected one summary line, got {lines:?}");
                };
                assert_eq!(
                    (
                        summary["sound_ms"].as_f64().unwrap(),
                        summary["quiet_ms"].as_f64().unwrap(),
                        summary["switches"].as_u64().unwrap(),
                    ),
                    (sound_s * 1000.0, quiet_s * 1000.0, switches),
                    "{name}"
                );
                assert!(
                    wake_lines(&dir, "desktop_wake_level").is_empty(),
                    "{name}: no line per sound or quiet switch"
                );
            }
        })
        .await;
}
