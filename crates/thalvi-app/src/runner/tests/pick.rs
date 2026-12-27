//! Tests of the paste-last key: a tap, and the list that holding it opens.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::Delivery;
use thalvi_desktop::draft::{Draft, Drafts};
use thalvi_desktop::engine::{CaptureError, CaptureOutcome};
use thalvi_desktop::history::{Capture, Store as History};
use thalvi_desktop::hold::{Action, KeyBind, KeyMode, KeyName, ListKey};
use thalvi_desktop::metrics::Recorder;
use tokio::task::LocalSet;

use super::*;
use crate::status::Status;

#[derive(Clone, Copy, Debug)]
enum Step {
    Press,
    Release,
    /// Lets this many milliseconds pass.
    Wait(u64),
    Key(ListKey),
    ReleaseWith(ListKey),
    EscapeAndDictate,
    /// Another window comes to the front.
    Switch,
    Cancel,
    Pause,
    Resume,
    Lock,
    Unlock,
    /// The dictation key starts a capture.
    Dictate,
    /// The microphone hears a frame.
    Hear,
}

const HOLD: Step = Step::Wait(300);
const UP: Step = Step::Key(ListKey::Up);
const DOWN: Step = Step::Key(ListKey::Down);
const ENTER: Step = Step::Key(ListKey::Enter);
const ESCAPE: Step = Step::Key(ListKey::Escape);

fn heard(text: &str) -> CaptureOutcome {
    CaptureOutcome::Failed {
        error: CaptureError::MicStopped,
        recoverable_text: Some(text.to_owned()),
    }
}

/// The dictations `texts`, newest first, in a new history file and the newest as the draft too.
async fn dictated(texts: &[&str], dir: &std::path::Path) -> (Arc<History>, Arc<Drafts>) {
    let history = Arc::new(History::at(dir.join("history.json")));
    let drafts = Arc::new(Drafts::default());
    let bound = Delivery::new(TestHost::default())
        .bind(&Recorder::disabled())
        .await;
    for text in texts.iter().rev() {
        let outcome = heard(text);
        drafts.offer(Draft::with_raw(&outcome, None, &bound, None, None).unwrap());
        let capture = Capture::of(&outcome, None, None).unwrap();
        history
            .record(DesktopConfig::from_json_str("{}").unwrap().history, capture)
            .unwrap();
    }
    (history, drafts)
}

