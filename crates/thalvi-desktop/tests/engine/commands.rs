//! Commands that run without a spoken ending.

use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::cues::Cue;
use thalvi_desktop::engine::{CaptureOutcome, EngineState};
use tokio::task::LocalSet;

use super::*;

#[tokio::test(start_paused = true)]
async fn a_whole_capture_command_runs_after_the_task_pause_and_an_explicit_ending_still_wins() {
    // (what is recognized and when, the route and text delivered, the provisional cues, when it is delivered)
    type Case = (
        &'static [(u64, &'static str)],
        CaptureRoute,
        &'static str,
        &'static [u64],
        u64,
    );
    let cases: [Case; 9] = [
        (
            &[(1000, "open google.com")],
            CaptureRoute::Task,
            "open google.com",
            &[1000],
            3500,
        ),
        (
            &[(1000, "Open Google dot com.")],
            CaptureRoute::Task,
            "Open Google dot com.",
            &[1000],
            3500,
        ),
        (
            &[(1000, "open the project page")],
            CaptureRoute::Task,
            "open the project page",
            &[1000],
            3500,
        ),
        (
            &[(1000, "switch to editor")],
            CaptureRoute::Task,
            "switch to editor",
            &[1000],
            3500,
        ),
        (
            &[(1000, "open"), (1400, "google.com")],
            CaptureRoute::Task,
            "open google.com",
            &[1400],
            3900,
        ),
        (
            &[(1000, "open google.com paste that")],
            CaptureRoute::Paste,
            "open google.com",
            &[1000],
            1700,
        ),
        (
            &[(1000, "open google.com submit")],
            CaptureRoute::Submit,
            "open google.com",
            &[1000],
            3500,
        ),
        (
            &[(1000, "open google.com do that")],
            CaptureRoute::Task,
            "open google.com",
            &[1000],
            3500,
        ),
        // The command is armed, then "do that" is said on its own: the spoken ending starts a fresh pause.
        (
            &[(1000, "open google.com"), (1200, "do that")],
            CaptureRoute::Task,
            "open google.com",
            &[1000, 1200],
            3700,
        ),
    ];
    LocalSet::new()
        .run_until(async {
            for (finals, route, text, provisional_at, commit) in cases {
                let (mut rig, engine, frames) = Rig::new(COMMANDS);
                let task = capture_task(engine, frames);
                rig.open().await;
                for (at, said) in finals {
                    rig.feed_until(*at, Kind::Quiet).await;
                    rig.partial(said).await;
                    rig.finals(said).await;
                }
                rig.show_live_submit().await;
                if route == CaptureRoute::Task && finals.len() == 1 {
                    assert_eq!(rig.state(), pending_task(text, false), "{finals:?}");
                }
                rig.feed_until(commit - 1, Kind::Quiet).await;
                assert!(!task.is_finished(), "{finals:?}: delivered early");
                rig.at(commit).await;
                assert_eq!(finished(task).await, accepted(route, text), "{finals:?}");
                assert_eq!(rig.started(Cue::Accepted), [commit], "{finals:?}");
                assert_eq!(rig.started(Cue::Provisional), provisional_at, "{finals:?}");
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn speech_during_a_command_pause_cancels_it_and_the_capture_goes_on_as_dictation() {
    LocalSet::new()
        .run_until(async {
            let (mut rig, engine, frames) = Rig::new(COMMANDS);
            let task = capture_task(engine, frames);
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("open google.com").await;
            rig.feed_until(2000, Kind::Quiet).await;
            rig.partial("and then").await;
            assert_eq!(rig.started(Cue::Cancelled), [2000]);
            assert_eq!(
                rig.state(),
                EngineState::Capturing {
                    committed: "open google.com".to_owned(),
                    partial: Some("and then".to_owned()),
                    notice: None,
                }
            );
            rig.feed_until(6000, Kind::Quiet).await;
            assert!(!task.is_finished(), "the cancelled command is not run");
            rig.finals("and then paste that").await;
            rig.feed_until(6699, Kind::Quiet).await;
            assert!(!task.is_finished());
            rig.at(6700).await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Paste, "open google.com and then")
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn text_that_is_not_the_whole_command_never_runs_without_an_ending() {
    LocalSet::new()
        .run_until(async {
            for said in [
                "I said open google.com yesterday",
                "open the file",
                "open google.com and then some",
            ] {
                let (mut rig, engine, frames) = Rig::new(COMMANDS);
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                rig.finals(said).await;
                rig.feed_until(8000, Kind::Quiet).await;
                assert!(!task.is_finished(), "{said}: nothing runs by itself");
                assert_eq!(rig.started(Cue::Provisional).len(), 0, "{said}");
                assert_eq!(
                    rig.state(),
                    EngineState::Capturing {
                        committed: said.to_owned(),
                        partial: None,
                        notice: None,
                    },
                    "{said}"
                );
                rig.handle.cancel();
                assert_eq!(
                    finished(task).await,
                    CaptureOutcome::Cancelled {
                        dictated: Some(said.to_owned())
                    },
                    "{said}"
                );
            }
        })
        .await;
}
