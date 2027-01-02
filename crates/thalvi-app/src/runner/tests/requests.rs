//! Tests of controls during and between captures: ending a capture, restarts, and refused hold-key presses.

use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use thalvi_desktop::audio::InputGate;
use thalvi_desktop::capture::EndingPauses;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::draft::Drafts;
use thalvi_desktop::engine::{Engine, EngineState, Parts, WakeTrigger};
use thalvi_desktop::feed::{Clip, Feed, FeedEnd};
use thalvi_desktop::frame::FRAME_SAMPLES;
use thalvi_desktop::hold::{HoldInput, Presses, Refusal};
use thalvi_desktop::metrics::Recorder;
use thalvi_desktop::models::{CatalogSpeech, ListedSpeech};
use thalvi_desktop::recognizer::RecognizerEvent;
use thalvi_desktop::secondary::client::ProviderClient;
use thalvi_desktop::wake::WakeEvent;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::LocalSet;

use super::*;
use crate::runner::requests::{Requests, drive};
use crate::runner::run::{Busy, Flow, Next, answer_restart, next};
use crate::runner::settle::while_delivering;
use crate::status::{Mode, Status};
use crate::update::Stop;

#[test]
fn a_download_a_file_or_an_update_request_during_a_capture_ends_nothing() {
    let mut requests = Requests::default();
    let downloaded = ListedSpeech::Catalog(CatalogSpeech::ALL[0]);
    assert!(!requests.take(Some(Control::ReloadSpeechModel(downloaded))));
    assert_eq!(
        requests.reload,
        Some(downloaded),
        "a finished download is kept for after the capture"
    );

    let (feed, mut ended) = Feed::new(Clip::from_frames(Vec::new()));
    assert!(!requests.take(Some(Control::Feed(feed))));
    assert!(!requests.ended);
    assert_eq!(
        ended.try_recv(),
        Ok(FeedEnd::Refused("Thalvi was busy. Try again in a moment."))
    );

    let (reply, mut answer) = oneshot::channel();
    let restart = Restart::new(|_| panic!("a busy engine saves nothing"), reply);
    assert!(!requests.take(Some(Control::RestartIfIdle(restart))));
    assert!(!requests.ended && !requests.quit);
    assert_eq!(answer.try_recv(), Ok(Stop::Busy));

    let (reply, mut answer) = oneshot::channel();
    assert!(!requests.take(Some(Control::RemoveChat(reply))));
    assert!(!requests.ended && !requests.quit);
    assert_eq!(
        answer.try_recv(),
        Ok(Err(
            "Wait for the current dictation to finish before removing the chat model.".to_owned()
        ))
    );
}

#[tokio::test(start_paused = true)]
async fn a_refused_press_reaches_the_status_without_another_capture() {
    use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeFrames, FakeWake};
    use thalvi_desktop::hold::{Action, KeyBind, KeyMode, KeyName};
    use thalvi_desktop::recognizer::FakeRecognizer;

    LocalSet::new().run_until(async {
        let (out, mut status) = watch::channel(Status::Listening);
        let publisher = Publisher::new(out, EndingPauses::default());
        publisher.mode(Mode::Idle);
        let gate = InputGate::default();
        let (mut frames, _feed) = FakeFrames::new(&gate);
        let (wake, wake_control) = FakeWake::new();
        let (cues, _cue_control) = FakeCuePlayer::new();
        let (recognizer, _server) = FakeRecognizer::new();
        let (input, hold) = HoldInput::new();
        let (mut engine, _) = Engine::new(Parts {
            chat: None,
            recognizer, wake, cues, gate, hold,
            http: ProviderClient::new().unwrap(),
            notice: publisher.notice_sink(),
            status: publisher.status_sink(),
        }, &DesktopConfig::from_json_str("{}").unwrap(), Recorder::disabled());
        let listening = tokio::task::spawn_local(async move { engine.listen(&mut frames).await });
        tokio::time::timeout(Duration::from_secs(5), async {
            while wake_control.resets() == 0 { tokio::task::yield_now().await; }
        }).await.unwrap();
        input.set(true);
        input.set(false);
        tokio::time::timeout(Duration::from_secs(5), status.changed()).await.unwrap().unwrap();
        assert!(matches!(
            &*status.borrow(),
            Status::Failed { notice, headline, .. }
                if notice == Refusal::TooQuick.notice() && headline == Refusal::TooQuick.headline()
        ));
        publisher.mode(Mode::Idle);
        input.key(0, &KeyBind::new(Action::Dictate, KeyMode::Stop, KeyName::f9()), true);
        tokio::time::timeout(Duration::from_secs(5), status.wait_for(|current| matches!(
            current,
            Status::Failed { notice, headline, .. }
                if notice == Refusal::NothingToStop.notice() && headline == Refusal::NothingToStop.headline()
        ))).await.unwrap().unwrap();
        listening.abort();
        let _ = listening.await;

        publisher.mode(Mode::Idle);
        publisher.update(|view| view.engine = EngineState::Capturing {
            committed: "keep speaking".to_owned(), partial: None,
            notice: None,
        });
        publisher.notice_sink()(Refusal::Capturing.notice());
        assert!(matches!(&*status.borrow(), Status::Capturing { committed, .. } if committed == "keep speaking"));
    }).await;
}

