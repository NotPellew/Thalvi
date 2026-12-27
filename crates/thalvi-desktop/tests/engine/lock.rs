//! The screen lock: what it stops, what it keeps and what is heard after it.

use thalvi_desktop::audio::AudioError;
use thalvi_desktop::engine::{
    AudioHoldOutcome, CaptureError, ListenError, Screen, UntilLocked, WakeTrigger,
};
use thalvi_desktop::hold::{Action, KeyMode};
use tokio::sync::watch;
use tokio::task::LocalSet;

use super::*;

/// `frames` that end once the screen is locked, and where the test locks it.
fn lockable(frames: FakeFrames) -> (watch::Sender<Screen>, UntilLocked<FakeFrames>) {
    let (screen, state) = watch::channel(Screen::default());
    (screen, UntilLocked::new(frames, &state))
}

fn set_locked(screen: &watch::Sender<Screen>, locked: bool) {
    screen.send_modify(|screen| screen.set(locked));
}

fn stopped_by_lock(words: &str) -> CaptureOutcome {
    CaptureOutcome::Failed {
        error: CaptureError::Audio(AudioError::ScreenLocked),
        recoverable_text: Some(words.to_owned()),
    }
}

/// How a capture is under way when the screen locks.
#[derive(Clone, Copy, Debug)]
enum Under {
    Hold,
    /// A Hold whose key is up and whose last words are awaited.
    Released,
    Toggle,
    Wake,
    /// A spoken Submit in its countdown.
    PendingSubmit,
}

#[tokio::test(start_paused = true)]
async fn a_lock_keeps_the_words_before_it_sends_no_later_frame_and_delivers_nothing() {
    for under in [
        Under::Hold,
        Under::Released,
        Under::Toggle,
        Under::Wake,
        Under::PendingSubmit,
    ] {
        LocalSet::new()
            .run_until(async {
                let (mut rig, engine, frames) = Rig::new("{}");
                let (screen, frames) = lockable(frames);
                let key = match under {
                    Under::Hold | Under::Released => {
                        Some(bind(Action::Dictate, KeyMode::Hold, "F9"))
                    }
                    Under::Toggle => Some(bind(Action::Dictate, KeyMode::Toggle, "F9")),
                    Under::Wake | Under::PendingSubmit => None,
                };
                let trigger = if key.is_some() {
                    WakeTrigger::Key
                } else {
                    WakeTrigger::Capture
                };
                let task = capture_in(engine, frames, trigger, None);
                if let Some(key) = &key {
                    rig.press_row(0, key).await;
                    rig.server.ready();
                    settle().await;
                    rig.at(230).await;
                } else {
                    rig.open().await;
                }
                rig.feed_until(1000, Kind::Voice).await;
                let words = match under {
                    Under::PendingSubmit => "Hello submit",
                    _ => "Hello",
                };
                rig.finals(words).await;
                rig.at(1040).await;
                rig.feed.send(quiet(901));
                if let (Under::Released, Some(key)) = (under, &key) {
                    rig.key.key(0, key, false);
                }
                settle().await;

                set_locked(&screen, true);
                rig.feed.send(quiet(902));
                settle().await;
                rig.finals("and more").await;
                rig.feed_until(1400, Kind::Voice).await;

                assert_eq!(
                    finished(task).await,
                    stopped_by_lock(&format!("{words} and more")),
                    "{under:?}"
                );
                assert!(!rig.sent().contains(&quiet(902)), "{under:?}");
                assert!(rig.started(Cue::Accepted).is_empty(), "{under:?}");
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_lock_while_the_words_are_written_out_drops_the_text_and_keeps_the_words() {
    LocalSet::new()
        .run_until(async {
            for ask in [Ask::Ending, Ask::Key] {
                let (url, mut asked, feed) = chat(Chat::Live).await;
                let (mut rig, engine, frames) = Rig::new(&with_writing(&url));
                let (screen, frames) = lockable(frames);
                let task = ask.start(engine, frames);
                ask.say(&mut rig, WORDS).await;
                request(&mut asked).await;
                feed.text("Hi Anna, I am");
                rig.state_is(EngineState::Writing {
                    text: "Hi Anna, I am".to_owned(),
                })
                .await;

                set_locked(&screen, true);

                assert_eq!(finished(task).await, stopped_by_lock(WORDS), "{ask:?}");
                assert_eq!(rig.state(), EngineState::Listening, "{ask:?}");
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_lock_stops_an_audio_recording_and_keeps_what_was_recorded_before_it() {
    LocalSet::new()
        .run_until(async {
            let (rig, mut engine, frames) = Rig::new("{}");
            let (screen, mut frames) = lockable(frames);
            let audio = bind(Action::Audio, KeyMode::Hold, "F8");
            let task = tokio::task::spawn_local(async move {
                let WakeTrigger::Audio(hold) = engine.listen(&mut frames).await.unwrap() else {
                    panic!("expected an audio hold");
                };
                engine.record_audio(&mut frames, hold, true).await
            });
            settle().await;
            rig.press_row(0, &audio).await;
            rig.at(400).await;
            rig.feed.send([2; FRAME_SAMPLES]);
            set_locked(&screen, true);
            rig.feed.send([3; FRAME_SAMPLES]);

            let AudioHoldOutcome::Stopped {
                clip: Some(clip),
                error: CaptureError::Audio(AudioError::ScreenLocked),
            } = finished(task).await
            else {
                panic!("the lock keeps the recording");
            };
            assert_eq!(clip.samples(), [2; FRAME_SAMPLES]);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn nothing_heard_behind_the_lock_screen_is_given_after_the_unlock() {
    LocalSet::new()
        .run_until(async {
            // Whether the engine asks for frames only once the screen is unlocked again.
            for late in [false, true] {
                let (rig, mut engine, frames) = Rig::new("{}");
                let (screen, mut frames) = lockable(frames);
                rig.feed.send(audible(1));
                set_locked(&screen, true);
                rig.feed.send(audible(2));
                if late {
                    set_locked(&screen, false);
                    rig.feed.send(audible(3));
                }
                assert!(
                    matches!(
                        engine.listen(&mut frames).await,
                        Err(ListenError::Audio(AudioError::ScreenLocked))
                    ),
                    "late {late}"
                );
                assert!(frames.stopped(), "late {late}");
                if !late {
                    rig.feed.send(audible(2));
                    set_locked(&screen, false);
                }
                rig.feed.send(audible(4));

                frames.resume();

                assert!(!frames.stopped(), "late {late}");
                let next = frames.next().await.unwrap().frame[0];
                assert_eq!(next, if late { 3 } else { 4 }, "late {late}");
            }
        })
        .await;
}
