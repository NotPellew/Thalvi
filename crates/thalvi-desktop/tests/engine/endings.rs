//! Spoken endings: their countdown, what cancels them and the live submit preview.

use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::cues::Cue;
use thalvi_desktop::engine::{CaptureOutcome, EngineState, PreviewError};
use thalvi_desktop::frame::Frame;
use thalvi_desktop::recognizer::FakeCall;
use tokio::task::LocalSet;

use super::*;

enum Act {
    Audio(u64, Kind),
    Final(u64, &'static str),
    Partial(u64, &'static str),
}

struct Case {
    name: &'static str,
    script: Vec<Act>,
    route: CaptureRoute,
    text: &'static str,
    provisional_at: &'static [u64],
    /// When the ending is delivered, in milliseconds after the wake word.
    commit: u64,
}

impl Rig {
    async fn play(&mut self, script: &[Act]) {
        for act in script {
            match act {
                Act::Audio(until, kind) => self.feed_until(*until, *kind).await,
                Act::Final(at, text) => {
                    self.at(*at).await;
                    self.finals(text).await;
                }
                Act::Partial(at, text) => {
                    self.at(*at).await;
                    self.partial(text).await;
                }
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_ending_is_delivered_once_the_quiet_pause_has_passed() {
    use Act::{Audio, Final, Partial};
    use Kind::{Quiet, Voice};
    let cases = [
        Case {
            name: "second final ends a multi-piece dictation",
            script: vec![
                Audio(1000, Quiet),
                Final(1000, "First sentence."),
                Audio(2000, Quiet),
                Final(2000, "Second paste that."),
            ],
            route: CaptureRoute::Paste,
            text: "First sentence. Second",
            provisional_at: &[2000],
            commit: 2000 + 700,
        },
        Case {
            name: "an ending split across finals",
            script: vec![
                Audio(1000, Quiet),
                Final(1000, "Keep this finish,"),
                Audio(1400, Quiet),
                Final(1400, "dictation!"),
            ],
            route: CaptureRoute::Paste,
            text: "Keep this",
            provisional_at: &[1400],
            commit: 1400 + 700,
        },
        Case {
            name: "breaths and artifacts neither cancel nor restart the pause",
            script: vec![
                Audio(1000, Quiet),
                Final(1000, "Run tests submit, um... [noise]"),
                Partial(1500, "<|nospeech|>"),
                Audio(2000, Quiet),
                Final(2000, "(breathing)"),
            ],
            route: CaptureRoute::Submit,
            text: "Run tests",
            provisional_at: &[1000],
            commit: 3500,
        },
        Case {
            // The detector keeps judging speech for two frames after the voice stops.
            name: "an ending armed while still speaking counts from the first quiet frame",
            script: vec![
                Audio(880, Quiet),
                Audio(1000, Voice),
                Final(1000, "Hello paste that"),
                Audio(1600, Voice),
            ],
            route: CaptureRoute::Paste,
            text: "Hello",
            provisional_at: &[1000],
            commit: 1840 + 700,
        },
        Case {
            name: "sustained noise and an artifact partial do not cancel the ending",
            script: vec![
                Audio(1000, Quiet),
                Final(1000, "Hello paste that"),
                Audio(1360, Quiet),
                Audio(1600, Voice),
                Partial(1600, "[noise]"),
            ],
            route: CaptureRoute::Paste,
            text: "Hello",
            provisional_at: &[1000],
            // Noise without words delays the commit: the pause restarts at the first quiet frame.
            commit: 1840 + 700,
        },
    ];
    LocalSet::new()
        .run_until(async {
            for case in cases {
                check_ending_case(case).await;
            }
        })
        .await;
}

async fn check_ending_case(case: Case) {
    let (mut rig, engine, frames) = Rig::new("{}");
    let _previews = rig.show_live_submit_previews();
    let task = capture_task(engine, frames);
    rig.open().await;
    rig.play(&case.script).await;
    rig.feed_until(case.commit - 1, Kind::Quiet).await;
    assert!(!task.is_finished(), "{}: delivered early", case.name);
    assert_eq!(rig.started(Cue::Accepted).len(), 0, "{}", case.name);
    rig.at(case.commit).await;
    assert_eq!(rig.started(Cue::Accepted), [case.commit], "{}", case.name);
    assert_eq!(
        finished(task).await,
        accepted(case.route, case.text),
        "{}",
        case.name
    );
    assert_eq!(
        rig.started(Cue::Provisional),
        case.provisional_at,
        "{}",
        case.name
    );
    assert_eq!(rig.started(Cue::Cancelled).len(), 0, "{}", case.name);
}

#[tokio::test(start_paused = true)]
async fn an_ending_heard_only_in_partials_is_delivered_once_the_quiet_pause_has_passed() {
    use Act::{Audio, Final, Partial};
    use Kind::Quiet;
    let cases = [
        Case {
            // The ending arms at the third quiet frame, but counts from the first (1040).
            name: "an ending heard only in partials arms after 240 ms of quiet and repeats change nothing",
            script: vec![
                Audio(1000, Quiet),
                Partial(1000, "Hello paste that"),
                Audio(1500, Quiet),
                Partial(1500, "Hello paste that."),
            ],
            route: CaptureRoute::Paste,
            text: "Hello",
            provisional_at: &[1200],
            commit: 1040 + 700,
        },
        Case {
            name: "a final settling a partial-armed ending keeps its window and cue",
            script: vec![
                Audio(1000, Quiet),
                Partial(1000, "Hello paste that"),
                Audio(1500, Quiet),
                Final(1500, "Hello paste that."),
            ],
            route: CaptureRoute::Paste,
            text: "Hello",
            provisional_at: &[1200],
            commit: 1040 + 700,
        },
        Case {
            name: "a partial-armed submit settled by the same final is not shown again",
            script: vec![
                Audio(1000, Quiet),
                Partial(1000, "Run tests submit"),
                Audio(1500, Quiet),
                Final(1500, "Run tests submit."),
            ],
            route: CaptureRoute::Submit,
            text: "Run tests",
            provisional_at: &[1200],
            // A submit's pause restarts when its confirmation is shown.
            commit: 1200 + 2500,
        },
        Case {
            name: "a final that changes a partial-armed submit's text arms it again with a new pause",
            script: vec![
                Audio(1000, Quiet),
                Partial(1000, "Run tests submit"),
                Audio(1500, Quiet),
                Final(1500, "Run test submit."),
            ],
            route: CaptureRoute::Submit,
            text: "Run test",
            provisional_at: &[1200, 1500],
            commit: 1500 + 2500,
        },
    ];
    LocalSet::new()
        .run_until(async {
            for case in cases {
                check_ending_case(case).await;
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn speech_while_an_ending_is_pending_is_held_until_it_lasts_then_cancels_the_ending() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            let before_ending: Vec<Frame> = (3..=12).map(quiet).collect();
            assert_eq!(tags(&rig.sent()), tags(&before_ending));

            rig.finals("Hello submit").await;
            rig.show_live_submit().await;
            rig.feed_until(1760, Kind::Quiet).await;
            rig.feed_until(1920, Kind::Voice).await;
            assert_eq!(
                rig.sent(),
                before_ending,
                "two speech frames are not enough"
            );

            rig.feed_until(2000, Kind::Voice).await;
            let relayed: Vec<Frame> = (23..=25).map(voiced).collect();
            assert_eq!(
                rig.sent()[10..],
                relayed,
                "the held audio is relayed at once"
            );

            rig.feed_until(2100, Kind::Quiet).await;
            rig.partial("more words").await;
            assert_eq!(rig.started(Cue::Cancelled), [2100]);
            assert_eq!(
                rig.state(),
                EngineState::Capturing {
                    committed: "Hello submit".to_owned(),
                    partial: Some("more words".to_owned()),
                    notice: None,
                }
            );

            rig.feed_until(3000, Kind::Quiet).await;
            rig.finals("more words submit").await;
            rig.show_live_submit().await;
            rig.feed_until(5499, Kind::Quiet).await;
            assert!(!task.is_finished());
            rig.at(5500).await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Submit, "Hello submit more words")
            );
            assert_eq!(rig.started(Cue::Provisional), [1000, 3000]);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn local_speech_stops_the_countdown_until_quiet_returns_unless_words_cancel_the_ending() {
    let paste = (SLOW_PASTE, "Hello paste that", CaptureRoute::Paste, "Hello");
    let command = (
        COMMANDS,
        "open google.com",
        CaptureRoute::Task,
        "open google.com",
    );
    // What the user does after the ending at 1000, and, in its last step, 1 ms before it is accepted.
    let cases: [(&str, _, &[(u64, Kind)]); 4] = [
        // Observed on Hyprland: talking from 1.5 s, no partial before the old 2.5 s countdown ended.
        (
            "talking",
            paste,
            &[
                (2480, Kind::Quiet),
                (3400, Kind::Voice),
                (5939, Kind::Quiet),
            ],
        ),
        // A cough: three speech frames, no words.
        (
            "cough",
            paste,
            &[
                (2000, Kind::Quiet),
                (2240, Kind::Voice),
                (4819, Kind::Quiet),
            ],
        ),
        // Speaking again after a short quiet gap pauses the countdown again.
        (
            "resuming",
            paste,
            &[
                (2000, Kind::Quiet),
                (2240, Kind::Voice),
                (3000, Kind::Quiet),
                (3400, Kind::Voice),
                (5939, Kind::Quiet),
            ],
        ),
        (
            "cough during a command",
            command,
            &[
                (2000, Kind::Quiet),
                (2240, Kind::Voice),
                (4819, Kind::Quiet),
            ],
        ),
    ];
    LocalSet::new()
        .run_until(async {
            for (name, (config, said, route, text), script) in cases {
                let (mut rig, engine, frames) = Rig::new(config);
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                rig.finals(said).await;
                let pending = |waiting_for_quiet| EngineState::PendingEnding {
                    route,
                    text: text.to_owned(),
                    waiting_for_quiet,
                    preview: None,
                };
                for (until, kind) in script {
                    rig.feed_until(*until, *kind).await;
                    assert!(!task.is_finished(), "{name}: still pending at {until}");
                    if matches!(kind, Kind::Voice) {
                        assert_eq!(rig.state(), pending(true), "{name}: speech at {until}");
                    }
                }
                assert_eq!(rig.state(), pending(false), "{name}: counting again");
                // The script ends 1 ms before the pause does.
                rig.at(script[script.len() - 1].0 + 1).await;
                assert_eq!(finished(task).await, accepted(route, text), "{name}");
            }
        })
        .await;
}

/// What a recognizer that lags reports once it is asked again.
enum Decoded {
    /// It took this many frames past the last speech and found no words in them.
    Past(usize),
    /// It took this many frames past the last speech, and this is one of the texts it found.
    Said(usize, RecognizerEvent),
}

#[tokio::test(start_paused = true)]
async fn a_submit_or_task_waits_for_the_recognizer_to_decode_the_speech_heard_after_it() {
    use Decoded::{Past, Said};
    use Kind::{Quiet, Voice};
    use RecognizerEvent::{Final, Partial};
    struct Case {
        name: &'static str,
        ending: RecognizerEvent,
        /// What is heard before the ending arrives at 1000, and after it.
        before: &'static [(u64, Kind)],
        after: &'static [(u64, Kind)],
        decoded: Vec<Decoded>,
        ends: CaptureOutcome,
    }
    let more_after: &[_] = &[(1500, Quiet), (1900, Voice)];
    let submit = || Final("Hello submit".to_owned());
    let submitted = || accepted(CaptureRoute::Submit, "Hello");
    let kept = |text: &str| CaptureOutcome::Cancelled {
        dictated: Some(text.to_owned()),
    };
    let cases = [
        Case {
            name: "late words after a final",
            ending: submit(),
            before: &[(1000, Quiet)],
            after: more_after,
            decoded: vec![
                Past(20),
                Said(22, Partial("and more".to_owned())),
                Said(30, Final("and more".to_owned())),
            ],
            ends: kept("Hello submit and more"),
        },
        Case {
            name: "late words after a partial",
            ending: Partial("Hello submit".to_owned()),
            before: &[(1000, Quiet)],
            after: more_after,
            decoded: vec![Said(8, Final("Hello submit and more".to_owned()))],
            ends: kept("Hello submit and more"),
        },
        Case {
            name: "late words in the same step as the final that settles the ending",
            ending: Partial("Hello submit".to_owned()),
            before: &[(1000, Quiet)],
            after: more_after,
            decoded: vec![Said(8, submit()), Said(8, Final("and more".to_owned()))],
            ends: kept("Hello submit and more"),
        },
        Case {
            name: "late words said before the final arrived",
            ending: submit(),
            before: &[(600, Quiet), (1000, Voice)],
            after: &[],
            decoded: vec![Said(8, Final("and more".to_owned()))],
            ends: kept("Hello submit and more"),
        },
        Case {
            name: "no words in the later sound",
            ending: submit(),
            before: &[(1000, Quiet)],
            after: more_after,
            decoded: vec![Past(0), Past(24), Past(25)],
            ends: submitted(),
        },
        Case {
            name: "no words in the sound before the final arrived",
            ending: submit(),
            before: &[(600, Quiet), (1000, Voice)],
            after: &[],
            decoded: vec![Past(0), Past(24), Past(25)],
            ends: submitted(),
        },
        Case {
            name: "no words after a task",
            ending: Final("open google.com".to_owned()),
            before: &[(1000, Quiet)],
            after: more_after,
            decoded: vec![Past(24), Past(25)],
            ends: accepted(CaptureRoute::Task, "open google.com"),
        },
        Case {
            name: "noise that is not speech",
            ending: submit(),
            before: &[(1000, Quiet)],
            after: &[(1500, Quiet), (1900, Kind::Hiss)],
            decoded: vec![],
            ends: submitted(),
        },
    ];
    LocalSet::new()
        .run_until(async {
            for case in cases {
                let name = case.name;
                let waiting_for_quiet = |rig: &Rig| {
                    matches!(
                        rig.state(),
                        EngineState::PendingEnding {
                            waiting_for_quiet: true,
                            ..
                        }
                    )
                };
                let (mut rig, engine, frames) = Rig::new(COMMANDS);
                let _previews = rig.show_live_submit_previews();
                let task = capture_task(engine, frames);
                rig.open().await;
                for (until, kind) in case.before {
                    rig.feed_until(*until, *kind).await;
                }
                rig.server.decoded(ms(FRAME_MS), Some(case.ending));
                settle().await;
                for (until, kind) in case.after {
                    rig.feed_until(*until, *kind).await;
                }
                while waiting_for_quiet(&rig) {
                    rig.feed_until(rig.now() / FRAME_MS * FRAME_MS + FRAME_MS, Quiet)
                        .await;
                }
                // The last frame sent is the quiet one that started the countdown.
                let spoken = rig.sent().len() - 1;
                let due = if case.decoded.is_empty() {
                    3500
                } else {
                    rig.now() + 2500
                };
                rig.feed_until(due - 1, Quiet).await;
                assert!(!task.is_finished(), "{name}: the countdown is running");
                if !case.decoded.is_empty() {
                    rig.feed_until(due + 700, Quiet).await;
                }
                for decoded in case.decoded {
                    assert!(!task.is_finished(), "{name}: speech is still undecoded");
                    let (past, event) = match decoded {
                        Past(past) => (past, None),
                        Said(past, event) => (past, Some(event)),
                    };
                    let frames = spoken + past;
                    assert!(rig.sent().len() >= frames, "{name}: the audio was sent");
                    rig.server
                        .decoded(ms(FRAME_MS) * u32::try_from(frames).unwrap(), event);
                    settle().await;
                }
                rig.at(rig.now() + 1).await;
                if matches!(case.ends, CaptureOutcome::Cancelled { .. }) {
                    rig.feed_until(9000, Quiet).await;
                    assert!(!task.is_finished(), "{name}: the words withdrew it");
                    rig.handle.cancel();
                } else {
                    assert_eq!(rig.started(Cue::Accepted).len(), 1, "{name}: at once");
                }
                assert_eq!(finished(task).await, case.ends, "{name}");
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_recognizer_that_keeps_up_submits_when_the_pause_ends_and_audio_is_held_as_before() {
    use RecognizerEvent::{Final, Partial};
    LocalSet::new()
        .run_until(async {
            // A partial arms its ending with the third quiet frame after it, at 1200.
            for (event, holds, commit) in [
                (Final as fn(String) -> _, true, 3500),
                (Partial, false, 3700),
            ] {
                let (mut rig, engine, frames) = Rig::new("{}");
                let _previews = rig.show_live_submit_previews();
                let task = capture_task(engine, frames);
                rig.open().await;
                let keep_up = async |until, kind| {
                    while rig.now() + FRAME_MS <= until {
                        rig.feed_until(rig.now() + FRAME_MS, kind).await;
                        let frames = u32::try_from(rig.sent().len()).unwrap();
                        rig.server.decoded(ms(FRAME_MS) * frames, None);
                        settle().await;
                    }
                };
                keep_up(500, Kind::Voice).await;
                keep_up(1000, Kind::Quiet).await;
                rig.at(1000).await;
                let sent = rig.sent().len();
                rig.server.decoded(
                    ms(FRAME_MS) * u32::try_from(sent).unwrap(),
                    Some(event("Hello submit".to_owned())),
                );
                settle().await;
                keep_up(commit - 1, Kind::Quiet).await;
                rig.at(commit - 1).await;
                assert_eq!(
                    rig.sent().len() == sent,
                    holds,
                    "audio is held after a final"
                );
                assert!(!task.is_finished(), "not before {commit}");
                rig.at(commit).await;
                assert_eq!(rig.started(Cue::Accepted), [commit]);
                assert_eq!(
                    finished(task).await,
                    accepted(CaptureRoute::Submit, "Hello")
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn words_recognized_while_the_countdown_waits_for_quiet_still_cancel_the_ending() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new(SLOW_PASTE);
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Hello paste that").await;
            rig.feed_until(2480, Kind::Quiet).await;
            rig.feed_until(3000, Kind::Voice).await;
            rig.partial("and also").await;
            assert_eq!(rig.started(Cue::Cancelled), [3000]);
            assert_eq!(
                rig.state(),
                EngineState::Capturing {
                    committed: "Hello paste that".to_owned(),
                    partial: Some("and also".to_owned()),
                    notice: None,
                }
            );
            rig.feed_until(6000, Kind::Quiet).await;
            assert!(!task.is_finished(), "the cancelled ending is not delivered");
            rig.handle.cancel();
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled {
                    dictated: Some("Hello paste that".to_owned())
                }
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn audio_held_back_by_a_cancelled_ending_is_sent_with_the_next_frame() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Hello submit").await;
            rig.feed_until(1200, Kind::Quiet).await;
            let before_ending: Vec<Frame> = (3..=12).map(quiet).collect();
            assert_eq!(tags(&rig.sent()), tags(&before_ending));

            rig.partial("hello again").await;
            assert_eq!(
                tags(&rig.sent()),
                tags(&before_ending),
                "a cancelled ending sends nothing by itself"
            );
            rig.feed_until(1280, Kind::Quiet).await;
            let held: Vec<Frame> = (13..=16).map(quiet).collect();
            assert_eq!(
                tags(&rig.sent()[10..]),
                tags(&held),
                "the three held frames and the new one"
            );

            rig.handle.cancel();
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled {
                    dictated: Some("Hello submit".to_owned())
                }
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn partial_endings_wait_for_quiet_keep_audio_flowing_and_yield_to_more_words() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            // "paste that" inside a sentence: speech returns before 240 ms of quiet.
            rig.partial("Hello paste that").await;
            rig.feed_until(1100, Kind::Quiet).await;
            rig.feed_until(1400, Kind::Voice).await;
            rig.partial("Hello paste that into the doc").await;
            rig.feed_until(2400, Kind::Quiet).await;
            assert_eq!(rig.started(Cue::Provisional).len(), 0);
            assert_eq!(rig.started(Cue::Cancelled).len(), 0);
            assert!(!task.is_finished());

            // An armed ending leaves every frame going to the recognizer, and more words cancel it.
            rig.partial("Hello paste that into the doc paste that")
                .await;
            rig.feed_until(2800, Kind::Quiet).await;
            assert_eq!(rig.started(Cue::Provisional).len(), 1);
            let sent = rig.sent().len();
            rig.feed_until(3000, Kind::Quiet).await;
            assert_eq!(rig.sent().len(), sent + 2);
            rig.partial("Hello paste that into the doc paste that please")
                .await;
            assert_eq!(rig.started(Cue::Cancelled), [3000]);
            rig.feed_until(5000, Kind::Quiet).await;
            assert!(!task.is_finished());

            // "never mind" acts from a partial once it has been quiet, with no further pause.
            rig.partial("Hello never mind").await;
            rig.feed_until(5400, Kind::Quiet).await;
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled {
                    dictated: Some("Hello".to_owned())
                }
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_spoken_never_mind_cancels_at_once_and_keeps_what_was_dictated_before_it_without_the_phrase()
 {
    LocalSet::new()
        .run_until(async {
            // (config, finals, what is kept, provisional cues played before "never mind")
            for (config, finals, dictated, provisional) in [
                (
                    "{}",
                    &["Second check that I drop. Never mind."][..],
                    Some("Second check that I drop."),
                    0,
                ),
                ("{}", &["Draft words", "never mind"], Some("Draft words"), 0),
                (
                    "{}",
                    &["First part.", "Second part. Never mind."],
                    Some("First part. Second part."),
                    0,
                ),
                ("{}", &["never mind"], None, 0),
                // A command waiting out its pause.
                (
                    COMMANDS,
                    &["open google.com", "never mind"],
                    Some("open google.com"),
                    1,
                ),
            ] {
                let (mut rig, engine, frames) = Rig::new(config);
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                for words in finals {
                    rig.finals(words).await;
                }
                assert_eq!(rig.started(Cue::Cancelled), [1000], "{finals:?}");
                rig.at(1100).await;
                assert!(task.is_finished(), "no pause is waited out: {finals:?}");
                assert_eq!(
                    rig.started(Cue::Provisional).len(),
                    provisional,
                    "{finals:?}"
                );
                assert_eq!(rig.server.calls().last(), Some(&FakeCall::Cancel));
                assert!(rig.gate.is_enabled(), "{finals:?}");
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Cancelled {
                        dictated: dictated.map(str::to_owned)
                    },
                    "{finals:?}"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_new_ending_withholds_audio_again_after_speech_was_relayed() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Hello submit").await;
            rig.show_live_submit().await;
            rig.feed_until(1760, Kind::Quiet).await;
            rig.feed_until(2000, Kind::Voice).await;
            rig.finals("submit").await;
            rig.show_live_submit().await;
            let sent = rig.sent().len();
            rig.feed_until(2640, Kind::Quiet).await;
            assert_eq!(rig.sent().len(), sent, "quiet audio is held again");
            rig.handle.cancel();
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled {
                    dictated: Some("Hello submit".to_owned())
                }
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn quiet_hiss_does_not_count_as_speech_to_a_pending_ending() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(880, Kind::Quiet).await;
            rig.feed_until(1000, Kind::Voice).await;
            rig.finals("Hello paste that").await;
            let waiting = |waiting_for_quiet| EngineState::PendingEnding {
                route: CaptureRoute::Paste,
                text: "Hello".to_owned(),
                waiting_for_quiet,
                preview: None,
            };
            assert_eq!(rig.state(), waiting(true));
            rig.feed_until(1360, Kind::Hiss).await;
            assert_eq!(rig.state(), waiting(false));
            rig.handle.cancel();
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled {
                    dictated: Some("Hello".to_owned())
                }
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_final_that_continues_after_an_ending_cancels_it_with_a_cue() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Hello submit").await;
            rig.show_live_submit().await;
            rig.feed_until(1500, Kind::Quiet).await;
            rig.finals("and then some more").await;
            assert_eq!(rig.started(Cue::Cancelled), [1500]);
            assert_eq!(
                rig.state(),
                EngineState::Capturing {
                    committed: "Hello submit and then some more".to_owned(),
                    partial: None,
                    notice: None,
                }
            );
            rig.feed_until(6000, Kind::Quiet).await;
            assert!(!task.is_finished(), "the cancelled ending is not delivered");
            rig.handle.cancel();
            assert_eq!(
                finished(task).await,
                CaptureOutcome::Cancelled {
                    dictated: Some("Hello submit and then some more".to_owned())
                }
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn live_submit_waits_for_preview_and_keeps_the_full_pause_after_it_is_shown() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Run tests submit").await;
            let preview = rig.live_submit_preview("Run tests", false).await;
            rig.feed_until(1400, Kind::Quiet).await;
            assert!(!task.is_finished(), "must wait for preview before counting");
            preview.shown();
            settle().await;
            rig.feed_until(1400 + 2499, Kind::Quiet).await;
            assert!(
                !task.is_finished(),
                "full cancellation interval runs after the review is shown"
            );
            rig.at(1400 + 2500).await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Submit, "Run tests")
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn live_submit_keeps_the_text_if_the_full_preview_is_not_visible() {
    LocalSet::new()
        .run_until(async {
            for (presented, reported, reason) in [
                (false, Some(PreviewError::TooLong), PreviewError::TooLong),
                (false, None, PreviewError::Unavailable),
                (
                    true,
                    Some(PreviewError::Unavailable),
                    PreviewError::Unavailable,
                ),
            ] {
                let (mut rig, engine, frames) = Rig::new("{}");
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                rig.finals("Run tests submit").await;
                let preview = rig.live_submit_preview("Run tests", false).await;
                if presented {
                    preview.shown();
                    settle().await;
                    rig.feed_until(2000, Kind::Quiet).await;
                }
                if let Some(error) = reported {
                    preview.failed(error);
                } else {
                    rig.feed_until(2000, Kind::Quiet).await;
                }
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Failed {
                        error: reason.into(),
                        recoverable_text: Some("Run tests".to_owned()),
                    }
                );
                assert_eq!(rig.started(Cue::Accepted).len(), 0);
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn speaking_more_words_cancels_a_live_submit_preview_without_timing_out() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("Run tests submit").await;
            let _preview = rig.live_submit_preview("Run tests", false).await;
            rig.feed_until(1500, Kind::Quiet).await;
            rig.partial("actually wait").await;
            rig.feed_until(3000, Kind::Quiet).await;
            assert!(!task.is_finished(), "old preview timeout was cleared");
            rig.handle.cancel();
            assert!(matches!(
                finished(task).await,
                CaptureOutcome::Cancelled { .. }
            ));
        })
        .await;
}
