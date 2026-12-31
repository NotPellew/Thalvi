//! Dictation folders, what each record kind writes into them and the cue lines.

use thalvi_desktop::cues::{Cue, CueTiming};
use thalvi_desktop::engine::CaptureOutcome;
use thalvi_desktop::frame::FRAME_SAMPLES;
use thalvi_desktop::metrics::{RecordKinds, Recorder};
use thalvi_desktop::wake::WakeEvent;
use tokio::task::LocalSet;

use super::*;

/// Every file under `root` as a path with the date and time elided.
fn files_under(root: &std::path::Path) -> Vec<String> {
    let mut files: Vec<String> = dictation_dirs(root)
        .iter()
        .flat_map(|folder| {
            std::fs::read_dir(folder).unwrap().map(|entry| {
                format!(
                    "<dictation>/{}",
                    entry.unwrap().file_name().to_string_lossy()
                )
            })
        })
        .collect();
    if root.join("metrics.jsonl").exists() {
        files.push("metrics.jsonl".to_owned());
    }
    files.sort();
    files
}

/// The `wake.wav` of each dictation folder as (folder name, samples).
fn wake_clips(root: &std::path::Path) -> Vec<(String, Vec<i16>)> {
    dictation_dirs(root)
        .iter()
        .filter_map(|folder| {
            let bytes = std::fs::read(folder.join("wake.wav")).ok()?;
            let samples = bytes[44..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| i16::from_le_bytes(*pair))
                .collect();
            let name = format!(
                "{}/{}",
                folder
                    .parent()
                    .unwrap()
                    .file_name()
                    .unwrap()
                    .to_string_lossy(),
                folder.file_name().unwrap().to_string_lossy()
            );
            Some((name, samples))
        })
        .collect()
}

const ALL_KINDS: RecordKinds = RecordKinds {
    metrics: true,
    text: true,
    audio: true,
};

#[tokio::test(start_paused = true)]
async fn a_dictation_wake_gets_a_folder_with_the_last_two_seconds() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("dictation-wake-clip");
            let recorder = Recorder::in_dir(AUDIO_AND_METRICS, &dir).unwrap();
            let (rig, engine, frames) = Rig::recording("{}", recorder);
            let task = listen_task(engine, frames, 1);
            hear(&rig, 1, 30).await;
            rig.wake.score(0.8);
            rig.wake.fire(WakeEvent::Capture);
            hear(&rig, 31, 31).await;
            finished(task).await;

            let clips = wake_clips(&dir);
            let [(_, samples)] = clips.as_slice() else {
                panic!("one dictation wake clip expected: {clips:?}");
            };
            let tags: Vec<i16> = samples
                .as_chunks::<FRAME_SAMPLES>()
                .0
                .iter()
                .map(|frame| frame[0])
                .collect();
            assert_eq!(tags.len(), 25);
            assert_eq!(tags[24] - tags[0], 24, "the last 25 frames");
            assert_eq!(usize::try_from(tags[24]).unwrap(), 31);
            assert_eq!(
                wake_lines(&dir, "desktop_wake_nothing"),
                Vec::<serde_json::Value>::new()
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_clip_holds_only_what_was_heard_since_listening_began() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("fresh-clip");
            let recorder = Recorder::in_dir(AUDIO_AND_METRICS, &dir).unwrap();
            let (rig, mut engine, mut frames) = Rig::recording("{}", recorder);
            let (first_listen_done, wait_for_first_listen) = tokio::sync::oneshot::channel();
            let task = tokio::task::spawn_local(async move {
                engine.listen(&mut frames).await.unwrap();
                first_listen_done.send(()).unwrap();
                engine.listen(&mut frames).await.unwrap();
                engine.finish().await;
            });
            hear(&rig, 1, 10).await;
            rig.wake.fire(WakeEvent::Capture);
            hear(&rig, 11, 11).await;
            wait_for_first_listen.await.unwrap();
            // Audio between two listens is never scored, so it must not join the next clip.
            rig.gate.set_enabled(true);
            hear(&rig, 20, 21).await;
            rig.wake.fire(WakeEvent::Capture);
            hear(&rig, 22, 22).await;
            finished(task).await;

            let mut lengths: Vec<_> = wake_clips(&dir)
                .iter()
                .map(|(_, samples)| samples.len())
                .collect();
            lengths.sort_unstable();
            assert_eq!(lengths, [3 * FRAME_SAMPLES, 11 * FRAME_SAMPLES]);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn recordings_changed_between_listens_apply_to_the_next_one() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("switched");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (rig, mut engine, mut frames) = Rig::recording("{}", recorder);
            let task = tokio::task::spawn_local(async move {
                engine.listen(&mut frames).await.unwrap();
                engine.set_recordings(AUDIO_AND_METRICS);
                engine.listen(&mut frames).await.unwrap();
                engine.finish().await;
            });
            hear(&rig, 1, 10).await;
            rig.wake.fire(WakeEvent::Capture);
            hear(&rig, 11, 11).await;
            hear(&rig, 20, 21).await;
            rig.gate.set_enabled(true);
            rig.wake.fire(WakeEvent::Capture);
            hear(&rig, 22, 22).await;
            finished(task).await;

            assert_eq!(
                wake_clips(&dir).len(),
                1,
                "only the listen after the change has a clip"
            );
        })
        .await;
}