/// A capture that, like the engine's, forgets cancels sent before it starts and ends on the
/// next one.
async fn capture(cancels: &watch::Sender<u64>, started: &Cell<bool>) -> &'static str {
    let mut cancelled = cancels.subscribe();
    cancelled.borrow_and_update();
    started.set(true);
    let _ = cancelled.changed().await;
    "cancelled"
}

/// Runs `drive` after sending `before` and, once the capture runs, `during`.
async fn run(before: Vec<Control>, during: Vec<Control>) -> (Option<&'static str>, Requests, bool) {
    let (sender, mut control) = mpsc::unbounded_channel();
    let (cancels, _) = watch::channel(0_u64);
    let started = Cell::new(false);
    let mut requests = Requests::default();
    for message in before {
        sender.send(message).unwrap();
    }
    let driven = drive(
        capture(&cancels, &started),
        &mut control,
        || {
            cancels.send_modify(|count| *count += 1);
        },
        &mut requests,
    );
    let sending = async {
        tokio::task::yield_now().await;
        for message in during {
            sender.send(message).unwrap();
        }
    };
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(driven, sending)
    })
    .await
    .expect("the capture was never cancelled");
    (outcome, requests, started.get())
}

#[tokio::test(start_paused = true)]
async fn a_control_ends_the_capture_before_it_starts_or_cancels_it_during() {
    for during in [false, true] {
        for (control, quit, listening_off) in [
            (Control::Quit, true, false),
            (Control::Cancel, false, false),
            (Control::SetListening(false), false, true),
            (Control::ToggleListening, false, true),
        ] {
            let label = format!("{control:?} during {during}");
            let (outcome, requests, started) = if during {
                run(vec![], vec![control]).await
            } else {
                run(vec![control], vec![]).await
            };
            assert_eq!(outcome, during.then_some("cancelled"), "{label}");
            assert_eq!(started, during, "{label}");
            assert_eq!(requests.quit, quit, "{label}");
            assert_eq!(requests.listening_off, listening_off, "{label}");
        }
    }
}

/// What an engine answers to a request to stop for an update, whether it quits, and what the
/// request saved for the next start.
fn restart_answer(paused: bool, busy: Busy, save_fails: bool) -> (Stop, bool, Vec<bool>) {
    let saved = Arc::new(Mutex::new(Vec::new()));
    let (reply, mut answer) = oneshot::channel();
    let restart = Restart::new(
        {
            let saved = Arc::clone(&saved);
            move |paused| {
                saved.lock().unwrap().push(paused);
                if save_fails {
                    Err(Stop::Refused(
                        "The restart note could not be saved.".to_owned(),
                    ))
                } else {
                    Ok(())
                }
            }
        },
        reply,
    );
    let flow = answer_restart(restart, paused, busy);
    let saved = saved.lock().unwrap().clone();
    (
        answer.try_recv().unwrap(),
        matches!(flow, Flow::Quit),
        saved,
    )
}

