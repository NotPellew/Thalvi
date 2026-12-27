//! What a screen lock stops, and what the user is told and can do after the unlock.

use thalvi_desktop::frame::FRAME_SAMPLES;
use thalvi_desktop::hold::{Action, KeyBind, KeyMode, KeyName, Refusal};
use thalvi_desktop::recognizer::RecognizerEvent;
use thalvi_desktop::wake::WakeEvent;
use tokio::task::LocalSet;

use super::*;

const HEADLINE: &str = "Stopped: you locked your screen";
const WITHOUT_WORDS: &str =
    "Your recording stopped because you locked your screen. Start again if you want to go on.";
const WITH_WORDS: &str = "Your recording stopped because you locked your screen. The words so far are in Last dictation. Start again if you want to go on.";
const RECORDING: &str = "Your recording stopped because you locked your screen. Start again if you want to go on. The recording is on the clipboard.";

async fn listening() -> FedRun {
    let script = FedRun::start(false, false);
    yield_until("listening never started", || {
        matches!(&*script.status.borrow(), Status::Listening)
    })
    .await;
    script
}

async fn capturing(script: &mut FedRun, what: &str) {
    status_until(&mut script.status, what, |status| {
        matches!(status, Status::Capturing { .. })
    })
    .await;
}

/// Keeps the screen locked for longer than any notice is shown, and checks that nothing is told,
/// pasted, copied or written meanwhile.
async fn stay_locked(script: &FedRun, label: &str) {
    let calls = || {
        let calls = script.host_calls.lock().unwrap();
        calls
            .iter()
            .filter(|call| matches!(**call, "deliver" | "copy" | "copy_audio" | "paste_audio"))
            .count()
    };
    let before = calls();
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            !matches!(
                &*script.status.borrow(),
                Status::Failed { .. } | Status::Done { .. }
            ),
            "{label}: told while the screen is locked"
        );
    }
    assert!(
        matches!(&*script.status.borrow(), Status::Listening),
        "{label}: {:?}",
        script.status.borrow()
    );
    assert_eq!(calls(), before, "{label}: delivered behind the lock screen");
}

/// Waits for `expected` after the unlock and checks that nothing takes it away on its own.
async fn told(script: &mut FedRun, expected: &str, label: &str) {
    status_until(&mut script.status, label, |status| {
        matches!(status, Status::Failed { .. })
    })
    .await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    let status = script.link.status();
    assert!(
        matches!(&status, Status::Failed { notice, headline, .. }
            if notice == expected && headline == HEADLINE),
        "{label}: {status:?}"
    );
}

/// How the recording that the lock stops was started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    Hold,
    Toggle,
    Wake,
}

