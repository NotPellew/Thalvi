//! Tests of clips fed in place of the microphone, from the wake to the delivery.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use thalvi_desktop::capture::{CaptureRoute, EndingPauses};
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::feed::{Clip, Feed, FeedEnd};
use thalvi_desktop::recognizer::{RecognizerError, SpeechSource};
use tokio::sync::{oneshot, watch};
use tokio::task::LocalSet;

use super::*;
use crate::status::Status;

pub(super) fn spoken_clip() -> Clip {
    use thalvi_desktop::frame::FRAME_SAMPLES;
    let mut frames = Vec::new();
    for n in 0..8 {
        let mut frame = [0_i16; FRAME_SAMPLES];
        if n < 8 {
            for (i, sample) in frame.iter_mut().enumerate() {
                let phase = (n * FRAME_SAMPLES + i) % 114;
                let slope = if phase < 28 {
                    i32::try_from(phase).unwrap() * 80
                } else if phase < 57 {
                    i32::try_from(57 - phase).unwrap() * 80
                } else if phase < 85 {
                    -i32::try_from(phase - 57).unwrap() * 80
                } else {
                    -i32::try_from(114 - phase).unwrap() * 80
                };
                *sample = i16::try_from(slope).unwrap();
            }
        }
        frames.push(frame);
    }
    Clip::from_frames(frames)
}

async fn feed_result(mut ended: oneshot::Receiver<FeedEnd>) -> FeedEnd {
    for _ in 0..50 {
        match ended.try_recv() {
            Ok(end) => return end,
            Err(oneshot::error::TryRecvError::Empty) => {}
            Err(oneshot::error::TryRecvError::Closed) => return FeedEnd::Cancelled,
        }
        tokio::task::yield_now().await;
    }
    panic!("the feed did not finish");
}

/// `Ok` once a file is playing. `Err` is how a feed that never started ended.
async fn feed_started(
    ended: &mut oneshot::Receiver<FeedEnd>,
    feeding: &watch::Receiver<bool>,
) -> Result<(), FeedEnd> {
    for _ in 0..50 {
        if *feeding.borrow() {
            return Ok(());
        }
        match ended.try_recv() {
            Ok(end) => return Err(end),
            Err(oneshot::error::TryRecvError::Empty) => {}
            Err(oneshot::error::TryRecvError::Closed) => return Err(FeedEnd::Cancelled),
        }
        tokio::task::yield_now().await;
    }
    panic!("the feed neither started nor finished");
}

async fn capture_started(script: &mut FedRun) {
    tokio::time::timeout(
        Duration::from_secs(3),
        script
            .status
            .wait_for(|status| matches!(status, Status::Capturing { .. })),
    )
    .await
    .expect("the file never started a capture")
    .expect("the runner stopped");
    assert!(
        *script.feeding.borrow(),
        "capture did not start during the file"
    );
}

async fn deliver(script: &mut FedRun) {
    use thalvi_desktop::recognizer::RecognizerEvent;

    let prior_pastes = script.pasted().len();
    script.server.ready();
    script.wake.fire();
    let (feed, mut ended) = Feed::new(spoken_clip());
    script.link.send(Control::Feed(feed));
    feed_started(&mut ended, &script.feeding)
        .await
        .unwrap_or_else(|end| panic!("the file was refused: {end:?}"));
    capture_started(script).await;
    script
        .server
        .emit(Ok(RecognizerEvent::Final("Hello paste that".into())));
    pump_until("the file was not delivered", || {
        script.pasted().len() > prior_pastes
    })
    .await;
    pump_until("the file did not finish", || {
        matches!(
            ended.try_recv(),
            Ok(FeedEnd::Played) | Err(oneshot::error::TryRecvError::Closed)
        )
    })
    .await;
}

