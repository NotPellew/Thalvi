//! Tests of what becomes of a finished capture: delivery, history, drafts, learned fields and the final status.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::{Delivery, Finished};
use thalvi_desktop::draft::Drafts;
use thalvi_desktop::engine::{CaptureError, CaptureOutcome};
use thalvi_desktop::history::Store as History;
use thalvi_desktop::hold::{HoldInput, Presses, Refusal};
use thalvi_desktop::host::HostError;
use thalvi_desktop::learn::Learning;
use thalvi_desktop::metrics::{Event, Recorder};
use tokio::sync::{oneshot, watch};
use tokio::task::LocalSet;

use super::*;
use crate::runner::settle::{Settling, delivered, noted, told, undelivered};
use crate::status::{Failure, FailureKind, Mode};

fn request(route: CaptureRoute, text: &str) -> CaptureOutcome {
    CaptureOutcome::Accepted(thalvi_desktop::capture::CaptureRequest {
        route,
        text: text.to_owned(),
    })
}

/// Settles `outcome` as `ended` and returns what the host, the history and the draft saw.
async fn settled(
    outcome: &CaptureOutcome,
    ended: bool,
    length_stop: bool,
    expected_entries: usize,
    cleanup: Option<&(String, Option<String>)>,
) -> (
    Option<Finished>,
    Vec<&'static str>,
    Vec<thalvi_desktop::history::Entry>,
    Option<thalvi_desktop::draft::DraftView>,
) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "thalvi-runner-test-{}-{}-{}",
        std::process::id(),
        ended,
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let host = TestHost::default();
    let delivery = Delivery::new(host.clone());
    let recorder = Recorder::disabled();
    let history = Arc::new(History::at(dir.join("history.json")));
    let drafts = Arc::new(Drafts::default());
    let config = DesktopConfig::from_json_str("{}").unwrap();
    let bound = delivery.bind(&recorder).await;
    let (_input, state) = HoldInput::new();
    let mut key = Presses::new(state);
    let learning = Arc::new(Learning::default());
    let (watch_enabled, _) = watch::channel(true);
    let mut watch_cancel = None;
    let finished = Settling {
        delivery: &delivery,
        history: &history,
        drafts: &drafts,
        config: &config,
        recorder: &recorder,
        dictation: Some(recorder.begin()),
        length_stop,
        learning: &learning,
        watch_enabled: &watch_enabled,
        watch_cancel: &mut watch_cancel,
    }
    .settle(outcome, cleanup, ended, &bound, &mut key, |_, _| {})
    .await;
    // The history is written on a blocking thread: wait for what it will hold.
    let entries = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let entries = history.list().unwrap();
            if entries.len() >= expected_entries {
                return entries;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the history entry was never written");
    let _ = std::fs::remove_dir_all(&dir);
    let calls = host.0.lock().unwrap().clone();
    (finished, calls, entries, drafts.view())
}

async fn settle_watching(
    host: TestHost,
    config: &str,
    outcome: &CaptureOutcome,
    dir: &std::path::Path,
) -> (
    Option<Finished>,
    Arc<History>,
    Arc<Drafts>,
    Arc<Learning>,
    watch::Sender<bool>,
    Option<oneshot::Sender<()>>,
) {
    let delivery = Delivery::new(host);
    let config = DesktopConfig::from_json_str(config).unwrap();
    let history = Arc::new(History::at(dir.join("history.json")));
    let drafts = Arc::new(Drafts::default());
    let learning = Arc::new(Learning::default());
    let (enabled, enabled_rx) = watch::channel(true);
    let mut cancel = None;
    let bound = delivery.bind(&Recorder::disabled()).await;
    let (_input, state) = HoldInput::new();
    let mut key = Presses::new(state);
    let finished = Settling {
        delivery: &delivery,
        history: &history,
        drafts: &drafts,
        config: &config,
        recorder: &Recorder::disabled(),
        dictation: None,
        length_stop: false,
        learning: &learning,
        watch_enabled: &enabled,
        watch_cancel: &mut cancel,
    }
    .settle(outcome, None, false, &bound, &mut key, |_, _| {})
    .await;
    let _ = enabled_rx;
    (finished, history, drafts, learning, enabled, cancel)
}