#[tokio::test(start_paused = true)]
async fn a_lock_stops_a_dictation_and_tells_it_after_the_unlock_where_the_next_press_works() {
    // (how it started, what was said before the lock, what is kept of it)
    for (by, said, kept) in [
        (By::Hold, Some("Hello"), Some("Hello")),
        (By::Hold, None, None),
        (By::Toggle, Some("Hello"), Some("Hello")),
        (By::Toggle, None, None),
        (By::Wake, Some("Hello"), Some("Hello")),
        // Its countdown to Enter is dropped with the ending still among the words.
        (By::Wake, Some("Hello submit"), Some("Hello submit")),
    ] {
        LocalSet::new()
            .run_until(async {
                let label = format!("{by:?}, {said:?}");
                let mut script = listening().await;
                let key = script.link.hold_input();
                let mode = match by {
                    By::Toggle => KeyMode::Toggle,
                    By::Hold | By::Wake => KeyMode::Hold,
                };
                let row = KeyBind::new(Action::Dictate, mode, KeyName::f9());
                let screen = script.link.screen_lock();
                script.server.ready();
                if by == By::Wake {
                    script.wake.fire(WakeEvent::Capture);
                    script.send_frame(&[1_500; FRAME_SAMPLES]);
                } else {
                    key.key(0, &row, true);
                }
                capturing(&mut script, "the capture never started").await;
                if let Some(said) = said {
                    script
                        .server
                        .emit(Ok(RecognizerEvent::Final(said.to_owned())));
                    status_until(&mut script.status, "the words were not heard", |status| {
                        match status {
                            Status::Capturing { committed, .. } => committed == said,
                            Status::Pending { .. } => true,
                            _ => false,
                        }
                    })
                    .await;
                }

                screen(true);
                status_until(&mut script.status, "the capture went on", |status| {
                    matches!(status, Status::Listening)
                })
                .await;
                // Whether the desktop reported the release is not known, so both orders occur.
                key.key(0, &row, true);
                key.key(0, &row, false);
                key.key(0, &row, true);
                script.wake.fire(WakeEvent::Capture);
                script.send_frame(&[1_500; FRAME_SAMPLES]);
                stay_locked(&script, &label).await;

                screen(false);
                let notice = if kept.is_some() {
                    WITH_WORDS
                } else {
                    WITHOUT_WORDS
                };
                told(&mut script, notice, &label).await;

                key.set_action(Action::PasteLast, true);
                if let Some(kept) = kept {
                    pump_until("the kept words were not pasted", || {
                        script.pasted() == [kept]
                    })
                    .await;
                } else {
                    status_until(&mut script.status, "nothing was kept", |status| {
                        matches!(status, Status::Failed { notice, .. }
                            if notice == Refusal::NothingToPaste.notice())
                    })
                    .await;
                }
                key.set_action(Action::PasteLast, false);

                script.server.connect_again();
                script.server.ready();
                key.key(0, &row, true);
                capturing(&mut script, "the first press after the unlock did nothing").await;
                script.link.send(Control::Cancel);
                script.stop().await;
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_lock_between_two_pieces_stops_the_paste_and_tells_how_it_ended_after_the_unlock() {
    const STOPPED: Option<&str> = Some(
        "Thalvi stopped pasting because you locked your screen. Part of the text may already be in the window. The whole text is in Last dictation.",
    );
    let config = r#"{"ending_pause": {"paste": 0, "submit": 0}, "history": {"enabled": false},
        "apps": {"editor": {"classes": ["Editor"], "references": "t3-pull-request"}}}"#;
    // (what is said, its ending, whether the screen is unlocked before the next piece, what the lock's notice
    // is; without one everything was pasted)
    for (whole, ending, unlocked, stopped) in [
        (
            "Look at PR #12 before lunch please",
            "paste that",
            false,
            STOPPED,
        ),
        (
            "Look at PR #12 before lunch please",
            "paste that",
            true,
            STOPPED,
        ),
        // Only Enter is left.
        ("Look at PR #12", "submit", false, STOPPED),
        ("Look at PR #12", "paste that", false, None),
    ] {
        LocalSet::new()
            .run_until(async {
                let label = format!("{whole:?}, {ending:?}, unlocked {unlocked}");
                let options = FedOptions {
                    config: DesktopConfig::from_json_str(config).unwrap(),
                    ..FedOptions::default()
                };
                let mut script = FedRun::configured(false, false, options);
                yield_until("listening never started", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                let lock = script.link.screen_lock();
                *script.while_linking.lock().unwrap() = Some(Box::new(move || {
                    lock(true);
                    if unlocked {
                        lock(false);
                    }
                }));
                script.server.ready();
                script.wake.fire(WakeEvent::Capture);
                script.send_frame(&[1_500; FRAME_SAMPLES]);
                capturing(&mut script, "the capture never started").await;
                script
                    .server
                    .emit(Ok(RecognizerEvent::Final(format!("{whole} {ending}"))));
                if ending == "submit" {
                    status_until(&mut script.status, "nothing to confirm", |status| {
                        status.final_preview().is_some()
                    })
                    .await;
                    script.link.status().final_preview().unwrap().shown();
                }
                pump_until("the reference was never linked", || {
                    script.while_linking.lock().unwrap().is_none()
                })
                .await;
                if !unlocked {
                    status_until(&mut script.status, "the delivery went on", |status| {
                        matches!(status, Status::Listening)
                    })
                    .await;
                    stay_locked(&script, &label).await;
                    script.link.screen_lock()(false);
                }
                if let Some(notice) = stopped {
                    told(&mut script, notice, &label).await;
                } else {
                    status_until(&mut script.status, &label, |status| {
                        matches!(status, Status::Done { notice, .. } if notice == "Delivered.")
                    })
                    .await;
                }
                assert_eq!(script.pasted(), ["Look at PR #12"], "{label}");

                let key = script.link.hold_input();
                key.set_action(Action::PasteLast, true);
                pump_until("the whole text was not kept", || {
                    // After a paste that arrived whole, the next one is set off with a space.
                    let pasted = script.pasted();
                    pasted.len() == 2 && pasted[1].trim_start() == whole
                })
                .await;
                key.set_action(Action::PasteLast, false);
                script.stop().await;
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn the_first_press_right_after_the_unlock_records_and_a_lock_without_a_recording_is_silent() {
    for mode in [KeyMode::Hold, KeyMode::Toggle] {
        LocalSet::new()
            .run_until(async {
                let label = format!("{mode:?}");
                let mut script = listening().await;
                let key = script.link.hold_input();
                let row = KeyBind::new(Action::Dictate, mode, KeyName::f9());
                let screen = script.link.screen_lock();
                screen(true);
                key.key(0, &row, true);
                stay_locked(&script, &label).await;

                screen(false);
                for _ in 0..200 {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    assert!(
                        matches!(&*script.status.borrow(), Status::Listening),
                        "{label}: {:?}",
                        script.status.borrow()
                    );
                }

                screen(true);
                key.key(0, &row, false);
                script.server.ready();
                screen(false);
                key.key(0, &row, true);
                capturing(&mut script, "the press right after the unlock did nothing").await;
                script.link.send(Control::Cancel);
                script.stop().await;
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_locked_audio_recording_reaches_the_clipboard_only_after_the_unlock() {
    LocalSet::new()
        .run_until(async {
            for recorded in [true, false] {
                let label = format!("recorded {recorded}");
                let mut script = listening().await;
                let key = script.link.hold_input();
                let audio = KeyBind::new(Action::Audio, KeyMode::Hold, KeyName::f9());
                let screen = script.link.screen_lock();
                key.key(0, &audio, true);
                status_until(&mut script.status, "no audio recording", |status| {
                    matches!(status, Status::RecordingAudio { .. })
                })
                .await;
                if recorded {
                    script.send_frame(&[1_234; FRAME_SAMPLES]);
                }
                tokio::time::sleep(Duration::from_millis(400)).await;

                screen(true);
                status_until(&mut script.status, "the recording went on", |status| {
                    matches!(status, Status::Listening)
                })
                .await;
                stay_locked(&script, &label).await;
                assert_eq!(script.pasted(), Vec::<String>::new(), "{label}");

                screen(false);
                let notice = if recorded { RECORDING } else { WITHOUT_WORDS };
                told(&mut script, notice, &label).await;
                assert_eq!(script.pasted().len(), usize::from(recorded), "{label}");
                script.stop().await;
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_lock_stops_a_running_command_and_refuses_the_next_until_the_unlock() {
    LocalSet::new()
        .run_until(async {
            let mut script = listening().await;
            let command = script.link.command.clone();
            let screen = script.link.screen_lock();
            command.enable(true);
            script.server.ready();
            command.press().unwrap();
            capturing(&mut script, "the command never listened").await;
            script
                .server
                .emit(Ok(RecognizerEvent::Final("play One on Spotify".to_owned())));

            screen(true);
            for _ in 0..200 {
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
            assert!(command.press().is_err(), "a command started while locked");
            assert!(
                !script.host_calls.lock().unwrap().contains(&"focus_service"),
                "the command ran behind the lock screen"
            );

            screen(false);
            told(&mut script, WITHOUT_WORDS, "the command").await;
            script.server.connect_again();
            script.server.ready();
            command.press().unwrap();
            capturing(&mut script, "no command after the unlock").await;
            script.link.send(Control::Cancel);
            script.stop().await;
        })
        .await;
}