async fn pasted_twice(mut script: FedRun, mut ended: oneshot::Receiver<FeedEnd>, label: &str) {
    script
        .server
        .emit(Ok(thalvi_desktop::recognizer::RecognizerEvent::Final(
            "Hello paste that".into(),
        )));
    pump_until(&format!("{label}: nothing was pasted"), || {
        script.pasted() == ["Hello"]
    })
    .await;
    pump_until(
        &format!("{label}: the microphone error did not return"),
        || script.missing_mic() && !*script.feeding.borrow(),
    )
    .await;
    assert!(script.audio.borrow().active.is_none(), "{label}");
    assert!(
        matches!(ended.try_recv(), Ok(FeedEnd::Played)),
        "{label}: {:?}",
        ended.try_recv()
    );
    // The same path accepts another file once the first has released.
    script.server.connect_again();
    deliver(&mut script).await;
    assert_eq!(script.pasted(), ["Hello", " Hello"], "{label}");
    pump_until(
        &format!("{label}: the microphone error did not return"),
        || script.missing_mic() && !*script.feeding.borrow(),
    )
    .await;
    assert!(script.audio.borrow().active.is_none(), "{label}");
    let opens = script.opens.get();
    tokio::time::advance(crate::runner::run::backoff(u32::MAX)).await;
    yield_until(&format!("{label}: the microphone was not retried"), || {
        script.opens.get() > opens
    })
    .await;
    assert_eq!(script.opens.get(), opens + 1, "{label}");
    script.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_fed_hold_announces_finishing_once_at_release_then_where_the_words_went() {
    use thalvi_desktop::recognizer::RecognizerEvent;

    use crate::announcement::tests::Spoken;

    for buffered in [true, false] {
        LocalSet::new()
            .run_until(async {
                let spoken = Spoken::default();
                let mut script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        announcer: Some(Arc::new(spoken.clone())),
                        ..FedOptions::default()
                    },
                );
                yield_until("listening never started", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                script.server.ready();
                if buffered {
                    script.server.buffer_audio();
                } else {
                    script.server.flushes_on_end();
                }
                let (feed, mut ended) = Feed::new(spoken_clip());
                script.link.send(Control::Feed(feed));
                feed_started(&mut ended, &script.feeding)
                    .await
                    .unwrap_or_else(|end| panic!("the file was refused: {end:?}"));
                let key = script.link.hold_input();
                key.set(true);
                capture_started(&mut script).await;
                assert!(
                    spoken.said().is_empty(),
                    "a screen reader spoke during the capture: {:?}",
                    spoken.said()
                );
                script.link.command.enable(true);
                script.link.command.press().unwrap();
                // The words are recognized the moment the key comes up: delivery follows at once.
                // Step the paused clock so the fed clip's three voice frames all arrive.
                for _ in 0..8 {
                    tokio::time::advance(Duration::from_millis(80)).await;
                    tokio::task::yield_now().await;
                }
                key.set(false);
                script
                    .server
                    .emit(Ok(RecognizerEvent::Final("Hello".into())));
                if !buffered {
                    script.server.emit(Ok(RecognizerEvent::Ended));
                }
                pump_until("the hold was not pasted", || script.pasted() == ["Hello"]).await;
                status_until(&mut script.status, "the delivery was not shown", |status| {
                    matches!(status, Status::Done { .. })
                })
                .await;
                assert!(matches!(script.link.status(), Status::Done { notice, .. }
                    if notice.contains(thalvi_desktop::hold::Refusal::Capturing.notice())));
                assert_eq!(
                    spoken.said(),
                    [
                        "Finishing",
                        "Sent to Editor. A dictation is already running, so pressing the key started nothing.",
                    ],
                    "buffered: {buffered}"
                );
                script.stop().await;
            })
            .await;
    }
}

/// Starts a file's capture and fails it with a recognizer that cannot keep up.
async fn cant_keep_up(script: &mut FedRun, model: &str) {
    let error = RecognizerError::Behind {
        model: model.to_owned(),
        lag: Duration::from_secs(4),
    };
    fail_capture(script, error).await;
}

