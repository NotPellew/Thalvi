//! Tests of opening, closing and pausing the microphone, its level and the audio status.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use thalvi_desktop::capture::EndingPauses;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::engine::EngineState;
use thalvi_desktop::metrics::{Event, Recorder};
use thalvi_desktop::secondary::client::ProviderClient;
use tokio::sync::{mpsc, watch};
use tokio::task::LocalSet;

use super::*;
use crate::runner::requests::Requests;
use crate::runner::rig::follow;
use crate::status::Status;

#[test]
fn listening_requests_queued_before_the_microphone_opens_settle_on_the_latest_one() {
    let config = DesktopConfig::from_json_str("{}").unwrap();
    for (listening_off, queued, expected) in [
        (false, vec![Control::ToggleListening], true),
        (
            false,
            vec![Control::ToggleListening, Control::ToggleListening],
            false,
        ),
        (true, vec![Control::ToggleListening], false),
        (
            false,
            vec![Control::SetListening(false), Control::ToggleListening],
            false,
        ),
        (
            false,
            vec![Control::ToggleListening, Control::SetListening(true)],
            false,
        ),
        (true, vec![Control::SetListening(true)], false),
        (
            false,
            vec![Control::SetListening(false), Control::SetListening(false)],
            true,
        ),
        (
            true,
            vec![Control::SetListening(true), Control::SetListening(true)],
            false,
        ),
    ] {
        let label = format!("off={listening_off} {queued:?}");
        let (sender, mut control) = mpsc::unbounded_channel();
        for message in queued {
            sender.send(message).unwrap();
        }
        let mut requests = Requests {
            listening_off,
            ..Requests::default()
        };
        requests.read_queued(&mut control);
        assert_eq!(requests.listening_off, expected, "{label}");
        assert!(!requests.quit, "{label}");
    }

    let (sender, mut control) = mpsc::unbounded_channel();
    sender
        .send(Control::Apply(Box::new(config.clone())))
        .unwrap();
    sender.send(Control::Quit).unwrap();
    let mut requests = Requests::default();
    assert!(requests.read_queued(&mut control), "a queued quit ends it");
    assert!(requests.quit);
    assert_eq!(requests.pending, Some(config));
}

#[tokio::test(start_paused = true)]
async fn a_level_that_arrives_after_the_microphone_closed_or_paused_stays_zero() {
    LocalSet::new()
        .run_until(a_level_forwarding_follows_the_open_microphone())
        .await;
}