#[tokio::test]
async fn a_paste_with_learning_on_sets_the_history_and_draft_fixes_and_offers_the_name() {
    let dir = std::env::temp_dir().join(format!("thalvi-learning-runner-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let source = FakeFieldSource::default();
    source.text("before Cyber X2 after");
    source.text("before Cybrex2 after");
    source.end(thalvi_desktop::learn::FieldEnd::FocusLeft);
    let host = TestHost::watching(source.clone());
    let (finished, history, drafts, learning, _enabled, _cancel) = settle_watching(
        host.clone(),
        r#"{"stt":{"learn_from_corrections":true}}"#,
        &request(CaptureRoute::Paste, "Cyber X2"),
        &dir,
    )
    .await;
    assert!(finished.expect("a delivered paste").delivered);
    assert!(host.calls().contains(&"watch_field"));

    let view = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let view = learning.view();
            if !view.suggestions.is_empty() {
                return view;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the field watch ended");
    assert_eq!(view.suggestions[0].word, "Cybrex2");
    assert_eq!(view.suggestions[0].heard, "Cyber X2");

    let entries = history.list().unwrap();
    assert_eq!(entries[0].text, "Cyber X2");
    assert_eq!(
        entries[0].corrected.as_deref(),
        Some("Cybrex2"),
        "the fix is saved before Settings is told to reread History"
    );
    let draft = drafts.view().expect("the draft is shown");
    assert_eq!(draft.original, "Cyber X2");
    assert_eq!(draft.text, "Cybrex2");
    assert_eq!(draft.corrected.as_deref(), Some("Cybrex2"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn turning_the_learning_switch_on_and_off_starts_then_stops_the_field_listener() {
    LocalSet::new()
        .run_until(async {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let recorder = Arc::clone(&calls);
            let script = FedRun::configured(
                false,
                false,
                FedOptions {
                    switches: HostSwitches {
                        learn_fields: Arc::new(move |on| {
                            recorder.lock().unwrap().push(on);
                            Ok(())
                        }),
                        ..FedOptions::default().switches
                    },
                    ..FedOptions::default()
                },
            );
            let mut on = feed_config();
            on.stt.learn_from_corrections = true;
            script.link.send(Control::Apply(Box::new(on)));
            tokio::time::timeout(WAIT, async {
                loop {
                    if calls.lock().unwrap().as_slice() == [false, true] {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the switch on did not start the listener");

            script.link.send(Control::Apply(Box::new(feed_config())));
            tokio::time::timeout(WAIT, async {
                loop {
                    if calls.lock().unwrap().as_slice() == [false, true, false] {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the switch off did not stop the listener");
            script.stop().await;
        })
        .await;
}

#[tokio::test]
async fn the_paste_keys_switch_reaches_the_host_at_start_and_when_an_applied_config_changes_it() {
    LocalSet::new()
        .run_until(async {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let recorder = Arc::clone(&calls);
            let mut config = feed_config();
            config.gnome_paste = true;
            let script = FedRun::configured(
                false,
                false,
                FedOptions {
                    config,
                    switches: HostSwitches {
                        paste_keys: Arc::new(move |on| {
                            recorder.lock().unwrap().push(on);
                            Ok(())
                        }),
                        ..FedOptions::default().switches
                    },
                    ..FedOptions::default()
                },
            );
            tokio::time::timeout(WAIT, async {
                loop {
                    if calls.lock().unwrap().as_slice() == [true] {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the switch at start did not reach the host");

            script.link.send(Control::Apply(Box::new(feed_config())));
            tokio::time::timeout(WAIT, async {
                loop {
                    if calls.lock().unwrap().as_slice() == [true, false] {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the changed switch did not reach the host");
            script.stop().await;
        })
        .await;
}

#[tokio::test]
async fn a_paste_keys_failure_that_is_not_unsupported_is_logged_and_an_unsupported_one_is_not() {
    LocalSet::new()
        .run_until(async {
            for (error, expected) in [
                (
                    HostError::NothingTyped("thalvi paste-keys probe".to_owned()),
                    1,
                ),
                (
                    HostError::Unsupported("thalvi paste-keys probe".to_owned()),
                    0,
                ),
            ] {
                let calls = Arc::new(Mutex::new(Vec::new()));
                let seen = Arc::clone(&calls);
                let failure = error.clone();
                let mut config = feed_config();
                config.gnome_paste = true;
                let script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        config,
                        switches: HostSwitches {
                            paste_keys: Arc::new(move |on| {
                                seen.lock().unwrap().push(on);
                                Err(failure.clone())
                            }),
                            ..FedOptions::default().switches
                        },
                        ..FedOptions::default()
                    },
                );
                tokio::time::timeout(WAIT, async {
                    loop {
                        if !calls.lock().unwrap().is_empty() {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("the switch reached the host");
                script.stop().await;
                let warned = take_warnings()
                    .iter()
                    .filter(|line| line.contains("The paste-keys switch could not be set"))
                    .count();
                assert_eq!(warned, expected, "{error}");
            }
        })
        .await;
}

#[tokio::test]
async fn only_a_paste_with_learning_on_arms_a_probe() {
    let dir = std::env::temp_dir().join(format!("thalvi-learning-gate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cases = [
        (
            "the switch on",
            r#"{"stt":{"learn_from_corrections":true}}"#,
            CaptureRoute::Paste,
            true,
        ),
        ("the switch off", "{}", CaptureRoute::Paste, false),
        (
            "a submit",
            r#"{"stt":{"learn_from_corrections":true}}"#,
            CaptureRoute::Submit,
            false,
        ),
    ];
    for (label, config, route, watches) in cases {
        let host = TestHost::watching(FakeFieldSource::default());
        let (_, _, _, _, _enabled, _cancel) =
            settle_watching(host.clone(), config, &request(route, "cyber x2"), &dir).await;
        assert_eq!(host.calls().contains(&"watch_field"), watches, "{label}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_field_limit_is_kept_for_the_switch() {
    let dir = std::env::temp_dir().join(format!("thalvi-learning-limit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let host = TestHost::limit(thalvi_desktop::learn::FieldLimit::NoAccessibility);
    let (_, _, _, learning, _enabled, _cancel) = settle_watching(
        host.clone(),
        r#"{"stt":{"learn_from_corrections":true}}"#,
        &request(CaptureRoute::Paste, "cyber x2"),
        &dir,
    )
    .await;
    let view = learning.view();
    assert_eq!(
        view.limit.as_deref(),
        Some("Thalvi can't reach this desktop's accessibility service."),
        "{view:?}"
    );
    assert_eq!(view.suggestions, Vec::new());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_newer_delivery_stops_the_watch_already_running() {
    let dir = std::env::temp_dir().join(format!("thalvi-learning-cancel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let source = FakeFieldSource::default();
    source.text("before cyber x2 after");
    for _ in 0..1000 {
        source.text("before Cybrex2 after");
    }
    let host = TestHost::watching(source.clone());
    let (_, _, _, learning, _enabled, mut cancel) = settle_watching(
        host,
        r#"{"stt":{"learn_from_corrections":true}}"#,
        &request(CaptureRoute::Paste, "cyber x2"),
        &dir,
    )
    .await;
    let mut changed = learning.changed();
    let before = *changed.borrow_and_update();
    // `Runner::capture` calls this before the next delivery is admitted.
    stop_watch(&mut cancel);
    assert!(
        cancel.is_none(),
        "the newer delivery took the old watch's cancel"
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            changed.changed().await.expect("the watch is still alive");
            if *changed.borrow_and_update() > before {
                return;
            }
        }
    })
    .await
    .expect("the older watch stopped when the newer capture arrived");
    assert!(
        source.reads() < 1000,
        "the watch did not run to its five-minute limit"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A learning watch held at a gate, with the runner and stores its effects are read from.
struct GatedWatch {
    on: DesktopConfig,
    link: EngineLink,
    runner: Runner<NoticeRig>,
    delivery: Arc<Delivery<TestHost>>,
    history: Arc<History>,
    drafts: Arc<Drafts>,
    learning: Arc<Learning>,
    recorder: Recorder,
    changed: watch::Receiver<u64>,
    waiting: oneshot::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
}

impl GatedWatch {
    fn new(dir: &std::path::Path, at_probe: bool) -> Self {
        let mut on =
            DesktopConfig::from_json_str(r#"{"stt":{"learn_from_corrections":true}}"#).unwrap();
        on.recordings.metrics = true;
        let source = FakeFieldSource::default();
        source.text("before Cyber X2 after");
        source.text("before Cybrex2 after");
        source.end(thalvi_desktop::learn::FieldEnd::FocusLeft);
        let (gate, waiting, release) = FieldGate::at(at_probe);
        let delivery = Arc::new(Delivery::new(TestHost::gated(source, gate)));
        let recorder = Recorder::in_dir(on.recordings, dir.join("metrics")).unwrap();
        let (link, ends, _) = EngineLink::wire(&on, false);
        let history = Arc::new(History::at(dir.join("history.json")));
        let drafts = Arc::new(Drafts::default());
        let learning = Arc::new(Learning::default());
        let changed = learning.changed();
        let mut runner = Runner::new(
            on.clone(),
            Arc::clone(&delivery),
            ends.control,
            ends.publisher,
            ends.level,
            ends.audio,
            Shared {
                rig: NoticeRig,
                key: ends.key,
                screen: ends.screen,
                quitting: ends.quitting,
                history: Arc::clone(&history),
                drafts: Arc::clone(&drafts),
                feeding: ends.feeding,
                paused: true,
                last_writing_window: ends.last_writing_window,
                learning: Arc::clone(&learning),
                watch_enabled: ends.watch_enabled,
                learn_fields: ends.learn_fields,
                paste_keys: ends.paste_keys,
            },
        );
        runner.set_learning(true);
        Self {
            on,
            link,
            runner,
            delivery,
            history,
            drafts,
            learning,
            recorder,
            changed,
            waiting,
            release,
        }
    }

    async fn apply(&mut self, label: &str, retune: bool) {
        let change = if retune {
            let mut settings = DesktopConfig::from_json_str(
                r#"{"stt":{"learn_from_corrections":true},"history":{"limit":5}}"#,
            )
            .unwrap();
            settings.recordings.metrics = true;
            settings
        } else {
            let mut off = self.on.clone();
            off.stt.learn_from_corrections = false;
            off
        };
        self.link.send(Control::Apply(Box::new(change)));
        let control = self
            .runner
            .control
            .try_recv()
            .expect("settings change was not queued");
        tokio::time::timeout(WAIT, Box::pin(self.runner.handle(control)))
            .await
            .expect("the runner applied the change without a rebuild");
        assert_eq!(
            self.runner.config.stt.learn_from_corrections, retune,
            "{label}: the switch was applied"
        );
        if !retune {
            let on = self.on.clone();
            self.link.send(Control::Apply(Box::new(on)));
            let control = self
                .runner
                .control
                .try_recv()
                .expect("settings change was not queued");
            tokio::time::timeout(WAIT, Box::pin(self.runner.handle(control)))
                .await
                .expect("the runner applied the change without a rebuild");
            assert!(self.runner.config.stt.learn_from_corrections, "{label}");
        }
    }
}

#[tokio::test]
async fn turning_learning_off_and_on_ends_a_blocked_watch_but_a_settings_change_keeps_it() {
    // (label, gate the probe rather than a field read, apply only an unrelated setting)
    let mut observations = Vec::new();
    for (label, at_probe, retune) in [
        ("probe; off then on", true, false),
        ("in-flight read; off then on", false, false),
        ("probe; settings change", true, true),
    ] {
        let dir = std::env::temp_dir().join(format!(
            "thalvi-learning-switch-watch-{}-{at_probe}-{retune}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut watch = GatedWatch::new(&dir, at_probe);
        let bound = watch.delivery.bind(&watch.recorder).await;
        let outcome = request(CaptureRoute::Paste, "Cyber X2");
        let finished = Settling {
            delivery: &watch.delivery,
            history: &watch.history,
            drafts: &watch.drafts,
            config: &watch.runner.config,
            recorder: &watch.recorder,
            dictation: None,
            length_stop: false,
            learning: &watch.learning,
            watch_enabled: &watch.runner.watch_enabled,
            watch_cancel: &mut watch.runner.watch_cancel,
        }
        .settle(
            &outcome,
            None,
            false,
            &bound,
            &mut watch.runner.key,
            |_, _| {},
        )
        .await;
        assert!(
            finished.expect("the paste was delivered").delivered,
            "{label}"
        );
        tokio::time::timeout(WAIT, &mut watch.waiting)
            .await
            .expect("the watch reached the gate")
            .expect("the gate is live");

        watch.apply(label, retune).await;

        watch.release.send(()).unwrap();
        tokio::time::timeout(WAIT, watch.changed.changed())
            .await
            .expect("the watch ended")
            .expect("the learning store is live");
        let entry = tokio::time::timeout(WAIT, async {
            loop {
                if let Some(entry) = watch.history.list().unwrap().into_iter().next() {
                    return entry;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the paste was stored in History");
        let draft = watch.drafts.view().expect("the draft is shown");
        watch.recorder.finish().await;
        let events = recorded_events(&dir.join("metrics"), Event::FieldWatch);
        assert_eq!(events.len(), 1, "{label}");
        let suggestions: Vec<_> = watch
            .learning
            .view()
            .suggestions
            .into_iter()
            .map(|suggestion| suggestion.word)
            .collect();
        observations.push((
            label,
            retune,
            entry.corrected,
            draft.corrected,
            events[0]["outcome"].as_str().map(str::to_owned),
            suggestions,
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
    for (label, retune, history, draft, outcome, suggestions) in observations {
        let corrected = retune.then_some("Cybrex2");
        assert_eq!(history.as_deref(), corrected, "{label}: History");
        assert_eq!(draft.as_deref(), corrected, "{label}: the draft");
        assert_eq!(
            outcome.as_deref(),
            Some(if retune { "corrected" } else { "ended:cancel" }),
            "{label}"
        );
        assert_eq!(
            suggestions,
            corrected.into_iter().map(str::to_owned).collect::<Vec<_>>(),
            "{label}"
        );
    }
}

#[tokio::test]
async fn a_capture_with_text_is_kept_once_and_reaches_no_host_when_a_control_ended_it() {
    use thalvi_desktop::draft::DraftOutcome;
    use thalvi_desktop::history::Outcome;

    // (outcome, ended, host calls, history outcome, window, draft outcome)
    type Case = (
        CaptureOutcome,
        bool,
        Vec<&'static str>,
        Outcome,
        Option<&'static str>,
        Option<DraftOutcome>,
    );
    let cases: Vec<Case> = vec![
        (
            request(CaptureRoute::Paste, "hello world"),
            false,
            vec!["deliver"],
            Outcome::Accepted,
            Some("Editor"),
            Some(DraftOutcome::Delivered),
        ),
        (
            request(CaptureRoute::Paste, "hello world"),
            true,
            vec![],
            Outcome::Cancelled,
            Some("Editor"),
            Some(DraftOutcome::Cancelled),
        ),
        (
            request(CaptureRoute::Submit, "hello world"),
            true,
            vec![],
            Outcome::Cancelled,
            Some("Editor"),
            Some(DraftOutcome::Cancelled),
        ),
        (
            request(CaptureRoute::Control, "play One on Spotify"),
            true,
            vec![],
            Outcome::Cancelled,
            None,
            None,
        ),
        // A task's text is a command: kept in the history, never offered as a draft.
        (
            request(CaptureRoute::Task, "open the docs"),
            true,
            vec![],
            Outcome::Cancelled,
            None,
            None,
        ),
        (
            CaptureOutcome::Cancelled {
                dictated: Some("hello world".to_owned()),
            },
            true,
            vec![],
            Outcome::Cancelled,
            Some("Editor"),
            Some(DraftOutcome::Cancelled),
        ),
        // The clipboard is a host action too: a failed capture's text is not copied.
        (
            CaptureOutcome::Failed {
                error: thalvi_desktop::engine::CaptureError::MicStopped,
                recoverable_text: Some("hello world".to_owned()),
            },
            true,
            vec![],
            Outcome::Failed,
            Some("Editor"),
            Some(DraftOutcome::Failed),
        ),
    ];
    for (case, (outcome, ended, calls, history, window, draft)) in cases.into_iter().enumerate() {
        let label = format!("case {case}: {outcome:?}, ended {ended}");
        let (finished, seen, entries, view) = settled(&outcome, ended, false, 1, None).await;
        assert_eq!(finished.is_some(), !ended, "{label}");
        assert_eq!(seen, calls, "{label}");
        assert_eq!(entries.len(), 1, "{label}");
        assert_eq!(entries[0].outcome, history, "{label}");
        assert_eq!(entries[0].target.as_deref(), window, "{label}");
        assert!(
            entries[0].dictation.is_some(),
            "{label}: names its recordings"
        );
        assert_eq!(view.as_ref().map(|view| view.outcome), draft, "{label}");
        if let Some(view) = view {
            assert_eq!(view.id, 1, "{label}: offered once");
            assert_eq!(view.original, "hello world", "{label}");
        }
    }
}

#[tokio::test]
async fn a_capture_the_speech_server_cut_short_is_kept_as_cut_short_in_history() {
    for length_stop in [true, false] {
        let outcome = request(CaptureRoute::Paste, "hello world");
        let (_, _, entries, _) = settled(&outcome, false, length_stop, 1, None).await;
        assert_eq!(entries[0].length_stop, length_stop);
    }
}

#[tokio::test]
async fn a_draft_keeps_the_words_before_cleanup_only_when_they_are_given() {
    for (case, how, raw, expected_raw, expected_history) in [
        (
            "cleanup changed the text",
            Some("cleaned"),
            Some("raw words"),
            Some("raw words"),
            Some("cleaned"),
        ),
        (
            "cleanup failed or changed nothing",
            Some("raw: failed"),
            None,
            None,
            Some("raw: failed"),
        ),
        ("no cleanup", None, None, None, None),
    ] {
        let cleanup = how.map(|how| (how.to_owned(), raw.map(str::to_owned)));
        let (_, _, entries, view) = settled(
            &request(CaptureRoute::Paste, "cleaned text"),
            false,
            false,
            1,
            cleanup.as_ref(),
        )
        .await;
        assert_eq!(
            view.as_ref().and_then(|view| view.raw.as_deref()),
            expected_raw,
            "{case}: the draft"
        );
        assert_eq!(
            entries[0].cleanup.as_deref(),
            expected_history,
            "{case}: the history"
        );
    }
}

#[test]
fn only_a_capture_that_was_not_delivered_fails_as_a_delivery() {
    let finished = |delivered| Finished {
        delivered,
        maybe_partial: false,
        in_window: false,
        notice: "Done.".to_owned(),
        headline: "Done".to_owned(),
        causes: Vec::new(),
        task_target: None,
        field: None,
    };
    assert_eq!(
        delivered(
            Some(finished(false)),
            Some(CaptureRoute::Paste),
            FailureKind::Delivery
        ),
        Mode::Failed(Failure {
            notice: "Done.".to_owned(),
            headline: "Done".to_owned(),
            causes: Vec::new(),
            kind: FailureKind::Delivery,
        }),
    );
    assert_eq!(
        delivered(
            Some(finished(true)),
            Some(CaptureRoute::Paste),
            FailureKind::Delivery
        ),
        Mode::Done {
            route: CaptureRoute::Paste,
            notice: "Done.".to_owned(),
            in_window: false,
        },
    );
}

#[test]
fn a_failed_capture_blames_the_recognizer_only_when_it_could_not_take_the_capture() {
    use thalvi_desktop::recognizer::SpeechSource;

    let speech = || SpeechSource::direct("Realtime", "ws://127.0.0.1:9".to_owned());
    let failed = |error| CaptureOutcome::Failed {
        error,
        recoverable_text: None,
    };
    for (case, outcome, expected) in [
        (
            "not ready",
            failed(CaptureError::NotReady {
                waited: Duration::from_secs(5),
                speech: speech(),
            }),
            FailureKind::Recognizer,
        ),
        (
            "downloading",
            failed(CaptureError::ModelDownloading {
                speech: speech(),
                percent: 40,
            }),
            FailureKind::Recognizer,
        ),
        (
            "microphone",
            failed(CaptureError::MicStopped),
            FailureKind::Delivery,
        ),
        (
            "accepted",
            CaptureOutcome::Cancelled { dictated: None },
            FailureKind::Delivery,
        ),
    ] {
        assert_eq!(undelivered(&outcome), expected, "{case}");
    }
}

#[test]
fn what_the_capture_told_is_kept_beside_the_result_and_not_lost_to_it() {
    let done = Mode::Done {
        route: CaptureRoute::Paste,
        notice: "Delivered.".to_owned(),
        in_window: true,
    };
    let failure = Failure {
        kind: FailureKind::Delivery,
        notice: "It failed.".to_owned(),
        headline: "Failed".to_owned(),
        causes: Vec::new(),
    };
    let note = || {
        Some("Cleanup failed: the chat model took too long. Used the words as heard.".to_owned())
    };
    assert_eq!(
        noted(done.clone(), note()),
        Mode::Done {
            route: CaptureRoute::Paste,
            notice:
                "Cleanup failed: the chat model took too long. Used the words as heard. Delivered."
                    .to_owned(),
            in_window: true,
        }
    );
    assert_eq!(
        noted(Mode::Failed(failure.clone()), note()),
        Mode::Failed(Failure {
            notice:
                "Cleanup failed: the chat model took too long. Used the words as heard. It failed."
                    .to_owned(),
            ..failure
        })
    );
    assert_eq!(
        noted(done.clone(), None),
        done,
        "nothing told, nothing added"
    );
    assert_eq!(
        noted(Mode::Idle, note()),
        Mode::Idle,
        "a cancelled capture shows nothing"
    );
}

#[test]
fn presses_that_started_nothing_are_told_without_replacing_the_result() {
    let failure = |notice: &str| Failure {
        kind: FailureKind::Other,
        notice: notice.to_owned(),
        headline: "Nothing was pasted".to_owned(),
        causes: vec!["cause".to_owned()],
    };
    let done = Mode::Done {
        route: CaptureRoute::Paste,
        notice: "Delivered.".to_owned(),
        in_window: true,
    };
    assert_eq!(
        told(done.clone(), &[]),
        done,
        "nothing ignored, nothing told"
    );
    assert_eq!(
        told(
            done,
            &[Refusal::Delivering, Refusal::Capturing, Refusal::Delivering]
        ),
        Mode::Done {
            route: CaptureRoute::Paste,
            notice: format!(
                "Delivered. {} {}",
                Refusal::Delivering.notice(),
                Refusal::Capturing.notice()
            ),
            in_window: true,
        },
        "each reason once, the delivery still reported"
    );
    assert_eq!(
        told(Mode::Failed(failure("It failed.")), &[Refusal::TooQuick]),
        Mode::Failed(Failure {
            kind: FailureKind::Other,
            notice: format!("It failed. {}", Refusal::TooQuick.notice()),
            ..failure("")
        }),
    );
    assert_eq!(
        told(Mode::Idle, &[Refusal::Capturing]),
        Mode::Failed(Failure {
            kind: FailureKind::Other,
            notice: Refusal::Capturing.notice().to_owned(),
            headline: "Dictating — key ignored".to_owned(),
            causes: Vec::new(),
        }),
        "a cancelled capture has no result to add to"
    );
}