/// A capture that is delivered, as `Run::Dictation` with every kind on: the files it leaves.
async fn files_of(name: &str, kinds: RecordKinds) -> Vec<String> {
    let dir = record_dir(name);
    let (mut rig, mut engine, mut frames) =
        Rig::recording("{}", Recorder::in_dir(kinds, &dir).unwrap());
    let task = tokio::task::spawn_local(async move {
        engine.listen(&mut frames).await.unwrap();
        capture(&mut engine, &mut frames, None).await;
        let dictation = engine.take_dictation();
        engine.finish().await;
        dictation.expect("a capture has a name")
    });
    say_the_line(&mut rig).await;
    let dictation = finished(task).await;
    for folder in dictation_dirs(&dir) {
        assert_eq!(folder, dir.join(dictation.to_string()), "{name}");
    }
    files_under(&dir)
}

#[tokio::test(start_paused = true)]
async fn each_kind_writes_only_its_own_files_into_the_dictations_folder() {
    LocalSet::new()
        .run_until(async {
            let only = |text, audio| RecordKinds {
                metrics: false,
                text,
                audio,
            };
            for (name, kinds, expected) in [
                ("none", RecordKinds::default(), &[][..]),
                ("metrics", METRICS_ONLY, &["metrics.jsonl"][..]),
                ("text", only(true, false), &["<dictation>/text.txt"][..]),
                (
                    "audio",
                    only(false, true),
                    &["<dictation>/speech.wav", "<dictation>/wake.wav"][..],
                ),
                (
                    "all",
                    ALL_KINDS,
                    &[
                        "<dictation>/speech.wav",
                        "<dictation>/text.txt",
                        "<dictation>/wake.wav",
                        "metrics.jsonl",
                    ][..],
                ),
            ] {
                assert_eq!(
                    files_of(&format!("kinds-{name}"), kinds).await,
                    expected,
                    "{name}"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_wake_that_delivers_nothing_is_one_line_naming_the_reason_and_the_folder() {
    LocalSet::new()
        .run_until(async {
            const IDLE: &str = r#"{"capture_limits": {"idle": 20, "max": 90}}"#;
            // (name, config, what the user does, reason, last line of text.txt)
            type Script = for<'a> fn(&'a mut Rig) -> futures_util::future::LocalBoxFuture<'a, ()>;
            let cases: [(&str, &str, Script, &str, &str); 4] = [
                (
                    "cancelled",
                    "{}",
                    |rig| {
                        Box::pin(async {
                            rig.open().await;
                            rig.finals("never mind").await;
                        })
                    },
                    "cancelled",
                    "cancelled",
                ),
                (
                    "empty",
                    SLOW_PASTE,
                    |rig| {
                        Box::pin(async {
                            rig.open().await;
                            rig.feed_until(1000, Kind::Quiet).await;
                            rig.finals("paste that").await;
                            rig.feed_until(3499, Kind::Quiet).await;
                            rig.at(3500).await;
                        })
                    },
                    "empty",
                    "accepted (paste): ",
                ),
                (
                    "timed-out",
                    IDLE,
                    |rig| {
                        Box::pin(async {
                            rig.open().await;
                            rig.feed_until(20_300, Kind::Quiet).await;
                        })
                    },
                    "no_ending",
                    "failed: No words heard for 20 seconds.",
                ),
                (
                    "delivered",
                    SLOW_PASTE,
                    |rig| Box::pin(say_the_line(rig)),
                    "",
                    "accepted (paste): live words",
                ),
            ];
            for (name, config, act, reason, last_line) in cases {
                let dir = record_dir(&format!("nothing-{name}"));
                let recorder = Recorder::in_dir(ALL_KINDS, &dir).unwrap();
                let (mut rig, engine, frames) = Rig::recording(config, recorder);
                let task = capture_task(engine, frames);
                act(&mut rig).await;
                finished(task).await;

                let folder = dictation_dirs(&dir).pop().unwrap();
                let text = std::fs::read_to_string(folder.join("text.txt")).unwrap();
                assert_eq!(text.lines().last(), Some(last_line), "{name}");
                let nothing = wake_lines(&dir, "desktop_wake_nothing");
                if reason.is_empty() {
                    assert!(nothing.is_empty(), "{name}: something was delivered");
                    continue;
                }
                assert_eq!(nothing.len(), 1, "{name}");
                assert_eq!(nothing[0]["outcome"], reason, "{name}");
                let day = folder
                    .parent()
                    .unwrap()
                    .file_name()
                    .unwrap()
                    .to_string_lossy();
                let time = folder.file_name().unwrap().to_string_lossy();
                assert_eq!(nothing[0]["dictation"], format!("{day}/{time}").as_str());
            }
        })
        .await;
}

/// What the user does in a recorded run of cues.
#[derive(Clone, Copy)]
enum Run {
    /// Wake, an ending, the user continuing, a second ending, and its acceptance.
    Dictation,
    /// Wake, then the recognizer fails.
    Failure,
}

/// The `desktop_*cue` metric lines of `run`, in order, with every kind recorded.
async fn cue_lines(name: &str, timing: CueTiming, run: Run) -> Vec<serde_json::Value> {
    let dir = record_dir(name);
    let all = RecordKinds {
        metrics: true,
        text: true,
        audio: true,
    };
    let (mut rig, engine, frames) = Rig::recording("{}", Recorder::in_dir(all, &dir).unwrap());
    rig.cues.set_timing(timing);
    let task = capture_task(engine, frames);
    match run {
        Run::Dictation => {
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Hello submit").await;
            rig.show_live_submit().await;
            rig.feed_until(1500, Kind::Quiet).await;
            rig.partial("more words").await;
            rig.feed_until(3000, Kind::Quiet).await;
            rig.finals("more words submit").await;
            rig.show_live_submit().await;
            rig.feed_until(5499, Kind::Quiet).await;
            rig.at(5500).await;
        }
        Run::Failure => {
            rig.open().await;
            rig.server
                .fail("Thalvi could not reach speech recognition.");
            settle().await;
        }
    }
    finished(task).await;
    read_lines(&dir.join("metrics.jsonl"))
        .into_iter()
        .filter(|line| line["cue"].is_string())
        .collect()
}

fn cue_names(lines: &[serde_json::Value]) -> Vec<&str> {
    lines
        .iter()
        .map(|line| line["cue"].as_str().unwrap())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn every_cue_records_when_it_started_when_it_is_audible_and_what_the_user_waited_and_nothing_said()
 {
    LocalSet::new()
        .run_until(async {
            for rebuilt in [false, true] {
                let timing = CueTiming {
                    start: ms(40),
                    output: Some(ms(15)),
                    rebuilt,
                };
                let name = format!("cue-timing-{rebuilt}");
                let dictation =
                    cue_lines(&format!("{name}-dictation"), timing, Run::Dictation).await;
                assert_eq!(
                    cue_names(&dictation),
                    [
                        "wake",
                        "provisional",
                        "cancelled",
                        "provisional",
                        "accepted"
                    ]
                );
                let mut lines = dictation;
                lines.extend(cue_lines(&format!("{name}-failure"), timing, Run::Failure).await);
                let mut kinds = cue_names(&lines);
                kinds.sort_unstable();
                kinds.dedup();
                assert_eq!(
                    kinds,
                    ["accepted", "cancelled", "error", "provisional", "wake"]
                );
                let mut expected_keys = vec![
                    "audible_ms",
                    "cue",
                    "duration_ms",
                    "event",
                    "outcome",
                    "output_ms",
                    "perceived_ms",
                    "start_ms",
                    "ts_ms",
                ];
                if rebuilt {
                    expected_keys.push("rebuilt");
                    expected_keys.sort_unstable();
                }
                for line in &lines {
                    let cue = line["cue"].as_str().unwrap();
                    let field = |key: &str| {
                        line[key]
                            .as_f64()
                            .unwrap_or_else(|| panic!("{cue}: {key} missing from {line}"))
                    };
                    assert!((field("start_ms") - 40.0).abs() < 1e-6, "{cue}");
                    assert!((field("output_ms") - 15.0).abs() < 1e-6, "{cue}");
                    assert!((field("audible_ms") - 55.0).abs() < 1e-6, "{cue}");
                    assert!(field("start_ms") <= field("audible_ms"), "{cue}");
                    assert!(field("audible_ms") <= field("perceived_ms"), "{cue}");
                    assert!(
                        field("perceived_ms") < field("duration_ms"),
                        "{cue}: the wait ends when the cue starts, not when it drains"
                    );
                    let mut keys: Vec<&str> = line
                        .as_object()
                        .unwrap()
                        .keys()
                        .map(String::as_str)
                        .collect();
                    keys.sort_unstable();
                    assert_eq!(
                        keys, expected_keys,
                        "only rebuilt cues carry rebuilt, and timings only: {line}"
                    );
                    assert_eq!(
                        line.get("rebuilt"),
                        rebuilt.then_some(&serde_json::Value::Bool(true)),
                        "only rebuilt cues carry rebuilt: true"
                    );
                    assert!(!line.to_string().contains("more words"), "{line}");
                }
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_wake_cue_wait_is_counted_from_the_wake_word_not_from_the_cue_starting() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("cue-timing-wake");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (mut rig, mut engine, mut frames) = Rig::recording("{}", recorder);
            let task = tokio::task::spawn_local(async move {
                engine.listen(&mut frames).await.unwrap();
                // The caller takes 70 ms to get from the wake word to the capture.
                tokio::time::sleep(ms(70)).await;
                let outcome = capture(&mut engine, &mut frames, None).await;
                engine.finish().await;
                outcome
            });
            rig.wake_word().await;
            rig.server.ready();
            rig.at(70).await;
            rig.at(70 + 230).await;
            rig.handle.cancel();
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled { dictated: None }
            );
            let lines = read_lines(&dir.join("metrics.jsonl"));
            let wake = lines
                .iter()
                .find(|line| line["event"] == "desktop_ready_cue")
                .unwrap();
            assert!((wake["start_ms"].as_f64().unwrap() - 25.0).abs() < 1e-6);
            assert!((wake["audible_ms"].as_f64().unwrap() - 40.0).abs() < 1e-6);
            assert!(
                (wake["perceived_ms"].as_f64().unwrap() - 110.0).abs() < 1e-6,
                "70 ms before the cue started plus 40 ms until it was audible: {wake}"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_device_that_reports_no_delay_leaves_output_empty_and_a_failed_cue_has_no_timing() {
    LocalSet::new()
        .run_until(async {
            let silent = CueTiming {
                start: ms(30),
                output: None,
                rebuilt: false,
            };
            let lines = cue_lines("cue-timing-silent", silent, Run::Dictation).await;
            let wake = &lines[0];
            assert_eq!(wake["cue"], "wake");
            assert!(wake["output_ms"].is_null() && wake.get("output_ms").is_some());
            assert!((wake["start_ms"].as_f64().unwrap() - 30.0).abs() < 1e-6);
            for key in ["audible_ms", "perceived_ms"] {
                assert!(
                    wake[key].is_null() && wake.get(key).is_some(),
                    "{key} without a device delay"
                );
            }

            let dir = record_dir("cue-timing-failed");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (mut rig, engine, frames) = Rig::recording("{}", recorder);
            rig.cues.fail(Cue::Wake);
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.handle.cancel();
            finished(task).await;
            let lines = read_lines(&dir.join("metrics.jsonl"));
            let wake = lines
                .iter()
                .find(|line| line["event"] == "desktop_ready_cue")
                .unwrap();
            assert_eq!(wake["outcome"], "error");
            for key in ["start_ms", "output_ms", "audible_ms", "perceived_ms"] {
                assert!(wake.get(key).is_none(), "{key} on a cue that failed");
            }
        })
        .await;
}