#[test]
fn only_an_idle_engine_stops_for_an_update_after_saving_whether_it_was_paused() {
    let refused = || Stop::Refused("The restart note could not be saved.".to_owned());
    let idle = Busy::default();
    let held = Busy { held: true, ..idle };
    let fed = Busy {
        feeding: true,
        ..idle
    };
    let downloading = Busy {
        downloading: true,
        ..idle
    };
    for (paused, busy, save_fails, answer, quits, saved) in [
        (false, idle, false, Stop::Stopped, true, vec![false]),
        (true, idle, false, Stop::Stopped, true, vec![true]),
        (false, held, false, Stop::Busy, false, vec![]),
        (true, fed, false, Stop::Busy, false, vec![]),
        (false, downloading, false, Stop::Busy, false, vec![]),
        (false, idle, true, refused(), false, vec![false]),
    ] {
        assert_eq!(
            restart_answer(paused, busy, save_fails),
            (answer, quits, saved),
            "paused {paused}, {busy:?}, save fails {save_fails}"
        );
    }
}

#[test]
fn desktop_only_settings_and_the_wake_switch_do_not_rebuild_the_engine() {
    let old = DesktopConfig::from_json_str("{}").unwrap();
    for (change, rebuilds) in [
        ("{}", false),
        // The runner reopens a newly chosen microphone itself.
        (r#"{"microphone": "USB Mic"}"#, false),
        (r#"{"recordings": {"text": true}}"#, false),
        (r#"{"update_channel": "development"}"#, false),
        (r#"{"desktop_control": true}"#, false),
        (r#"{"desktop_control": true, "control_key": "F8"}"#, false),
        (r#"{"history": {"enabled": false}}"#, false),
        (r#"{"look": "neon"}"#, false),
        (r#"{"stt": {"unload_after_minutes": 15}}"#, false),
        (r#"{"start_at_login": true}"#, false),
        (r#"{"show_in_menu": true}"#, false),
        (r#"{"color_scheme": "dark"}"#, false),
        (r#"{"overlay": {"show": false}}"#, false),
        (r#"{"overlay": {"draft": false}}"#, false),
        (r#"{"audio": {"paste": false, "skip": ["kitty"]}}"#, false),
        (
            r#"{"history": {"limit": 5}, "recordings": {"audio": true}}"#,
            false,
        ),
        (r#"{"history": {"limit": 5}, "look": "neon"}"#, false),
        // The wake switch is a retune: the model stays loaded and the microphone open.
        (r#"{"wake": {"enabled": false}}"#, false),
        (r#"{"wake": {"enabled": false}, "look": "neon"}"#, false),
        (r#"{"wake": {"capture": {"model": "hey_jarvis"}}}"#, true),
        (r#"{"ending_pause": {"paste": 1.0}}"#, true),
        (
            r#"{"wake": {"enabled": false}, "ending_pause": {"paste": 1.0}}"#,
            true,
        ),
        (
            r#"{"history": {"limit": 5}, "ending_pause": {"paste": 1.0}}"#,
            true,
        ),
    ] {
        let new = DesktopConfig::from_json_str(change).unwrap();
        assert_eq!(needs_rebuild(&old, &new), rebuilds, "{change}");
    }
    let with = |prompt: &str| {
        DesktopConfig::from_json_str(&format!(
            r#"{{"writing": {{"url": "http://127.0.0.1:9/v1", "model": "m", "openings": [{{"phrase": "write me an email", "prompt": "{prompt}"}}]}}}}"#
        ))
        .unwrap()
    };
    assert!(
        needs_rebuild(&with("Old."), &with("New.")),
        "changed writing openings"
    );
}

#[tokio::test(start_paused = true)]
async fn the_microphone_is_reopened_when_its_time_comes_unless_a_control_comes_first() {
    let (sender, mut control) = mpsc::unbounded_channel();
    let started = tokio::time::Instant::now();
    let due = Some(started + Duration::from_secs(2));

    let (input, state) = HoldInput::new();
    let mut key = Presses::new(state);
    let pressing = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        input.set(true);
    };
    let (pressed, ()) = tokio::join!(next(&mut control, &mut key, due), pressing);
    assert!(matches!(pressed, Next::Key));
    key.skip();
    let reopen = tokio::time::timeout(Duration::from_secs(10), next(&mut control, &mut key, due))
        .await
        .expect("the microphone was never reopened");
    assert!(matches!(reopen, Next::Reopen));
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(2),
        "a hold key press does not put the reopen off"
    );

    sender.send(Control::Quit).unwrap();
    let later = Some(started + Duration::from_secs(4));
    let quit = next(&mut control, &mut key, later).await;
    assert!(matches!(quit, Next::Control(Some(Control::Quit))));
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(2),
        "a control does not wait"
    );

    let waiting =
        tokio::time::timeout(Duration::from_secs(60), next(&mut control, &mut key, None)).await;
    assert!(
        waiting.is_err(),
        "without a retry only a control ends the wait"
    );
}

#[tokio::test(start_paused = true)]
async fn a_press_of_the_hold_key_wakes_the_wait_that_refuses_it_but_a_release_does_not() {
    let (_sender, mut control) = mpsc::unbounded_channel();
    let (input, state) = HoldInput::new();
    let mut key = Presses::new(state);
    input.set(true);
    let pressed =
        tokio::time::timeout(Duration::from_secs(60), next(&mut control, &mut key, None)).await;
    assert!(matches!(pressed, Ok(Next::Key)), "a press wakes the wait");
    assert_eq!(key.take().map(|press| press.number), Some(1));
    input.set(true);
    input.set(false);
    let released =
        tokio::time::timeout(Duration::from_secs(60), next(&mut control, &mut key, None)).await;
    assert!(
        matches!(released, Ok(Next::Key)),
        "a release wakes the wait too"
    );
    assert!(key.take().is_none(), "but it is no press to refuse");
}

#[tokio::test(start_paused = true)]
async fn each_press_while_a_delivery_runs_is_refused_once_and_a_repeat_or_earlier_press_is_not() {
    let (input, state) = HoldInput::new();
    let mut key = Presses::new(state);
    // Pressed during the capture: the engine's, not a refusal.
    input.set(true);
    key.skip();
    let refused = Cell::new(0);
    let delivery = async {
        input.set(true);
        tokio::task::yield_now().await;
        input.set(false);
        tokio::task::yield_now().await;
        input.set(true);
        input.set(true);
        tokio::task::yield_now().await;
        "delivered"
    };
    // The held key is released first, so the next press is new.
    input.set(false);
    let outcome = while_delivering(delivery, &mut key, |refusal, count| {
        assert_eq!(refusal, Refusal::Delivering);
        refused.set(refused.get() + count);
    })
    .await;
    assert_eq!(outcome, "delivered");
    assert_eq!(refused.get(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_press_refused_after_a_rebuild_does_not_dictate_later_but_a_fresh_press_does() {
    use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeFrames, FakeWake};
    use thalvi_desktop::recognizer::FakeRecognizer;

    LocalSet::new()
        .run_until(async {
            let (out, _status) = watch::channel(Status::Listening);
            let publisher = Publisher::new(out, EndingPauses::default());
            let gate = InputGate::default();
            let (mut frames, _feed) = FakeFrames::new(&gate);
            let (wake, wake_control) = FakeWake::new();
            let (cues, _cue_control) = FakeCuePlayer::new();
            let (recognizer, _server) = FakeRecognizer::new();
            let (input, hold) = HoldInput::new();
            let key = hold.clone();
            let (mut engine, _) = Engine::new(
                Parts {
                    chat: None,
                    recognizer,
                    wake,
                    cues,
                    gate,
                    hold,
                    http: ProviderClient::new().unwrap(),
                    notice: publisher.notice_sink(),
                    status: publisher.status_sink(),
                },
                &DesktopConfig::from_json_str("{}").unwrap(),
                Recorder::disabled(),
            );

            let mut presses = Presses::new(key);
            presses.skip();
            input.set(true);
            assert_eq!(
                pressed(&mut presses),
                1,
                "the press during the rebuild is refused"
            );
            engine.resume_listening(presses);

            let listening =
                tokio::task::spawn_local(async move { engine.listen(&mut frames).await });
            tokio::time::timeout(Duration::from_secs(5), async {
                while wake_control.resets() == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            assert!(
                !listening.is_finished(),
                "the refused press must not start a dictation"
            );

            input.set(false);
            input.set(true);
            let trigger = tokio::time::timeout(Duration::from_secs(5), listening)
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(trigger, Ok(WakeTrigger::Key)),
                "a fresh press dictates"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_press_and_release_during_a_delivery_is_refused_not_lost() {
    let (input, state) = HoldInput::new();
    let mut key = Presses::new(state);
    key.skip();
    let refused = Cell::new(0);
    let delivery = async {
        // Both land before the delivery wait looks at the key.
        input.set(true);
        input.set(false);
        tokio::task::yield_now().await;
        "delivered"
    };
    while_delivering(delivery, &mut key, |refusal, count| {
        assert_eq!(refusal, Refusal::Delivering);
        refused.set(refused.get() + count);
    })
    .await;
    assert_eq!(refused.get(), 1);
    assert_eq!(key.take_lost(), 0, "it was counted once, not left over");
}

#[tokio::test(start_paused = true)]
async fn a_cancel_that_arrives_as_the_capture_finishes_keeps_its_outcome_from_delivery() {
    let config = DesktopConfig::from_json_str("{}").unwrap();
    for (control, delivered) in [
        (None, true),
        (Some(Control::Apply(Box::new(config))), true),
        (Some(Control::SetListening(true)), true),
        (Some(Control::Cancel), false),
        (Some(Control::SetListening(false)), false),
        (Some(Control::ToggleListening), false),
        (Some(Control::Quit), false),
    ] {
        let label = format!("{control:?}");
        let (sender, mut control_rx) = mpsc::unbounded_channel();
        let mut requests = Requests::default();
        // The capture finishes on its second poll, after the control was sent.
        let finishing = async {
            tokio::task::yield_now().await;
            "accepted"
        };
        let cancel = || assert!(!delivered, "{label}: nothing asked to cancel");
        let driven = drive(finishing, &mut control_rx, cancel, &mut requests);
        let sending = async {
            if let Some(control) = control {
                sender.send(control).unwrap();
            }
        };
        let (outcome, ()) = tokio::join!(driven, sending);
        assert_eq!(outcome, Some("accepted"), "{label}: the outcome is kept");
        assert_eq!(requests.ended, !delivered, "{label}");
    }
}

/// Runs `drive` over a capture that, once running, waits for `release` before it finishes
/// as accepted: like the engine closing its recognizer after the accepted cue. `during` is
/// sent once the capture runs, and `release` follows once the first ending control among
/// them was consumed.
async fn consumed_while_closing(during: Vec<Control>) -> (Option<&'static str>, Requests) {
    let (sender, mut control) = mpsc::unbounded_channel();
    let (entered_tx, entered) = tokio::sync::oneshot::channel();
    let (consumed_tx, consumed) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel();
    let consumed_tx = std::sync::Mutex::new(Some(consumed_tx));
    let mut requests = Requests::default();
    let capture = async {
        entered_tx.send(()).unwrap();
        released.await.unwrap();
        "accepted"
    };
    let driven = drive(
        capture,
        &mut control,
        || {
            if let Some(consumed) = consumed_tx.lock().unwrap().take() {
                consumed.send(()).unwrap();
            }
        },
        &mut requests,
    );
    let ordering = async {
        entered.await.unwrap();
        for message in during {
            sender.send(message).unwrap();
        }
        consumed.await.unwrap();
        release.send(()).unwrap();
        // Disconnecting is a Quit of its own; keep the channel open until `drive` is done.
        sender
    };
    let (outcome, _sender) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(driven, ordering)
    })
    .await
    .expect("the capture never finished");
    (outcome, requests)
}

#[tokio::test(start_paused = true)]
async fn an_ending_control_consumed_before_the_capture_finishes_still_keeps_it_from_the_host() {
    // (what was sent while the capture ran, quit, the latest listening request is off)
    for (during, quit, listening_off) in [
        (vec![Control::Cancel], false, false),
        (vec![Control::SetListening(false)], false, true),
        (vec![Control::ToggleListening], false, true),
        (vec![Control::Quit], true, false),
        // Resuming changes what listening does next, not what became of this capture.
        (
            vec![Control::SetListening(false), Control::SetListening(true)],
            false,
            false,
        ),
        (
            vec![Control::ToggleListening, Control::ToggleListening],
            false,
            false,
        ),
        (
            vec![Control::Cancel, Control::SetListening(false)],
            false,
            true,
        ),
    ] {
        let label = format!("{during:?}");
        let (outcome, requests) = consumed_while_closing(during).await;
        assert_eq!(outcome, Some("accepted"), "{label}: its text is kept");
        assert!(requests.ended, "{label}");
        assert_eq!(requests.quit, quit, "{label}");
        assert_eq!(requests.listening_off, listening_off, "{label}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_latest_listening_request_wins_and_settings_wait_for_the_end() {
    let config = DesktopConfig::from_json_str("{}").unwrap();
    let (outcome, requests, _) = run(
        vec![],
        vec![
            Control::SetListening(false),
            Control::Apply(Box::new(config.clone())),
            Control::SetListening(true),
        ],
    )
    .await;
    assert_eq!(outcome, Some("cancelled"));
    assert!(!requests.listening_off, "the later resume is the request");
    assert_eq!(requests.pending, Some(config));

    let (_, requests, _) = run(
        vec![],
        vec![Control::SetListening(true), Control::SetListening(false)],
    )
    .await;
    assert!(requests.listening_off);
}

#[tokio::test(start_paused = true)]
async fn a_second_toggle_changes_the_intent_without_reviving_a_cancelled_capture() {
    // Both toggles land before the capture starts: nothing starts, and the intent is on again.
    let (outcome, requests, started) = run(
        vec![Control::ToggleListening, Control::ToggleListening],
        vec![],
    )
    .await;
    assert_eq!(outcome, None, "a cancelled capture delivers nothing");
    assert!(!started);
    assert!(
        !requests.listening_off,
        "the second toggle is the latest intent"
    );

    // Both toggles land during the capture: the first cancels it, the second only
    // changes the intent, so the cancelled outcome still is not a delivery to resume.
    let (outcome, requests, started) = run(
        vec![],
        vec![Control::ToggleListening, Control::ToggleListening],
    )
    .await;
    assert_eq!(outcome, Some("cancelled"));
    assert!(started);
    assert!(!requests.listening_off);

    let (outcome, requests, _) = run(vec![], vec![Control::ToggleListening]).await;
    assert_eq!(outcome, Some("cancelled"));
    assert!(requests.listening_off, "one toggle during a capture pauses");
}

#[tokio::test]
async fn a_cancel_or_a_lock_while_the_words_are_written_reaches_the_writing_and_pastes_nothing() {
    LocalSet::new()
        .run_until(async {
            for locks in [false, true] {
                // Connections wait in its queue, so the writing model never answers.
                #[expect(clippy::disallowed_methods, reason = "the test keeps it open")]
                let model = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let config = serde_json::json!({
                    "ending_pause": {"paste": 0},
                    "history": {"enabled": false},
                    "writing": {
                        "url": format!("http://{}/v1", model.local_addr().unwrap()),
                        "model": "m",
                    },
                });
                let drafts = Arc::new(Drafts::default());
                let mut script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        config: DesktopConfig::from_json_str(&config.to_string()).unwrap(),
                        drafts: Arc::clone(&drafts),
                        ..FedOptions::default()
                    },
                );
                yield_until("listening never started", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                let key = script.link.hold_input();
                script.server.ready();
                script.wake.fire(WakeEvent::Capture);
                script.send_frame(&[1_500; FRAME_SAMPLES]);
                script.server.emit(Ok(RecognizerEvent::Final(
                    "tell Anna I'm late write that out".into(),
                )));
                status_until(&mut script.status, "nothing was written", |status| {
                    matches!(status, Status::Writing { .. })
                })
                .await;
                key.set(true);
                key.set(false);
                if locks {
                    script.link.screen_lock()(true);
                    status_until(&mut script.status, "the writing went on", |status| {
                        matches!(status, Status::Listening)
                    })
                    .await;
                    script.link.screen_lock()(false);
                } else {
                    script.link.send(Control::Cancel);
                }
                let headline = if locks {
                    "Stopped: you locked your screen"
                } else {
                    Refusal::Capturing.headline()
                };
                status_until(
                    &mut script.status,
                    "the end was not told",
                    |status| matches!(status, Status::Failed { headline: told, .. } if told == headline),
                )
                .await;
                let kept = drafts.view().expect("the words were lost");
                assert_eq!(kept.original, "tell Anna I'm late");
                assert_eq!(script.pasted(), Vec::<String>::new());
                assert!(!script.host_calls.lock().unwrap().contains(&"deliver"));
                script.stop().await;
            }
        })
        .await;
}