/// Starts a file's capture and ends it with the recognizer's `error`.
async fn fail_capture(script: &mut FedRun, error: RecognizerError) {
    script.server.ready();
    script.wake.fire();
    let (feed, mut ended) = Feed::new(spoken_clip());
    script.link.send(Control::Feed(feed));
    feed_started(&mut ended, &script.feeding)
        .await
        .unwrap_or_else(|end| panic!("the file was refused: {end:?}"));
    capture_started(script).await;
    script.server.emit(Err(error));
    pump_until("the failure did not show", || {
        matches!(&*script.status.borrow(), Status::Failed { .. })
    })
    .await;
    pump_until("the failed file did not finish", || {
        !*script.feeding.borrow()
    })
    .await;
}

/// The test reads what it printed from a second run of itself, which `THALVI_PRINT_TEST` marks.
#[tokio::test(start_paused = true)]
async fn text_from_outside_is_printed_without_acting_in_the_terminal() {
    const TEST: &str =
        "runner::tests::fed::text_from_outside_is_printed_without_acting_in_the_terminal";

    if std::env::var_os("THALVI_PRINT_TEST").is_some() {
        crate::app::log_to_stderr();
        let error = "Portal \x1b[2J \u{9b}31m over\rwritten";
        tracing::warn!(%error, "No window: {error}");
        LocalSet::new()
            .run_until(async {
                let config = DesktopConfig::from_json_str(
                    r#"{"stt":{"entries":[{"kind":"realtime","id":"r","name":"Named \u001b[2J","active":true,"address":"ws://127.0.0.1:1","model":"test"}]},"history":{"enabled":false}}"#,
                )
                .unwrap();
                let options = FedOptions {
                    config,
                    ..FedOptions::default()
                };
                let mut script = FedRun::configured(false, false, options);
                yield_until("listening did not start", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                let (out, _status) = watch::channel(Status::Paused);
                let publisher = Arc::new(Publisher::new(out, EndingPauses::default()));
                loading::fail_to_load(&publisher, "Not loaded \x1b[2J").await;
                publisher.notice_sink()("Not written \x1b[2J");
                let error = RecognizerError::Reported {
                    speech: SpeechSource::direct("Büro", "ws://127.0.0.1:9".to_owned()),
                    message: "Key \"a\\b\" expired.\nThalvi: Listening\n\tRenew it → now. \
                        \x1b[2J \x1b]52;c;aGk=\x07 \u{9b}31m \x7f \x08 over\rwritten"
                        .to_owned(),
                };
                fail_capture(&mut script, error).await;
                script.stop().await;
            })
            .await;
        return;
    }

    let ran = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env("THALVI_PRINT_TEST", "1")
        .env("RUST_LOG", "warn")
        .output()
        .unwrap();
    let printed = String::from_utf8(ran.stdout).unwrap();
    assert!(ran.status.success(), "{printed:?}");
    let expected = "The speech server \"Büro\" at ws://127.0.0.1:9 reported a problem: \
        Key \"a\\b\" expired.\n  Thalvi: Listening\n  \tRenew it → now. \
        \\u{1b}[2J \\u{1b}]52;c;aGk=\\u{7} \\u{9b}31m \\u{7f} \\u{8} over\\rwritten\n";
    assert!(printed.contains(expected), "{printed:?}");
    assert_eq!(printed.matches("expired.").count(), 1, "{printed:?}");
    for text in ["Named", "Not loaded", "Not written"] {
        let expected = format!("{text} \\u{{1b}}[2J");
        assert!(printed.contains(&expected), "{text}: {printed:?}");
    }
    assert!(!printed.contains('\x1b'), "{printed:?}");

    let logged = String::from_utf8(ran.stderr).unwrap();
    let expected = ": No window: Portal \\x1b[2J \\u{9b}31m over\\rwritten \
        error=Portal \\u{1b}[2J \\u{9b}31m over\\rwritten\n";
    assert!(logged.contains(expected), "{logged:?}");
}

/// The status as the UI and `ctl state` read it.
fn status_json(script: &FedRun) -> Value {
    serde_json::to_value(&*script.status.borrow()).expect("the status serializes")
}

/// What the user does after a model that cannot keep up offers a lighter one.
#[derive(Clone, Copy, Debug)]
enum AfterOffer {
    NextCapture,
    Dismiss,
    SwitchFails,
}

#[tokio::test(start_paused = true)]
async fn a_nemotron_that_cannot_keep_up_offers_parakeet_until_a_capture_succeeds_or_the_notice_is_dismissed()
 {
    for after in [
        AfterOffer::NextCapture,
        AfterOffer::Dismiss,
        AfterOffer::SwitchFails,
    ] {
        LocalSet::new()
            .run_until(async {
                let mut script = FedRun::start(false, false);
                yield_until("listening did not start", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                cant_keep_up(&mut script, "Nemotron Streaming").await;
                let failed = status_json(&script);
                assert_eq!(
                    failed["offer"],
                    json!({"name": "parakeet_tdt_v3", "title": "Parakeet TDT v3"}),
                    "{after:?}: the offer names the lighter model: {failed}"
                );
                assert_eq!(
                    failed["notice"],
                    json!("This computer can't keep up with Nemotron Streaming. Nothing was delivered."),
                    "{after:?}: a model with a lighter one is offered without the server hint"
                );
                match after {
                    AfterOffer::NextCapture => {
                        script.server.connect_again();
                        deliver(&mut script).await;
                        let delivered = status_json(&script);
                        assert!(
                            delivered["offer"].is_null(),
                            "a later capture that succeeds takes the offer away: {delivered}"
                        );
                    }
                    AfterOffer::Dismiss => {
                        script.link.send(Control::DismissError);
                        status_until(
                            &mut script.status,
                            "the offer stayed after dismiss",
                            |shown| matches!(shown, Status::Failed { offer: None, .. }),
                        )
                        .await;
                        let dismissed = status_json(&script);
                        assert_eq!(dismissed["notice"], failed["notice"], "the failure stays");
                        assert!(
                            dismissed["offer"].is_null(),
                            "the offer is gone: {dismissed}"
                        );
                    }
                    AfterOffer::SwitchFails => {
                        let notice = "Could not download the speech model. Check the internet connection and try again.";
                        script.link.send(Control::OfferFailed(notice.to_owned()));
                        status_until(&mut script.status, "the switch failure did not show", |shown| {
                            matches!(shown, Status::Failed { notice: shown_notice, .. } if shown_notice == notice)
                        })
                        .await;
                        let switch_failed = status_json(&script);
                        assert_eq!(switch_failed["notice"], json!(notice));
                        assert_eq!(
                            switch_failed["offer"]["name"],
                            json!("parakeet_tdt_v3"),
                            "the offer stays so the switch can be tried again: {switch_failed}"
                        );
                    }
                }
                script.stop().await;
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_parakeet_that_cannot_keep_up_offers_nothing_and_points_to_a_server_recognizer() {
    LocalSet::new()
        .run_until(async {
            let config = DesktopConfig::from_json_str(
                r#"{"stt":{"entries":[{"kind":"on_device","id":"dev","name":"On this computer","active":true,"model":"parakeet_tdt_v3"}]},"history":{"enabled":false},"ending_pause":{"paste":0}}"#,
            )
            .unwrap();
            let mut script = FedRun::configured(
                false,
                false,
                FedOptions {
                    config,
                    ..FedOptions::default()
                },
            );
            yield_until("listening did not start", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            cant_keep_up(&mut script, "Parakeet TDT v3").await;
            let failed = status_json(&script);
            script.stop().await;
            assert!(failed["offer"].is_null(), "no lighter model is offered: {failed}");
            assert_eq!(
                failed["notice"],
                json!("This computer can't keep up with Parakeet TDT v3. Nothing was delivered. Pick a server recognizer in Settings → Speech & spelling."),
                "the notice says where to go next"
            );
        })
        .await;
}

#[derive(Clone, Copy)]
enum FeedStop {
    Deliver,
    Cancel,
    CancelAfterPartial,
    Pause,
    Quit,
}

async fn cancel_feed(
    mut script: FedRun,
    ended: oneshot::Receiver<FeedEnd>,
    label: &str,
    after_partial: bool,
) {
    use thalvi_desktop::recognizer::RecognizerEvent;
    if after_partial {
        script
            .server
            .emit(Ok(RecognizerEvent::Partial("hello".to_owned())));
        status_until(
            &mut script.status,
            "the live partial did not show",
            |status| matches!(status, Status::Capturing { partial, .. } if partial.as_deref() == Some("hello")),
        )
        .await;
    }
    script.link.send(Control::Cancel);
    let end = tokio::time::timeout(Duration::from_secs(3), ended)
        .await
        .expect("cancel: the file kept playing")
        .expect("cancel: the file lost its reply");
    assert_eq!(end, FeedEnd::Cancelled, "{label}");
    pump_until(
        &format!("{label}: the microphone error did not return"),
        || script.missing_mic(),
    )
    .await;
    let texts = Arc::clone(&script.texts);
    let host_calls = Arc::clone(&script.host_calls);
    script.stop().await;
    assert!(
        texts.lock().unwrap().is_empty(),
        "{label}: nothing was pasted"
    );
    let host_calls = host_calls.lock().unwrap();
    assert!(
        !host_calls
            .iter()
            .any(|call| matches!(*call, "deliver" | "copy")),
        "{label}: nothing was typed or copied: {host_calls:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn scripted_feed_reaches_delivery_without_a_microphone_unless_it_is_stopped() {
    for stop in [
        FeedStop::Deliver,
        FeedStop::Cancel,
        FeedStop::CancelAfterPartial,
        FeedStop::Pause,
        FeedStop::Quit,
    ] {
        let label = match stop {
            FeedStop::Deliver => "deliver",
            FeedStop::Cancel => "cancel",
            FeedStop::CancelAfterPartial => "cancel after a partial",
            FeedStop::Pause => "pause",
            FeedStop::Quit => "quit",
        };
        LocalSet::new()
            .run_until(async {
                let mut script = FedRun::start(true, false);
                yield_until("the missing microphone was not reported", || {
                    script.missing_mic()
                })
                .await;
                assert_eq!(script.opens.get(), 1, "{label}");
                assert!(script.audio.borrow().active.is_none(), "{label}");
                let (feed, mut ended) = Feed::new(spoken_clip());
                script.wake.fire();
                script.server.ready();
                script.link.send(Control::Feed(feed));
                feed_started(&mut ended, &script.feeding)
                    .await
                    .unwrap_or_else(|end| panic!("{label}: the file was refused: {end:?}"));
                assert_eq!(
                    script.opens.get(),
                    1,
                    "{label}: a feed must not reopen the microphone"
                );
                assert!(script.audio.borrow().active.is_none(), "{label}");
                capture_started(&mut script).await;
                match stop {
                    FeedStop::Deliver => pasted_twice(script, ended, label).await,
                    FeedStop::Cancel | FeedStop::CancelAfterPartial => {
                        cancel_feed(
                            script,
                            ended,
                            label,
                            matches!(stop, FeedStop::CancelAfterPartial),
                        )
                        .await;
                    }
                    FeedStop::Pause => {
                        script.link.send(Control::SetListening(false));
                        pump_until(&format!("{label}: listening stayed on"), || {
                            matches!(&*script.status.borrow(), Status::Paused)
                        })
                        .await;
                        assert!(
                            matches!(ended.try_recv(), Ok(FeedEnd::Cancelled)),
                            "{label}"
                        );
                        assert!(script.pasted().is_empty(), "{label}");
                        assert!(script.audio.borrow().paused, "{label}");
                        assert!(script.audio.borrow().active.is_none(), "{label}");
                        script.stop().await;
                    }
                    FeedStop::Quit => {
                        let texts = Arc::clone(&script.texts);
                        script.link.send(Control::Quit);
                        script.running.await.unwrap();
                        yield_until(&format!("{label}: the file was delivered"), || {
                            matches!(
                                ended.try_recv(),
                                Ok(FeedEnd::Cancelled) | Err(oneshot::error::TryRecvError::Closed)
                            )
                        })
                        .await;
                        assert!(texts.lock().unwrap().is_empty(), "{label}");
                    }
                }
            })
            .await;
    }
}

#[derive(Clone, Copy)]
enum KeptFeed {
    Paused,
    KeyName,
    Retry,
    Connected,
}

async fn deliver_with_microphone(mut script: FedRun) {
    deliver(&mut script).await;
    assert_eq!(script.pasted(), ["Hello"]);
    status_until(
        &mut script.status,
        "the paste was not reported as delivered",
        |status| matches!(status, Status::Done { route, .. } if *route == CaptureRoute::Paste),
    )
    .await;
    assert_eq!(
        script.audio.borrow().active.as_deref(),
        Some("Test microphone")
    );
    assert_eq!(script.opens.get(), 1);
    script.stop().await;
}

#[tokio::test(start_paused = true)]
async fn scripted_feed_keeps_pause_keys_retry_and_a_connected_microphone() {
    for case in [
        KeptFeed::Paused,
        KeptFeed::KeyName,
        KeptFeed::Retry,
        KeptFeed::Connected,
    ] {
        let label = match case {
            KeptFeed::Paused => "paused",
            KeptFeed::KeyName => "hold key",
            KeptFeed::Retry => "retry",
            KeptFeed::Connected => "connected",
        };
        LocalSet::new()
            .run_until(async {
                let missing = !matches!(case, KeptFeed::Connected);
                let script = FedRun::start(missing, false);
                if missing {
                    yield_until(
                        &format!("{label}: the missing microphone was not reported"),
                        || script.missing_mic(),
                    )
                    .await;
                    assert!(script.audio.borrow().active.is_none(), "{label}");
                } else {
                    yield_until(&format!("{label}: listening never started"), || {
                        matches!(&*script.status.borrow(), Status::Listening)
                    })
                    .await;
                    assert_eq!(
                        script.audio.borrow().active.as_deref(),
                        Some("Test microphone"),
                        "{label}"
                    );
                }
                match case {
                    KeptFeed::Paused => {
                        script.link.send(Control::SetListening(false));
                        yield_until("listening was not paused", || {
                            matches!(&*script.status.borrow(), Status::Paused)
                        })
                        .await;
                        let (feed, ended) = Feed::new(spoken_clip());
                        script.link.send(Control::Feed(feed));
                        let end = feed_result(ended).await;
                        assert_eq!(end, FeedEnd::Refused("Thalvi is not listening."), "{label}");
                        assert!(script.pasted().is_empty(), "{label}");
                        assert!(script.audio.borrow().active.is_none(), "{label}");
                        script.stop().await;
                    }
                    KeptFeed::KeyName => {
                        let key = script.link.hold_input();
                        key.set(true);
                        key.set(false);
                        yield_until("the press was not taken", || script.opens.get() == 1).await;
                        for _ in 0..20 {
                            tokio::task::yield_now().await;
                        }
                        assert!(script.missing_mic(), "{label}");
                        assert!(script.pasted().is_empty(), "{label}");
                        assert_eq!(script.opens.get(), 1, "{label}");
                        script.stop().await;
                    }
                    KeptFeed::Retry => {
                        for (attempt, before_retry_ms) in
                            [(1, 999), (2, 1_999), (3, 4_999), (4, 4_999)]
                        {
                            assert_eq!(script.opens.get(), attempt, "{label}");
                            tokio::time::advance(Duration::from_millis(before_retry_ms)).await;
                            for _ in 0..20 {
                                tokio::task::yield_now().await;
                            }
                            assert_eq!(script.opens.get(), attempt, "{label}: retried early");
                            tokio::time::advance(Duration::from_millis(1)).await;
                            yield_until("the microphone was not retried on schedule", || {
                                script.opens.get() == attempt + 1
                            })
                            .await;
                            assert!(script.missing_mic(), "{label}");
                            assert!(script.audio.borrow().active.is_none(), "{label}");
                            let repeated = take_warnings()
                                .iter()
                                .filter(|line| line.contains("microphone still unavailable"))
                                .count();
                            assert_eq!(
                                repeated, 1,
                                "{label}: the same failure was announced as a new one"
                            );
                        }
                        script.stop().await;
                    }
                    KeptFeed::Connected => deliver_with_microphone(script).await,
                }
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn the_paste_last_key_pastes_the_last_dictation_again_and_says_when_there_is_none() {
    use thalvi_desktop::hold::{Action, KeyBind, KeyMode, KeyName, Refusal};

    LocalSet::new()
        .run_until(async {
            let mut script = FedRun::start(false, false);
            yield_until("listening never started", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            let key = script.link.hold_input();
            let stop = KeyBind::new(Action::Dictate, KeyMode::Stop, KeyName::f9());
            key.key(0, &stop, true);
            status_until(&mut script.status, "the stop key was not refused", |status| {
                matches!(status, Status::Failed { notice, .. } if notice == Refusal::NothingToStop.notice())
            })
            .await;
            key.set_action(Action::PasteLast, true);
            status_until(&mut script.status, "no dictation was not said over the earlier failure", |status| {
                matches!(status, Status::Failed { notice, .. } if notice == Refusal::NothingToPaste.notice())
            })
            .await;
            assert_eq!(script.pasted(), Vec::<String>::new());

            deliver(&mut script).await;
            assert_eq!(script.pasted(), ["Hello"]);
            key.set_action(Action::PasteLast, true);
            pump_until("the last dictation was not pasted again", || {
                script.pasted().len() == 2
            })
            .await;
            assert_eq!(script.pasted(), ["Hello", " Hello"]);
            status_until(&mut script.status, "the paste was not reported", |status| {
                matches!(status, Status::Done { .. })
            })
            .await;
            assert!(
                matches!(&*script.status.borrow(), Status::Done { route: CaptureRoute::Paste, notice, .. } if notice == "Delivered."),
                "the press that pasted is no press refused meanwhile: {:?}",
                script.status.borrow()
            );
            script.stop().await;
        })
        .await;
}

/// How a spoken command ends after its key is pressed again.
enum End {
    Final,
    Stop,
    LateStop,
    Cancel,
    Fail,
    Timeout,
}

/// Whether the command `words` is kept in `history` as cut short.
async fn kept_cut_short(history: &History, words: &str) -> bool {
    let mut kept = None;
    pump_until("the command was not kept in history", || {
        kept = history
            .list()
            .unwrap()
            .into_iter()
            .find(|entry| entry.text == words);
        kept.is_some()
    })
    .await;
    kept.unwrap().length_stop
}

#[tokio::test(start_paused = true)]
async fn control_stops_while_settling_and_never_becomes_paste_last() {
    use thalvi_desktop::hold::{Action, Refusal};
    use thalvi_desktop::recognizer::RecognizerEvent;
    const SPOTIFY: &str = "play One on Spotify";
    let dir = std::env::temp_dir().join(format!("thalvi-command-history-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let history = Arc::new(History::at(dir.join("history.json")));
    for (words, end, expected) in [
        ("book a flight", End::Final, "Can't do that yet."),
        (
            SPOTIFY,
            End::LateStop,
            "Stopped. Foreground change may have finished.",
        ),
        (SPOTIFY, End::Final, "Could not confirm the switch"),
        (SPOTIFY, End::Stop, "Stopped."),
        (SPOTIFY, End::Cancel, "Stopped."),
        (SPOTIFY, End::Fail, "Disconnected. No command ran."),
        (SPOTIFY, End::Timeout, "Recognition timed out."),
        (
            "play One on YouTube",
            End::Final,
            "Playback is not supported yet.",
        ),
    ] {
        LocalSet::new()
            .run_until(async {
                let no_mic = matches!(end, End::Stop);
                let spoken = crate::announcement::tests::Spoken::default();
                let options = FedOptions {
                    config: DesktopConfig::from_json_str(r#"{"ending_pause":{"paste":0}}"#).unwrap(),
                    history: Arc::clone(&history),
                    stop_during_focus: matches!(end, End::LateStop),
                    announcer: Some(Arc::new(spoken.clone())),
                    ..FedOptions::default()
                };
                let mut script = FedRun::configured(no_mic, false, options);
                yield_until("input not ready", || {
                    if no_mic { script.missing_mic() } else { matches!(&*script.status.borrow(), Status::Listening) }
                }).await;
                assert!(script.link.command.press().is_err());
                script.link.command.enable(true);
                script.server.length_stop(matches!(end, End::Final));
                script.server.ready();
                let (feed, mut ended) = Feed::new(spoken_clip());
                script.link.send(Control::Feed(feed));
                feed_started(&mut ended, &script.feeding).await.unwrap();
                script.link.command.press().unwrap();
                capture_started(&mut script).await;
                let final_words = || Ok(RecognizerEvent::Final(words.into()));
                if matches!(end, End::Fail | End::Cancel) {
                    script.server.emit(final_words());
                } else {
                    script.server.emit(Ok(RecognizerEvent::Partial(words.into())));
                }
                status_until(&mut script.status, "words not heard", |status| {
                    matches!(status, Status::Capturing { committed, partial, .. }
                        if committed == words || partial.as_deref() == Some(words))
                }).await;
                script.link.command.press().unwrap();
                match end {
                    End::Fail => script.server.emit(Err(RecognizerError::said("Disconnected."))),
                    End::Timeout => {}
                    End::Cancel => script.link.send(Control::Cancel),
                    End::Final | End::LateStop | End::Stop => {
                        if matches!(end, End::Stop) { script.link.command.press().unwrap(); }
                        script.server.emit(final_words());
                    }
                }
                if no_mic {
                    pump_until("missing microphone notice did not return", || script.missing_mic()).await;
                    assert!(spoken.said().iter().any(|message| message == expected), "{:?}", spoken.said());
                    script.missing.set(false);
                    script.link.send(Control::SetListening(true));
                    pump_until("microphone did not reopen", || script.audio.borrow().active.is_some()).await;
                } else {
                    status_until(&mut script.status, "no command result", |status| {
                        matches!(status, Status::Done { route: CaptureRoute::Control, .. })
                    }).await;
                    let status = script.link.status();
                    assert!(matches!(&status, Status::Done {notice, ..} if notice.starts_with(expected)), "{status:?}");
                }
                script.link.hold_input().set_action(Action::PasteLast, true);
                status_until(&mut script.status, "no Paste Last refusal", |status| {
                    matches!(status, Status::Failed {notice, ..} if notice == Refusal::NothingToPaste.notice())
                }).await;
                assert_eq!(script.pasted(), Vec::<String>::new());
                let calls = script.host_calls.lock().unwrap().clone();
                assert!(!calls.iter().any(|call| matches!(*call, "copy" | "deliver" | "watch_field" | "focus_app")));
                assert_eq!(calls.contains(&"focus_service"),matches!(end, End::Final | End::LateStop) && words.starts_with("play"));
                script.stop().await;
                if matches!(end, End::Final | End::LateStop) {
                    assert_eq!(kept_cut_short(&history, words).await, matches!(end, End::Final), "{words}");
                }
                history.clear().unwrap();
            }).await;
    }
    let _ = std::fs::remove_dir_all(&dir);
}