async fn a_level_forwarding_follows_the_open_microphone() {
    let (state_tx, state) = watch::channel(EngineState::Listening);
    let (engine_level_tx, engine_level) = watch::channel(0.0_f32);
    let (level_tx, mut level) = watch::channel(0.0_f32);
    let (status_tx, _status) = watch::channel(Status::Paused);
    let (audio_tx, audio) = watch::channel(AudioStatus {
        selected: None,
        active: Some("USB Mic".to_owned()),
        paused: false,
        problem: None,
    });
    let following = tokio::task::spawn_local(follow(
        state,
        engine_level,
        Publisher::new(status_tx, EndingPauses::default()),
        Arc::new(level_tx),
        audio,
    ));

    engine_level_tx.send_replace(0.8);
    tokio::time::timeout(Duration::from_secs(5), level.changed())
        .await
        .expect("the level was not forwarded")
        .unwrap();
    assert_eq!(
        *level.borrow(),
        0.8,
        "an open microphone forwards its level"
    );

    // What closing and pausing publish, before any pending engine level arrives.
    audio_tx.send_replace(AudioStatus {
        selected: None,
        active: None,
        paused: true,
        problem: None,
    });
    engine_level_tx.send_replace(0.9);
    tokio::time::timeout(Duration::from_secs(5), level.changed())
        .await
        .expect("the level was not forwarded")
        .unwrap();
    assert_eq!(
        *level.borrow(),
        0.0,
        "a pending level must not restore a paused meter"
    );

    audio_tx.send_replace(AudioStatus {
        selected: None,
        active: None,
        paused: false,
        problem: None,
    });
    engine_level_tx.send_replace(0.7);
    tokio::time::timeout(Duration::from_secs(5), level.changed())
        .await
        .expect("the level was not forwarded")
        .unwrap();
    assert_eq!(
        *level.borrow(),
        0.0,
        "a pending level must not restore a closed meter"
    );

    audio_tx.send_replace(AudioStatus {
        selected: None,
        active: Some("USB Mic".to_owned()),
        paused: false,
        problem: None,
    });
    engine_level_tx.send_replace(0.6);
    tokio::time::timeout(Duration::from_secs(5), level.changed())
        .await
        .expect("the level was not forwarded")
        .unwrap();
    assert_eq!(*level.borrow(), 0.6, "a reopened microphone forwards again");

    drop(state_tx);
    drop(engine_level_tx);
    following.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn startup_keeps_the_saved_pause_and_leaves_the_microphone_closed() {
    LocalSet::new()
        .run_until(async {
            let mut script = FedRun::start(false, true);
            {
                let settled = tokio::time::timeout(
                    Duration::from_secs(3),
                    script
                        .status
                        .wait_for(|status| matches!(status, Status::Paused | Status::Listening)),
                )
                .await
                .expect("the runner did not finish starting")
                .expect("the runner stopped");
                assert!(matches!(&*settled, Status::Paused));
            }
            assert_eq!(script.opens.get(), 0);
            assert!(script.audio.borrow().paused);
            script.stop().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn pausing_while_rebuilding_with_a_missing_microphone_keeps_the_key_refusal_visible() {
    LocalSet::new()
        .run_until(async {
            let mut script = FedRun::configured(
                true,
                false,
                FedOptions {
                    rebuild: Some(OnRebuild::Pause),
                    ..FedOptions::default()
                },
            );
            yield_until("the missing microphone was not reported", || {
                script.missing_mic()
            })
            .await;
            script.link.send(Control::Apply(Box::new(
                DesktopConfig::from_json_str(r#"{"cues":{"wake":false}}"#).unwrap(),
            )));
            status_until(
                &mut script.status,
                "the rebuild did not pause listening",
                |status| matches!(status, Status::Paused),
            )
            .await;
            let key = script.link.hold_input();
            key.set(true);
            status_until(
                &mut script.status,
                "the paused key press was not refused",
                |status| {
                    matches!(
                        status,
                        Status::Failed {
                            headline, ..
                        } if headline == "Paused — key ignored"
                    )
                },
            )
            .await;
            script.status.borrow_and_update();
            assert!(
                tokio::time::timeout(Duration::from_secs(6), script.status.changed())
                    .await
                    .is_err(),
                "the scheduled microphone retry cleared the pause refusal"
            );
            assert_eq!(script.opens.get(), 1);
            key.set(false);
            script.stop().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_press_while_paused_records_the_refusal() {
    LocalSet::new()
        .run_until(async {
            let (dir, mut script) = recorded_run("refusal", true, feed_config(), false);
            status_until(&mut script.status, "the runner did not pause", |status| {
                matches!(status, Status::Paused)
            })
            .await;
            let key = script.link.hold_input();
            key.set(true);
            status_until(
                &mut script.status,
                "the paused press was not refused",
                |status| {
                    matches!(
                        status,
                        Status::Failed {
                            headline, ..
                        } if headline == "Paused — key ignored"
                    )
                },
            )
            .await;
            key.set(false);
            script.stop().await;
            let metrics = recorded_events(&dir, Event::HoldStart);
            assert_eq!(metrics.len(), 1, "one hold refusal must be recorded");
            assert_eq!(metrics[0]["outcome"], "refused");
            assert_eq!(metrics[0]["reason"], "paused");
            assert_eq!(metrics[0]["count"], 1);
        })
        .await;
}

fn recorded_run(
    name: &str,
    paused: bool,
    mut config: DesktopConfig,
    cancel_on_audio_error: bool,
) -> (PathBuf, FedRun) {
    let dir = std::env::temp_dir().join(format!("thalvi-runner-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    config.recordings.metrics = true;
    let recorder = Recorder::in_dir(config.recordings, &dir).unwrap();
    let script = FedRun::configured(
        false,
        paused,
        FedOptions {
            config,
            recorder,
            cancel_on_audio_error,
            ..FedOptions::default()
        },
    );
    (dir, script)
}

#[tokio::test(start_paused = true)]
async fn an_idle_tap_is_not_reported_again_when_the_microphone_is_lost() {
    LocalSet::new()
        .run_until(async {
            let (dir, mut script) = recorded_run("idle-tap-mic-lost", false, feed_config(), false);
            yield_until("listening never started", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            let key = script.link.hold_input();
            key.set(true);
            key.set(false);
            status_until(
                &mut script.status,
                "the idle tap was not reported",
                |status| {
                    matches!(
                        status,
                        Status::Failed { notice, headline, .. }
                            if notice == Refusal::TooQuick.notice()
                                && headline == Refusal::TooQuick.headline()
                    )
                },
            )
            .await;
            script.status.borrow_and_update();
            let (release_open, held) = oneshot::channel();
            *script.held_open.borrow_mut() = Some(held);
            script.fail_microphone(thalvi_desktop::audio::AudioError::DeviceLost);
            tokio::time::timeout(WAIT, script.audio.wait_for(|audio| audio.active.is_none()))
                .await
                .expect("the lost microphone was not closed")
                .unwrap();
            let repeated = script.status.has_changed().unwrap();
            let status = script.status.borrow().clone();
            let _ = release_open.send(());
            script.stop().await;
            let refused: Vec<_> = recorded_events(&dir, Event::HoldStart)
                .into_iter()
                .filter(|metric| metric["outcome"] == "refused")
                .map(|metric| {
                    (
                        metric["reason"].as_str().unwrap().to_owned(),
                        metric["count"].as_u64().unwrap(),
                    )
                })
                .collect();
            assert_eq!(refused, [("too_quick".to_owned(), 1)]);
            assert!(!repeated, "the old tap notice was shown again: {status:?}");
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_tap_during_delivery_is_not_refused_again_when_the_microphone_is_lost_while_locked() {
    use std::sync::mpsc;
    use thalvi_desktop::audio::AudioError;
    use thalvi_desktop::recognizer::RecognizerEvent;

    LocalSet::new()
        .run_until(async {
            let (dir, mut script) =
                recorded_run("delivering-lock-mic-lost", false, feed_config(), false);
            yield_until("listening never started", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            let key = script.link.hold_input();
            let screen = script.link.screen_lock();
            script.server.ready();
            key.set(true);
            status_until(&mut script.status, "the capture did not start", |status| {
                matches!(status, Status::Capturing { .. })
            })
            .await;
            script
                .server
                .emit(Ok(RecognizerEvent::Final("Hello".into())));
            status_until(
                &mut script.status,
                "the words were not heard",
                |status| match status {
                    Status::Capturing { committed, .. } => committed == "Hello",
                    Status::Pending { .. } => true,
                    _ => false,
                },
            )
            .await;
            tokio::time::advance(Duration::from_millis(400)).await;
            let (entered, entered_rx) = oneshot::channel();
            let (release, release_rx) = mpsc::channel();
            *script.deliver_gate.lock().unwrap() = Some(DeliverGate {
                entered,
                release: release_rx,
            });
            key.set(false);
            tokio::time::timeout(WAIT, entered_rx)
                .await
                .expect("the delivery did not start")
                .unwrap();
            key.set(true);
            key.set(false);
            screen(true);
            let _ = release.send(());
            status_until(
                &mut script.status,
                "the screen lock did not hide the delivery",
                |status| matches!(status, Status::Listening),
            )
            .await;
            script.fail_microphone(AudioError::DeviceLost);
            tokio::time::timeout(WAIT, script.audio.wait_for(|audio| audio.active.is_none()))
                .await
                .expect("the lost microphone was not closed")
                .unwrap();
            script.stop().await;
            let refused: Vec<_> = recorded_events(&dir, Event::HoldStart)
                .into_iter()
                .filter(|metric| metric["outcome"] == "refused")
                .map(|metric| {
                    (
                        metric["reason"].as_str().unwrap().to_owned(),
                        metric["count"].as_u64().unwrap(),
                    )
                })
                .collect();
            assert_eq!(refused, [("delivering".to_owned(), 1)]);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn startup_honors_a_queued_quit_before_opening_the_microphone() {
    LocalSet::new()
        .run_until(async {
            let script = FedRun::start(false, false);
            script.link.send(Control::Quit);
            tokio::time::timeout(Duration::from_secs(3), script.running)
                .await
                .expect("the runner ignored the queued quit")
                .unwrap();
            assert_eq!(script.opens.get(), 0);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn changed_settings_publish_the_selected_microphone() {
    LocalSet::new()
        .run_until(async {
            let script = FedRun::start(false, false);
            script.link.send(Control::Apply(Box::new(feed_config())));
            yield_until("listening did not start", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            assert_eq!(
                script.audio.borrow().active.as_deref(),
                Some("Test microphone")
            );
            let neon = DesktopConfig {
                look: thalvi_desktop::config::Look::Neon,
                ..feed_config()
            };
            script.link.send(Control::Apply(Box::new(neon.clone())));
            script.link.send(Control::Apply(Box::new(DesktopConfig {
                microphone: Some("USB Mic".to_owned()),
                ..neon
            })));
            yield_until("the microphone selection was not applied", || {
                script.audio.borrow().selected.as_deref() == Some("USB Mic")
            })
            .await;
            assert_eq!(script.audio.borrow().active.as_deref(), Some("USB Mic"));
            assert_eq!(
                script.opens.get(),
                2,
                "a retune leaves the open microphone alone"
            );
            script.stop().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_microphone_that_stops_while_listening_is_closed_and_reported_not_taken_for_a_clip() {
    use thalvi_desktop::recognizer::RecognizerEvent;
    use thalvi_desktop::wake::WakeEvent;

    LocalSet::new()
        .run_until(async {
            let mut script = FedRun::start(false, false);
            yield_until("listening never started", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            assert_eq!(
                script.audio.borrow().active.as_deref(),
                Some("Test microphone")
            );
            script.missing.set(true);
            script.fail_microphone(thalvi_desktop::audio::AudioError::DeviceLost);
            pump_until("the microphone failure was not reported", || {
                matches!(
                    &*script.status.borrow(),
                    Status::Failed { notice, .. }
                        if notice == "The microphone was disconnected. Capture stopped without delivery."
                )
            })
            .await;
            assert!(
                script.audio.borrow().active.is_none(),
                "a microphone that stopped was left open"
            );
            pump_until("a failed reopen did not say why", || script.missing_mic()).await;
            script.link.send(Control::SetListening(false));
            pump_until("listening did not pause", || {
                matches!(&*script.status.borrow(), Status::Paused)
            })
            .await;
            let opens = script.opens.get();
            script.link.send(Control::SetListening(true));
            pump_until("the same failure after resuming did not say why", || {
                script.opens.get() > opens && script.missing_mic()
            })
            .await;
            script.missing.set(false);
            pump_until("the microphone was not reopened", || {
                script.feed.borrow().is_some()
            })
            .await;
            pump_until("the reopened microphone did not listen again", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            assert_eq!(
                script.audio.borrow().active.as_deref(),
                Some("Test microphone"),
                "the reopened microphone is the active one"
            );

            script.server.connect_again();
            script.server.ready();
            script.wake.fire(WakeEvent::Capture);
            let mut heard = [0_i16; thalvi_desktop::frame::FRAME_SAMPLES];
            heard[1] = 1_500;
            script.send_frame(&heard);
            pump_until("the capture did not start", || {
                matches!(&*script.status.borrow(), Status::Capturing { .. })
            })
            .await;
            script
                .server
                .emit(Ok(RecognizerEvent::Final("so far".into())));
            script.fail_microphone(thalvi_desktop::audio::AudioError::DeviceLost);
            pump_until("the microphone failure during a capture did not show", || {
                matches!(
                    &*script.status.borrow(),
                    Status::Failed { notice, .. }
                        if notice == "The microphone was disconnected. What you said so far is on the clipboard."
                )
            })
            .await;
            assert_eq!(script.pasted(), ["so far"]);
            assert_eq!(*script.host_calls.lock().unwrap(), ["copy"]);
            script.missing.set(true);
            let opens = script.opens.get();
            pump_until("the microphone was not retried", || {
                script.opens.get() == opens + 2
            })
            .await;
            assert!(
                !script.missing_mic(),
                "the first retries replaced where the words went"
            );
            pump_until("a later failed reopen did not say why", || {
                script.missing_mic()
            })
            .await;
            script.stop().await;
        })
        .await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_native_input_reports_the_open_microphone_and_closes_it_on_pause() {
    use std::io::Write;

    const TEST: &str = "runner::tests::microphone::the_native_input_reports_the_open_microphone_and_closes_it_on_pause";
    const CHECKED: &str = "Checked the native input";
    if std::env::var_os("THALVI_PRIVATE_ALSA_TEST").is_some() {
        let microphone =
            Microphone::new(InputGate::default(), None, Recorder::disabled().metrics());
        assert_eq!(Input::active_name(&microphone), None);
        let (mut microphone, frames) = Input::open(microphone).await.unwrap();
        let _frames = frames.unwrap();
        assert_eq!(
            Input::active_name(&microphone),
            Some("Default Audio Device")
        );
        Input::pause(&mut microphone);
        assert_eq!(Input::active_name(&microphone), None);
        assert!(!microphone.is_open());

        Input::select(
            &mut microphone,
            Some("Thalvi test missing input".to_owned()),
        );
        let (_, frames) = Input::open(microphone).await.unwrap();
        assert!(
            frames.is_err(),
            "the unavailable input must not open the default"
        );
        println!("{CHECKED}");
        return;
    }

    // ALSA reads its configuration process-wide, so only the child gets a software input.
    let config = std::env::temp_dir().join(format!("thalvi-alsa-{}.conf", std::process::id()));
    std::fs::File::create_new(&config)
        .unwrap()
        .write_all(b"pcm.!default { type null }\n")
        .unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env("ALSA_CONFIG_PATH", &config)
            .env("THALVI_PRIVATE_ALSA_TEST", "1")
            .kill_on_drop(true)
            .output(),
    )
    .await;
    std::fs::remove_file(config).unwrap();
    let result = result.expect("the native input test finished").unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.success() && stdout.contains(CHECKED),
        "{stdout}\n{stderr}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_goes_silent_while_listening_is_replaced_without_a_failure_or_a_lost_press() {
    use thalvi_desktop::audio::AudioError;
    use thalvi_desktop::engine::fakes::CueLog;

    LocalSet::new()
        .run_until(async {
            let mut script = FedRun::start(false, false);
            yield_until("listening never started", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            let mut seen = script.status.clone();
            seen.mark_unchanged();
            let failed = tokio::task::spawn_local(async move {
                seen.wait_for(|status| matches!(status, Status::Failed { .. }))
                    .await
                    .is_ok()
            });
            script.fail_microphone(AudioError::Stalled);
            yield_until("the silent stream was not replaced at once", || {
                script.opens.get() == 2
            })
            .await;
            // Pressed before the runner has listened on the new stream.
            press_audio(&mut script, true).await;
            assert!(
                !failed.is_finished(),
                "a stream that was replaced showed a failure"
            );
            failed.abort();
            assert!(script.audio.borrow().active.is_some());
            let log = script.cues.log();
            assert!(log.iter().any(|(_, cue)| *cue == CueLog::Renewed));
            script.link.send(Control::Cancel);
            script.stop().await;

            let script = FedRun::start(false, false);
            yield_until("listening never started", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            script.missing.set(true);
            script.fail_microphone(AudioError::Stalled);
            pump_until(
                "a replacement that cannot be opened did not say why",
                || script.missing_mic(),
            )
            .await;
            script.missing.set(false);
            pump_until("the microphone was not retried", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            script.stop().await;
        })
        .await;
}

/// A sound system that hangs holds the replacement's open for as long as it hangs.
#[tokio::test(start_paused = true)]
async fn a_replacement_that_hangs_is_reported_refuses_the_press_and_is_retried() {
    use thalvi_desktop::audio::AudioError;
    use thalvi_desktop::engine::fakes::CueLog;

    LocalSet::new()
        .run_until(async {
            let (dir, mut script) = recorded_run("hung-replacement", false, feed_config(), false);
            yield_until("listening never started", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            let (_never_opens, held) = oneshot::channel();
            *script.held_open.borrow_mut() = Some(held);
            script.fail_microphone(AudioError::Stalled);
            yield_until("the silent stream was not replaced at once", || {
                script.held_open.borrow().is_none()
            })
            .await;
            let key = script.link.hold_input();
            key.set(true);
            tokio::time::timeout(
                Duration::from_millis(1_100),
                script
                    .status
                    .wait_for(|status| matches!(status, Status::Failed { .. })),
            )
            .await
            .expect("a hung replacement still showed listening")
            .unwrap();
            key.set(false);
            assert!(script.audio.borrow().active.is_none());
            pump_until("the microphone was not retried", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            assert!(
                script
                    .cues
                    .log()
                    .iter()
                    .any(|(_, cue)| *cue == CueLog::Renewed)
            );
            press_audio(&mut script, true).await;
            script.link.send(Control::Cancel);
            script.stop().await;
            let refused: Vec<_> = recorded_events(&dir, Event::HoldStart)
                .into_iter()
                .filter(|metric| metric["outcome"] == "refused")
                .collect();
            assert_eq!(refused.len(), 1, "the missed press must be refused once");
            assert_eq!(refused[0]["reason"], "microphone_closed");
        })
        .await;
}

/// The microphone that was open is lost with the task that crashes while opening the next one.
#[tokio::test(start_paused = true)]
async fn a_switch_that_crashes_shows_the_failure_and_reopens_the_microphone_on_schedule() {
    LocalSet::new()
        .run_until(async {
            let mut script = FedRun::start(false, false);
            yield_until("listening never started", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            let (crash, held) = oneshot::channel();
            *script.held_open.borrow_mut() = Some(held);
            script.link.send(Control::Apply(Box::new(DesktopConfig {
                microphone: Some("USB Mic".to_owned()),
                ..feed_config()
            })));
            yield_until("the switch did not open the microphone", || {
                script.held_open.borrow().is_none()
            })
            .await;
            let crashed = tokio::time::Instant::now();
            drop(crash);
            status_until(
                &mut script.status,
                "a crashed switch still showed listening",
                |status| {
                    matches!(status, Status::Failed { headline, .. }
                        if headline == "Microphone crashed — restart Thalvi")
                },
            )
            .await;
            assert_eq!(script.audio.borrow().active, None);

            pump_until("the microphone was not reopened", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            assert!(
                crashed.elapsed() >= Duration::from_secs(1),
                "the microphone was reopened at once instead of on schedule"
            );
            assert_eq!(script.opens.get(), 2);
            assert_eq!(script.audio.borrow().active.as_deref(), Some("USB Mic"));
            press_audio(&mut script, true).await;
            script.link.send(Control::Cancel);
            script.stop().await;
        })
        .await;
}

/// ALSA reports nothing when `PipeWire` restarts: the stream stays open and silent.
#[tokio::test(start_paused = true)]
async fn a_microphone_that_goes_silent_in_a_capture_is_reopened_and_works_again() {
    use thalvi_desktop::engine::fakes::CueLog;
    use thalvi_desktop::wake::WakeEvent;

    LocalSet::new()
        .run_until(async {
            for dictation in [true, false] {
                let mut script = FedRun::start(false, false);
                yield_until("listening never started", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                assert_eq!(script.opens.get(), 1);
                if dictation {
                    script.server.ready();
                    script.wake.fire(WakeEvent::Capture);
                    let mut heard = [0_i16; thalvi_desktop::frame::FRAME_SAMPLES];
                    heard[1] = 1_500;
                    script.send_frame(&heard);
                } else {
                    press_audio(&mut script, true).await;
                }
                pump_until("the silence did not fail the capture", || {
                    matches!(
                        &*script.status.borrow(),
                        Status::Failed { notice, .. }
                            if notice == "Microphone audio stopped. Nothing was delivered."
                    )
                })
                .await;
                assert!(
                    script.audio.borrow().active.is_none(),
                    "dictation {dictation}: the silent microphone was left open"
                );
                pump_until("the silent microphone was not reopened", || {
                    script.opens.get() == 2 && script.audio.borrow().active.is_some()
                })
                .await;
                assert!(
                    matches!(&*script.status.borrow(), Status::Failed { notice, .. }
                        if notice == "Microphone audio stopped. Nothing was delivered."),
                    "dictation {dictation}: reopening hid what became of the capture"
                );
                let renewed = |script: &FedRun| {
                    let log = script.cues.log();
                    log.iter()
                        .filter(|(_, cue)| *cue == CueLog::Renewed)
                        .count()
                };
                assert_eq!(renewed(&script), 1, "dictation {dictation}: after a loss");

                // The sound system can also restart while the microphone is closed.
                script.link.send(Control::SetListening(false));
                script.link.send(Control::SetListening(true));
                pump_until("listening did not resume", || {
                    script.opens.get() == 3 && matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                assert_eq!(renewed(&script), 2, "dictation {dictation}: after a pause");
                script.stop().await;
            }
        })
        .await;
}

fn assert_single_frame_wav(path: &std::path::Path, sample: i16) {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    assert_eq!(
        &bytes[44..],
        sample
            .to_le_bytes()
            .repeat(thalvi_desktop::frame::FRAME_SAMPLES)
    );
}

/// Presses the audio key and waits until the recording shows whether it will be pasted.
pub(super) async fn press_audio(
    script: &mut FedRun,
    pastes: bool,
) -> thalvi_desktop::hold::KeyBind {
    use thalvi_desktop::hold::{Action, KeyBind, KeyMode, KeyName};

    let audio = KeyBind::new(Action::Audio, KeyMode::Hold, KeyName::f9());
    script.link.hold_input().key(0, &audio, true);
    status_until(&mut script.status, "audio hold", |status| {
        matches!(status,
            Status::RecordingAudio { preview: None, pastes: bound } if *bound == pastes
        )
    })
    .await;
    audio
}

#[tokio::test(start_paused = true)]
async fn held_audio_only_requests_a_preview_when_the_overlay_and_draft_are_visible() {
    LocalSet::new()
        .run_until(async {
            for (show, draft, expected) in [
                (true, true, true),
                (true, false, false),
                (false, true, false),
                (false, false, false),
            ] {
                let mut options = FedOptions::default();
                options.config.overlay = thalvi_desktop::config::OverlayConfig { show, draft };
                let mut script = FedRun::configured(false, false, options);
                yield_until("waiting for the microphone", || script.wake.resets() > 0).await;
                let audio = press_audio(&mut script, true).await;
                assert_eq!(
                    script.server.preview_requested(),
                    expected,
                    "show={show}, draft={draft}"
                );
                script.link.send(Control::Cancel);
                script.link.hold_input().key(0, &audio, false);
                script.stop().await;
            }
        })
        .await;
}

/// A runner whose recognizer is the real [`Chosen`], so preview preparation is exercised.
struct ChosenLab {
    store: thalvi_desktop::models::ModelStore,
    recorder: RefCell<Option<Recorder>>,
    loads: Rc<Cell<u32>>,
    opens: Rc<Cell<u32>>,
    missing: Rc<Cell<bool>>,
    feed: Rc<RefCell<Option<thalvi_desktop::engine::fakes::FrameFeed>>>,
    held_open: Rc<RefCell<Option<oneshot::Receiver<()>>>>,
}

impl Rig for ChosenLab {
    type Recognizer = Chosen;
    type Wake = thalvi_desktop::engine::fakes::FakeWake;
    type Cues = thalvi_desktop::engine::fakes::FakeCuePlayer;
    type Input = LabMic;
    type Host = TestHost;

    async fn load(
        &self,
        config: &DesktopConfig,
        _: &InputGate,
        _: &Arc<Publisher>,
    ) -> Result<Loaded<Self>, Failure> {
        self.loads.set(self.loads.get() + 1);
        let (wake, _) = thalvi_desktop::engine::fakes::FakeWake::new();
        let (cues, _) = thalvi_desktop::engine::fakes::FakeCuePlayer::new();
        let recorder = self
            .recorder
            .borrow_mut()
            .take()
            .expect("the preview test must not rebuild the engine");
        let recognizer = Chosen::new(
            config,
            self.store.clone(),
            ProviderClient::new().unwrap(),
            recorder.metrics(),
            thalvi_desktop::device::Adapters::default(),
            std::path::Path::new("unused"),
        )
        .await;
        Ok(Loaded {
            recognizer,
            wake,
            cues,
            recorder,
            http: ProviderClient::new().unwrap(),
            chat: None,
            local: None,
        })
    }

    fn input(&self, gate: InputGate, device: Option<String>, _: Metrics) -> LabMic {
        LabMic {
            gate,
            opens: Rc::clone(&self.opens),
            missing: Rc::clone(&self.missing),
            selected: device,
            active: None,
            feed: Rc::clone(&self.feed),
            cancel_on_audio_error: None,
            held_open: Rc::clone(&self.held_open),
        }
    }
}

fn preview_events(dir: &std::path::Path, model: &str) -> Vec<serde_json::Value> {
    let Ok(log) = std::fs::read_to_string(dir.join("metrics.jsonl")) else {
        return Vec::new();
    };
    log.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|line| line["event"] == Event::SpeechLoad.name() && line["model"] == model)
        .collect()
}

async fn preview_loads(dir: &std::path::Path, model: &str, expected: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while preview_events(dir, model).len() < expected {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "expected {expected} preview model load(s), saw {}",
            preview_events(dir, model).len()
        );
    });
}

#[tokio::test]
async fn turning_the_overlay_and_draft_on_warms_a_preview_and_turning_them_off_drops_it() {
    LocalSet::new()
        .run_until(async {
            use thalvi_desktop::models::{CatalogSpeech, ModelFiles, ModelStore};

            let dir =
                std::env::temp_dir().join(format!("thalvi-preview-retune-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let models = dir.join("models");
            std::fs::create_dir_all(&models).unwrap();
            let model = CatalogSpeech::ParakeetTdtV3;
            for asset in model.assets().files() {
                std::fs::File::create(models.join(asset.file_name))
                    .unwrap()
                    .set_len(asset.size)
                    .unwrap();
            }
            let metrics = dir.join("metrics");
            let config = DesktopConfig::from_json_str(&format!(
                r#"{{
            "keys":[{{"key":"F10","action":"audio","mode":"hold"}}],
            "overlay":{{"show":false,"draft":false}},
            "recordings":{{"metrics":true}},
            "history":{{"enabled":false}},
            "ending_pause":{{"paste":0}},
            "stt":{{"entries":[
                {{"kind":"realtime","id":"r","name":"Server","active":true,
                  "model":"test","address":"ws://127.0.0.1:1"}},
                {{"kind":"on_device","id":"l","name":"Local","active":false,
                  "model":"{}"}}
            ]}}
        }}"#,
                model.name()
            ))
            .unwrap();
            let recorder = Recorder::in_dir(config.recordings, &metrics).unwrap();
            let loads = Rc::new(Cell::new(0));
            let opens = Rc::new(Cell::new(0));
            let feed = Rc::new(RefCell::new(None));
            let lab = ChosenLab {
                store: ModelStore::in_dir(&models),
                recorder: RefCell::new(Some(recorder)),
                loads: Rc::clone(&loads),
                opens: Rc::clone(&opens),
                missing: Rc::new(Cell::new(false)),
                feed: Rc::clone(&feed),
                held_open: Rc::new(RefCell::new(None)),
            };
            let (link, ends, _) = EngineLink::wire(&config, false);
            let running = tokio::task::spawn_local(ends.run(
                config.clone(),
                false,
                lab,
                Arc::new(Delivery::new(TestHost::default())),
                Arc::new(History::at(dir.join("history.json"))),
                Arc::new(Drafts::default()),
            ));
            let mut status = link.status_updates();
            status_until(&mut status, "listening did not start", |shown| {
                matches!(shown, Status::Listening)
            })
            .await;
            assert_eq!(opens.get(), 1);
            assert_eq!(preview_events(&metrics, model.name()).len(), 0);

            let on = DesktopConfig {
                overlay: thalvi_desktop::config::OverlayConfig {
                    show: true,
                    draft: true,
                },
                ..config.clone()
            };
            link.send(Control::Apply(Box::new(on.clone())));
            preview_loads(&metrics, model.name(), 1).await;
            assert_eq!(loads.get(), 1, "the engine was not rebuilt");
            assert_eq!(opens.get(), 1, "the microphone stayed open");
            assert!(matches!(link.status(), Status::Listening));

            link.send(Control::Apply(Box::new(config)));
            link.send(Control::Apply(Box::new(on)));
            preview_loads(&metrics, model.name(), 2).await;
            assert_eq!(
                loads.get(),
                1,
                "turning the preview off and on did not rebuild"
            );
            assert_eq!(opens.get(), 1, "the microphone stayed open");
            assert!(matches!(link.status(), Status::Listening));

            link.send(Control::Quit);
            tokio::time::timeout(WAIT, running)
                .await
                .expect("the runner did not stop after quit")
                .unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
}

/// Turns automatic paste off, as the Paste recordings switch does, once the runner has it.
async fn paste_off(script: &FedRun) {
    script.link.send(Control::Apply(Box::new(DesktopConfig {
        audio: serde_json::from_str(r#"{"paste": false}"#).unwrap(),
        ..feed_config()
    })));
    script.checkpoint().await;
}

/// The host calls of a tap, a cancel, a busy clipboard, a paste, a lost focus and a copy.
const AUDIO_CALLS: [&str; 9] = [
    "audio_target",
    "audio_target",
    "audio_target",
    "paste_audio",
    "audio_target",
    "paste_audio",
    "audio_target",
    "copy_audio",
    "copy_audio",
];

#[tokio::test(start_paused = true)]
async fn the_audio_key_copies_a_temporary_wav_and_cancel_leaves_the_clipboard_alone() {
    use thalvi_desktop::frame::FRAME_SAMPLES;

    enum Attempt {
        Tap,
        Cancel,
        Busy(oneshot::Receiver<PathBuf>),
        Copied,
        Pasted,
        FocusLost,
    }
    use Attempt::{Busy, Cancel, Copied, FocusLost, Pasted, Tap};

    LocalSet::new()
        .run_until(async {
            let mut script = FedRun::start(false, false);
            yield_until("waiting for the microphone", || script.wake.resets() > 0).await;
            let key = script.link.hold_input();

            let mut copied = Vec::new();
            let (send, rejected) = oneshot::channel();
            *script.audio_fault.lock().unwrap() = Some(AudioFault::Busy(send));
            for attempt in [Tap, Cancel, Busy(rejected), Pasted, FocusLost, Copied] {
                if matches!(attempt, Copied) {
                    paste_off(&script).await;
                }
                let audio = press_audio(&mut script, !matches!(attempt, Copied)).await;
                if matches!(attempt, FocusLost) {
                    *script.audio_fault.lock().unwrap() = Some(AudioFault::FocusLost);
                }
                script.send_frame(&[1234; FRAME_SAMPLES]);
                let held_ms = if matches!(attempt, Tap) { 40 } else { 400 };
                tokio::time::advance(Duration::from_millis(held_ms)).await;
                if matches!(attempt, Cancel) {
                    script.link.send(Control::Cancel);
                }
                key.key(0, &audio, false);
                let expected = match attempt {
                    Tap => {
                        status_until(&mut script.status, "short audio hold", |status| {
                            matches!(status, Status::Failed { notice, .. } if notice.contains("Hold it longer"))
                        })
                        .await;
                        assert_eq!(script.pasted(), Vec::<String>::new());
                        script.link.send(Control::HoldKeyFailed("F8 unavailable".to_owned()));
                        script.checkpoint().await;
                        assert!(matches!(
                            &*script.status.borrow(),
                            Status::Failed { notice, .. } if notice.contains("Hold it longer")
                        ));
                        continue;
                    }
                    Cancel => {
                        status_until(&mut script.status, "pending shortcut warning", |status| {
                            matches!(status, Status::Failed { notice, .. } if notice == "F8 unavailable")
                        })
                        .await;
                        script.link.send(Control::HoldKeyWorks);
                        status_until(&mut script.status, "shortcut recovery", |status| {
                            matches!(status, Status::Listening)
                        })
                        .await;
                        assert_eq!(script.pasted(), Vec::<String>::new());
                        continue;
                    }
                    Busy(mut rejected) => {
                        status_until(&mut script.status, "audio copy failure", |status| {
                            matches!(status, Status::Failed { headline, notice, .. }
                                if headline == "Could not copy audio" && notice == "The clipboard is busy.")
                        })
                        .await;
                        assert!(!rejected.try_recv().unwrap().exists());
                        assert_eq!(script.pasted(), Vec::<String>::new());
                        continue;
                    }
                    Copied => "Audio copied · Ctrl+V to attach within 5 min",
                    Pasted => "Paste requested · Check the app",
                    FocusLost => "Not pasted · Ctrl+V to attach within 5 min",
                };
                status_until(&mut script.status, "audio delivery notice", |status| {
                    matches!(status,
                        Status::Done { target: None, notice, .. } if notice == expected
                    )
                })
                .await;
                let path = PathBuf::from(script.pasted().pop().unwrap());
                assert_single_frame_wav(&path, 1234);
                assert_ne!(copied.last(), Some(&path));
                copied.push(path);
                if copied.len() == 1 {
                    tokio::time::advance(Duration::from_secs(301)).await;
                    yield_until("expired recording", || !copied[0].exists()).await;
                }
            }
            assert_eq!(script.server.calls(), []);
            assert_eq!(
                *script.host_calls.lock().unwrap(),
                AUDIO_CALLS
            );
            script.stop().await;
            assert!(copied.iter().all(|path| !path.exists()));
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_recording_that_loses_its_microphone_is_copied_but_not_pasted_unless_cancelled() {
    use thalvi_desktop::audio::AudioError;
    use thalvi_desktop::frame::FRAME_SAMPLES;

    LocalSet::new()
        .run_until(async {
            let mut script = FedRun::start(false, false);
            yield_until("waiting for the microphone", || script.wake.resets() > 0).await;
            let key = script.link.hold_input();
            for (cancel, busy) in [(true, false), (false, true), (false, false)] {
                let audio = press_audio(&mut script, true).await;
                script.send_frame(&[1234; FRAME_SAMPLES]);
                tokio::time::advance(Duration::from_millis(400)).await;
                let (send, _rejected) = oneshot::channel();
                if busy {
                    *script.audio_fault.lock().unwrap() = Some(AudioFault::Busy(send));
                }
                let opens = script.opens.get();
                script.fail_microphone(AudioError::DeviceLost);
                if cancel {
                    script.link.send(Control::Cancel);
                } else {
                    let (headline, notice, kind) = if busy {
                        ("Could not copy audio", "The clipboard is busy.", FailureKind::Other)
                    } else {
                        (
                            "Microphone disconnected",
                            "The microphone was disconnected. Capture stopped without delivery. The recording is on the clipboard.",
                            FailureKind::Delivery,
                        )
                    };
                    status_until(&mut script.status, "lost microphone notice", |status| {
                        matches!(status, Status::Failed { headline: h, notice: n, kind: k, .. }
                            if h == headline && n == notice && *k == kind)
                    })
                    .await;
                }
                pump_until("the lost microphone was not reopened", || {
                    script.opens.get() > opens && script.audio.borrow().active.is_some()
                })
                .await;
                key.key(0, &audio, false);
                script.checkpoint().await;
                if cancel || busy {
                    assert_eq!(script.pasted(), Vec::<String>::new());
                }
            }
            let kept = script.pasted().pop().unwrap();
            assert_single_frame_wav(std::path::Path::new(&kept), 1234);
            assert_eq!(
                *script.host_calls.lock().unwrap(),
                ["audio_target", "audio_target", "copy_audio", "audio_target", "copy_audio"]
            );
            script.stop().await;
        })
        .await;
}