/// What was pasted after `steps`, how often the list took its keys and gave them back, and how many
/// frames the wake model scored.
async fn played(name: &str, texts: &[&str], history: bool, steps: &[Step]) -> Played {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "thalvi-pick-{}-{}",
        std::process::id(),
        RUNS.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let (store, drafts) = dictated(texts, &dir).await;
    let config = format!(r#"{{"history": {{"enabled": {history}}}}}"#);
    let mut script = FedRun::configured(
        false,
        false,
        FedOptions {
            config: DesktopConfig::from_json_str(&config).unwrap(),
            history: store,
            drafts,
            ..FedOptions::default()
        },
    );
    status_until(&mut script.status, name, |status| {
        matches!(status, Status::Listening)
    })
    .await;
    let bind = KeyBind::new(
        Action::PasteLast,
        KeyMode::Start,
        KeyName::parse("F8").unwrap(),
    );
    let key = script.link.hold_input();
    let screen = script.link.screen_lock();
    for step in steps {
        match step {
            Step::Press => key.key(2, &bind, true),
            Step::Release => key.key(2, &bind, false),
            Step::Wait(ms) => tokio::time::sleep(Duration::from_millis(*ms)).await,
            Step::Key(key) => script.link.send(Control::ListKey(*key)),
            Step::ReleaseWith(last) => {
                script.link.send(Control::ListKey(*last));
                key.key(2, &bind, false);
            }
            Step::EscapeAndDictate => {
                script.link.send(Control::ListKey(ListKey::Escape));
                key.key(2, &bind, false);
                script.server.ready();
                key.set(true);
                status_until(
                    &mut script.status,
                    "dictation immediately after Escape",
                    |status| matches!(status, Status::Capturing { .. }),
                )
                .await;
                script.link.send(Control::Cancel);
                key.set(false);
            }
            Step::Switch => *script.front.0.lock().unwrap() = "Browser",
            Step::Cancel => script.link.send(Control::Cancel),
            Step::Pause => script.link.send(Control::SetListening(false)),
            Step::Resume => script.link.send(Control::SetListening(true)),
            Step::Lock => screen(true),
            Step::Unlock => screen(false),
            Step::Dictate => key.set(true),
            Step::Hear => script.send_frame(&[0; thalvi_desktop::frame::FRAME_SAMPLES]),
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    // Longer than the list waits, so a paste still to come would be seen.
    tokio::time::sleep(Duration::from_secs(12)).await;
    let calls = script.host_calls.lock().unwrap().clone();
    let count = |call| calls.iter().filter(|known| **known == call).count();
    let played = Played {
        pasted: script.pasted(),
        opened: count("list_keys:on"),
        closed: count("list_keys:off"),
        scored: script.wake.scored(),
    };
    script.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
    played
}

#[derive(Debug, PartialEq, Eq)]
struct Played {
    pasted: Vec<String>,
    opened: usize,
    closed: usize,
    scored: u32,
}

/// A name, the steps, what they paste of "one", "two" and "three", and how often the list opens.
type Gesture<'a> = (&'a str, &'a [Step], Option<&'a str>, usize);

const NONE: Option<&str> = None;

async fn check(gestures: &[Gesture<'_>]) {
    LocalSet::new()
        .run_until(async {
            for (name, steps, pasted, opened) in gestures {
                let played = played(name, &["one", "two", "three"], true, steps).await;
                assert_eq!(played.pasted, Vec::from_iter(*pasted), "{name}");
                assert_eq!(
                    (played.opened, played.closed),
                    (*opened, *opened),
                    "{name}: the keys go back once"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn each_gesture_of_the_paste_last_key_pastes_its_dictation_once_or_nothing() {
    use Step::{Cancel, Dictate, Pause, Press, Release, Resume, Switch, Wait};
    let cases: &[Gesture] = &[
        (
            "down at release",
            &[Press, HOLD, Step::ReleaseWith(ListKey::Down)],
            Some("two"),
            1,
        ),
        (
            "escape at release",
            &[Press, HOLD, Step::ReleaseWith(ListKey::Escape)],
            NONE,
            1,
        ),
        (
            "dictate immediately after escape",
            &[Press, HOLD, Step::EscapeAndDictate],
            NONE,
            1,
        ),
        ("tap", &[Press, Wait(150), Release], Some("one"), 0),
        ("hold", &[Press, HOLD, Release], Some("one"), 1),
        (
            "hold, down twice, release",
            &[Press, HOLD, DOWN, DOWN, Release],
            Some("three"),
            1,
        ),
        (
            "hold, down twice, enter, release",
            &[Press, HOLD, DOWN, DOWN, ENTER, Wait(50), Release],
            Some("three"),
            1,
        ),
        (
            "past both ends",
            &[Press, HOLD, UP, DOWN, DOWN, DOWN, DOWN, UP, Release],
            Some("two"),
            1,
        ),
        (
            "hold, escape, release",
            &[Press, HOLD, ESCAPE, Wait(50), Release],
            NONE,
            1,
        ),
        (
            "another window in front",
            &[Press, HOLD, Switch, Wait(600), Release],
            NONE,
            1,
        ),
        (
            "ten seconds without a key",
            &[Press, HOLD, Wait(10_000), Release],
            NONE,
            1,
        ),
        (
            "a key starts the ten seconds again",
            &[Press, HOLD, Wait(9_000), DOWN, Wait(9_000), Release],
            Some("two"),
            1,
        ),
        ("cancelled", &[Press, HOLD, Cancel, Release], NONE, 1),
        ("paused", &[Press, HOLD, Pause, Release], NONE, 1),
        (
            "a press while paused",
            &[Pause, Press, HOLD, Release, Resume],
            NONE,
            0,
        ),
        (
            "a press during a capture",
            &[Dictate, Press, HOLD, Release, Cancel],
            NONE,
            0,
        ),
        (
            "a list key after the list closed",
            &[Press, HOLD, ESCAPE, ENTER, Release],
            NONE,
            1,
        ),
    ];
    check(cases).await;
}

#[tokio::test(start_paused = true)]
async fn a_screen_lock_closes_the_list_and_pastes_nothing() {
    use Step::{Lock, Press, Release, Unlock, Wait};
    check(&[
        (
            "locked before the list opens",
            &[Press, Wait(100), Lock, Release, Unlock],
            NONE,
            0,
        ),
        (
            "locked with the list open",
            &[Press, HOLD, DOWN, Lock, Release, Unlock],
            NONE,
            1,
        ),
        (
            "released after the unlock",
            &[Press, HOLD, Lock, Wait(50), Unlock, Wait(50), Release],
            NONE,
            1,
        ),
        (
            "a tap after a lock closed the list",
            &[Press, HOLD, Lock, Unlock, Press, Release],
            Some("one"),
            1,
        ),
    ])
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_hold_is_a_tap_with_history_off_or_one_dictation() {
    LocalSet::new()
        .run_until(async {
            for (texts, history) in [(&["one", "two"][..], false), (&["one"][..], true)] {
                let steps = [Step::Press, HOLD, DOWN, Step::Release];
                let played = played("tap", texts, history, &steps).await;
                assert_eq!((played.pasted, played.opened), (vec!["one".to_owned()], 0));
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn what_the_microphone_hears_while_the_list_is_open_is_dropped() {
    LocalSet::new()
        .run_until(async {
            let steps = [
                Step::Press,
                HOLD,
                Step::Hear,
                Step::Hear,
                ESCAPE,
                Step::Hear,
            ];
            let played = played("microphone", &["one", "two"], true, &steps).await;
            assert_eq!(played.scored, 1, "only the frame after the list");
        })
        .await;
}
