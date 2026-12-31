//! Frames published while the engine polls, and what a hold release waits for before it pastes.

use std::cell::RefCell;
use std::rc::Rc;

use thalvi_desktop::audio::AudioError;
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::cues::Cue;
use thalvi_desktop::engine::fakes::{FakeFrames, FrameFeed};
use thalvi_desktop::engine::{CaptureOutcome, EngineState, WakeTrigger};
use thalvi_desktop::frame::Frame;
use thalvi_desktop::hold::HoldInput;
use thalvi_desktop::metrics::Recorder;
use thalvi_desktop::recognizer::{FakeCall, RecognizerEvent};
use tokio::task::LocalSet;

use super::*;

enum Publication {
    BeforeRelease,
    Continuation { release: bool },
}

struct PublishDuringPoll {
    inner: FakeFrames,
    feed: FrameFeed,
    key: HoldInput,
    arm: Rc<std::cell::Cell<bool>>,
    waker: Rc<RefCell<Option<std::task::Waker>>>,
    publication: Publication,
}
impl thalvi_desktop::engine::FrameSource for PublishDuringPoll {
    async fn next(&mut self) -> Result<thalvi_desktop::frame::Queued, AudioError> {
        use std::future::Future;
        let Self {
            inner,
            feed,
            key,
            arm,
            waker,
            publication,
        } = self;
        let mut next = std::pin::pin!(thalvi_desktop::engine::FrameSource::next(inner));
        std::future::poll_fn(|cx| {
            *waker.borrow_mut() = Some(cx.waker().clone());
            let result = next.as_mut().poll(cx);
            if result.is_pending() && arm.replace(false) {
                match publication {
                    Publication::BeforeRelease => {
                        for id in 3..8 {
                            feed.send(voiced(id));
                        }
                        key.set(false);
                        for id in 8..13 {
                            feed.send(voiced(id));
                        }
                    }
                    Publication::Continuation { release } => {
                        if *release {
                            key.set(false);
                        }
                        for id in 20..23 {
                            feed.send(voiced(id));
                        }
                        return next.as_mut().poll(cx);
                    }
                }
            }
            result
        })
        .await
    }
}
#[tokio::test(start_paused = true)]
async fn a_frame_published_after_pending_poll_but_before_release_is_not_lost() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, mut engine, frames) = Rig::new("{}");
            let (_unused, dummy) = FakeFrames::new(&rig.gate);
            let feed = std::mem::replace(&mut rig.feed, dummy);
            let arm = Rc::new(std::cell::Cell::new(false));
            let waker = Rc::new(RefCell::new(None));
            let mut frames = PublishDuringPoll {
                inner: frames,
                feed,
                key: rig.key.clone(),
                arm: Rc::clone(&arm),
                waker: Rc::clone(&waker),
                publication: Publication::BeforeRelease,
            };
            let task = tokio::task::spawn_local(async move {
                assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                let outcome = capture(&mut engine, &mut frames, None).await;
                engine.finish().await;
                outcome
            });
            rig.press().await;
            rig.at(600).await;
            arm.set(true);
            waker.borrow().as_ref().unwrap().wake_by_ref();
            settle().await;
            rig.at(1000).await;
            rig.server.ready();
            settle().await;
            assert_eq!(
                rig.sent().len(),
                15,
                "pre-release frames arrived between the pending audio poll and the release poll"
            );
            rig.partial("hello world").await;
            rig.at(1500).await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "hello world")
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn continuation_published_during_a_poll_reaches_the_recognizer_only_while_the_key_is_down() {
    LocalSet::new()
        .run_until(async {
            for release in [false, true] {
                let (mut rig, mut engine, frames) = Rig::new(SLOW_PASTE);
                let (_unused, dummy) = FakeFrames::new(&rig.gate);
                let feed = std::mem::replace(&mut rig.feed, dummy);
                let arm = Rc::new(std::cell::Cell::new(false));
                let waker = Rc::new(RefCell::new(None));
                let mut frames = PublishDuringPoll {
                    inner: frames,
                    feed,
                    key: rig.key.clone(),
                    arm: Rc::clone(&arm),
                    waker: Rc::clone(&waker),
                    publication: Publication::Continuation { release },
                };
                let task = tokio::task::spawn_local(async move {
                    assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                    capture(&mut engine, &mut frames, None).await
                });
                rig.press().await;
                rig.server.ready();
                rig.at(230).await;
                rig.finals("hello paste that").await;
                arm.set(true);
                waker.borrow().as_ref().unwrap().wake_by_ref();
                settle().await;
                let expected: Vec<Frame> = if release {
                    Vec::new()
                } else {
                    (20..23).map(voiced).collect()
                };
                assert_eq!(
                    tags(&rig.sent()),
                    tags(&expected),
                    "release={release}: continuation reaches recognition only while the key is down"
                );
                task.abort();
                let _ = task.await;
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_hold_release_triggers_a_silence_flush_and_pastes_as_soon_as_the_final_arrives() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new("{}");
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.say(1000, Say::Partial("hello world")).await;
            rig.release(1200).await;
            let sent = rig.sent();
            assert_eq!(
                tags(&sent[sent.len() - 10..]),
                vec![0; 10],
                "a release flushes silence frames at once"
            );
            rig.at(1220).await;
            rig.press_write().await;
            rig.release_write(1220).await;
            assert_eq!(
                rig.sent(),
                sent,
                "a second key press does not flush the released hold again"
            );
            assert!(!task.is_finished(), "waiting for the final result");
            rig.say(1250, Say::Final("hello world")).await;
            rig.at(1250).await;
            assert_eq!(
                rig.started(Cue::Accepted),
                [1250],
                "the arrival of the final pastes at once without waiting the limit"
            );
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "hello world")
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_hold_without_a_replaying_final_pastes_at_the_release_wait_or_the_recognizer_limit() {
    // (the recognizer's release limit, when the paste comes)
    let cases = [(None, 1450), (Some(ms(400)), 1600)];
    LocalSet::new()
        .run_until(async {
            for (limit, paste_at) in cases {
                let dir = record_dir("short-release-wait");
                let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
                let (mut rig, engine, frames) = Rig::recording("{}", recorder);
                if let Some(limit) = limit {
                    rig.server.release_limit(limit);
                }
                let task = hold_task(engine, frames);
                rig.hold().await;
                rig.say(1000, Say::Partial("partial text")).await;
                rig.release(1200).await;
                rig.at(paste_at - 1).await;
                assert!(!task.is_finished(), "{limit:?}: not yet at {paste_at}");
                assert!(
                    rig.started(Cue::Accepted).is_empty(),
                    "{limit:?}: no paste before the wait"
                );
                assert_eq!(
                    rig.state(),
                    EngineState::Capturing {
                        committed: String::new(),
                        partial: Some("partial text".to_owned()),
                        notice: None,
                    },
                    "{limit:?}: an ordinary release shows no finishing state during the wait"
                );
                rig.at(paste_at).await;
                assert_eq!(rig.started(Cue::Accepted), [paste_at], "{limit:?}");
                assert_eq!(
                    finished(task).await,
                    accepted(CaptureRoute::Paste, "partial text"),
                    "{limit:?}"
                );
                let waited = read_lines(&dir.join("metrics.jsonl"))
                    .into_iter()
                    .find(|line| line["event"] == "desktop_release_wait");
                assert!(
                    waited.is_none(),
                    "{limit:?}: a caught-up release records no finishing wait, only the model's latency: {waited:?}"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_hold_released_while_the_recognizer_is_behind_waits_for_its_final_and_pastes_it_all() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("release-wait-caught-up");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (mut rig, engine, frames) = Rig::recording("{}", recorder);
            rig.server.behind(true);
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.say(1000, Say::Partial("please bring all the coffee"))
                .await;
            rig.release(1200).await;
            rig.feed_until(1499, Kind::Quiet).await;
            assert!(
                rig.started(Cue::Accepted).is_empty(),
                "a recognizer still behind at the release is not cut off at the 250 ms wait"
            );
            assert_eq!(
                rig.state(),
                EngineState::Finishing {
                    route: CaptureRoute::Paste
                },
                "the overlay says the hold is finishing"
            );
            // A final for the stretches heard so far, while the rest of the queued audio is not
            // answered yet: it must not end the hold.
            rig.feed_until(2000, Kind::Quiet).await;
            rig.finals("please bring all the coffee").await;
            assert!(
                !task.is_finished(),
                "a final that covers only part of the audio does not end a hold that is behind"
            );
            assert!(
                rig.started(Cue::Accepted).is_empty(),
                "the hold keeps waiting while audio from before the release is unanswered"
            );
            rig.feed_until(2999, Kind::Quiet).await;
            assert!(!task.is_finished(), "the capture is still open");
            rig.server.behind(false);
            rig.at(3000).await;
            rig.finals("we have").await;
            assert_eq!(
                rig.started(Cue::Accepted),
                [3000],
                "the recognizer's final after it caught up pastes at once, with every word"
            );
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "please bring all the coffee we have")
            );
            let waited = read_lines(&dir.join("metrics.jsonl"))
                .into_iter()
                .find(|line| line["event"] == "desktop_release_wait")
                .expect("the finishing wait is recorded");
            assert_eq!(waited["outcome"], "caught_up", "{waited}");
            assert_eq!(waited["duration_ms"], 1800.0, "{waited}");
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_hold_ends_when_the_recognizer_answers_the_end_of_its_audio() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("release-wait-ended");
            let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
            let (mut rig, engine, frames) = Rig::recording("{}", recorder);
            rig.server.behind(true);
            let task = hold_task(engine, frames);
            rig.hold().await;
            rig.say(1000, Say::Partial("reduced our hosting")).await;
            rig.release(1200).await;
            rig.feed_until(1499, Kind::Quiet).await;
            assert_eq!(
                rig.state(),
                EngineState::Finishing {
                    route: CaptureRoute::Paste
                },
                "the overlay says the hold is finishing"
            );
            rig.finals("reduced our hosting bills").await;
            assert!(
                !task.is_finished(),
                "a final does not end a hold whose session is still behind"
            );
            rig.server.emit(Ok(RecognizerEvent::Ended));
            settle().await;
            assert_eq!(
                rig.started(Cue::Accepted),
                [1499],
                "the recognizer's answer for the end of the audio ends the hold at once"
            );
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "reduced our hosting bills")
            );
            let waited = read_lines(&dir.join("metrics.jsonl"))
                .into_iter()
                .find(|line| line["event"] == "desktop_release_wait")
                .expect("the finishing wait is recorded");
            assert_eq!(waited["outcome"], "caught_up", "{waited}");
            assert_eq!(waited["duration_ms"], 299.0, "{waited}");
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_hold_still_behind_fifteen_seconds_after_release_pastes_what_it_has_and_says_so() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, mut engine, mut frames) = Rig::new("{}");
            rig.server.behind(true);
            let task = tokio::task::spawn_local(async move {
                assert_eq!(engine.listen(&mut frames).await.unwrap(), WakeTrigger::Key);
                let outcome = capture(&mut engine, &mut frames, None).await;
                let note = engine.take_release_note();
                engine.finish().await;
                (outcome, note)
            });
            rig.hold().await;
            rig.say(1000, Say::Partial("please bring all the coffee")).await;
            rig.release(1200).await;
            rig.feed_until(1499, Kind::Quiet).await;
            assert!(
                rig.started(Cue::Accepted).is_empty(),
                "the hold waits past the 250 ms limit"
            );
            rig.feed_until(16_199, Kind::Quiet).await;
            assert!(
                rig.started(Cue::Accepted).is_empty(),
                "the bound is 15 s after the release"
            );
            rig.at(16_200).await;
            assert_eq!(
                rig.started(Cue::Accepted),
                [16_200],
                "still behind at the bound, the hold pastes what it has"
            );
            assert_eq!(
                finished(task).await,
                (
                    accepted(CaptureRoute::Paste, "please bring all the coffee"),
                    Some(
                        "The speech model was still catching up, so the end of the dictation may be missing."
                            .to_owned()
                    ),
                ),
                "the user is told the end may be missing"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_released_hold_while_behind_or_in_the_post_release_wait_delivers_nothing() {
    LocalSet::new()
        .run_until(async {
            for behind in [true, false] {
                let (mut rig, engine, frames) = Rig::new("{}");
                rig.server.behind(behind);
                let task = hold_task(engine, frames);
                rig.hold().await;
                rig.say(1000, Say::Final("hello")).await;
                rig.release(1200).await;
                if behind {
                    rig.feed_until(1500, Kind::Quiet).await;
                } else {
                    rig.at(1250).await;
                }
                rig.handle.cancel();
                settle().await;
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Cancelled {
                        dictated: Some("hello".to_owned())
                    },
                    "behind {behind}: a cancel during the finishing wait delivers nothing"
                );
                assert_eq!(rig.started(Cue::Accepted).len(), 0, "behind {behind}");
                assert_eq!(
                    rig.server.calls().last(),
                    Some(&FakeCall::Cancel),
                    "behind {behind}"
                );
            }
        })
        .await;
}
