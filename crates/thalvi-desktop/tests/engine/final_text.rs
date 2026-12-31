//! Replacements, number formatting and cleanup of the final text.

use serde_json::json;
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::cues::Cue;
use thalvi_desktop::engine::{
    CaptureOutcome, Captured, Cleanup, EngineState, Settled, WakeTrigger,
};
use thalvi_desktop::host::WindowApp;
use thalvi_desktop::metrics::{RecordKinds, Recorder};
use thalvi_desktop::secondary::Language;
use thalvi_desktop::writing::CLEANUP_PROMPT;
use tokio::task::LocalSet;

use super::*;

const ALL: RecordKinds = RecordKinds {
    metrics: true,
    text: true,
    audio: false,
};

/// A dictation that ends as a paste or a submit. Returns when the ending final arrived: the
/// dictation final, where a cleanup's 3 s limit starts.
async fn dictate(rig: &mut Rig, route: CaptureRoute) -> u64 {
    let said = match route {
        CaptureRoute::Submit => format!("{WORDS} submit"),
        _ => format!("{WORDS} paste that"),
    };
    rig.open().await;
    rig.feed_until(1000, Kind::Quiet).await;
    let decided = rig.now();
    rig.finals(&said).await;
    rig.feed_until(3499, Kind::Quiet).await;
    rig.at(3600).await;
    decided
}

type FinalTextRoute = (
    &'static str,
    &'static str,
    CaptureRoute,
    &'static str,
    &'static str,
    &'static str,
    Option<u64>,
);
// (name, config, route, the ending, the words, what is delivered, rewrites)
const FINAL_TEXT_ROUTES: &[FinalTextRoute] = &[
    (
        "on by default",
        "{}",
        CaptureRoute::Paste,
        "paste that",
        "I have fifteen open issues",
        "I have 15 open issues",
        Some(1),
    ),
    (
        "a lone one stays a word",
        "{}",
        CaptureRoute::Paste,
        "paste that",
        "a different one is fine, take two",
        "a different one is fine, take 2",
        Some(1),
    ),
    (
        "off",
        r#"{"writing": {"numbers_as_digits": false}}"#,
        CaptureRoute::Paste,
        "paste that",
        "I have fifteen open issues",
        "I have fifteen open issues",
        None,
    ),
    (
        "nothing to rewrite",
        "{}",
        CaptureRoute::Paste,
        "paste that",
        "I have 15 open issues",
        "I have 15 open issues",
        None,
    ),
    (
        "replacements and digits",
        r#"{"stt":{"replacements":[{"heard":"get hub","written":"GitHub"}]}}"#,
        CaptureRoute::Paste,
        "paste that",
        "push two fixes to get hub",
        "push 2 fixes to GitHub",
        Some(1),
    ),
    (
        "replacements with digits off",
        r#"{"stt":{"replacements":[{"heard":"get hub","written":"GitHub"}]},"writing":{"numbers_as_digits":false}}"#,
        CaptureRoute::Paste,
        "paste that",
        "push two fixes to get hub",
        "push two fixes to GitHub",
        None,
    ),
    (
        "spoken commands off by default",
        "{}",
        CaptureRoute::Paste,
        "paste that",
        "thanks comma see you new line Sam",
        "thanks comma see you new line Sam",
        None,
    ),
    (
        "a hashtag before a number by default",
        "{}",
        CaptureRoute::Paste,
        "paste that",
        "see hashtag 1195 please",
        "see #1195 please",
        None,
    ),
    (
        "spoken commands between replacements and numbers",
        r#"{"stt":{"replacements":[{"heard":"get hub","written":"GitHub"},{"heard":"alias","written":"two comma"}]},"writing":{"spoken_formatting":true,"spoken_symbols":true}}"#,
        CaptureRoute::Paste,
        "paste that",
        "get hub new line two comma alias",
        "GitHub\n2, two comma",
        Some(1),
    ),
    (
        "spoken marks separate number phrases",
        r#"{"writing":{"spoken_formatting":true,"spoken_symbols":true}}"#,
        CaptureRoute::Paste,
        "paste that",
        "twenty new line two hyphen three",
        "20\n2-3",
        Some(3),
    ),
    (
        "a polished paste is styled",
        r#"{"writing": {"style": "polished"}}"#,
        CaptureRoute::Paste,
        "paste that",
        "yeah so i'm gonna send it tomorrow",
        "Yeah so I'm going to send it tomorrow.",
        None,
    ),
    (
        "a task is not formatted",
        r#"{"scripts":[{"phrase":"open tab three","action":"open_url","destination":"https://example.com/"}]}"#,
        CaptureRoute::Task,
        "do that",
        "open tab three",
        "open tab three",
        None,
    ),
    (
        "a task keeps its hashtag",
        r#"{"scripts":[{"phrase":"open hashtag 3","action":"open_url","destination":"https://example.com/"}]}"#,
        CaptureRoute::Task,
        "do that",
        "open hashtag 3",
        "open hashtag 3",
        None,
    ),
    (
        "a task ignores replacements",
        r#"{"stt":{"replacements":[{"heard":"open tab","written":"switch tab"}]},"scripts":[{"phrase":"open tab three","action":"open_url","destination":"https://example.com/"}]}"#,
        CaptureRoute::Task,
        "do that",
        "open tab three",
        "open tab three",
        None,
    ),
    (
        "a task ending with no task pastes everything, formatted",
        "{}",
        CaptureRoute::Paste,
        "do that",
        "we should fix two bugs",
        "we should fix 2 bugs do that",
        Some(1),
    ),
    (
        "a task ignores spoken commands",
        r#"{"writing":{"spoken_formatting":true,"spoken_symbols":true},"scripts":[{"phrase":"open tab comma new line","action":"open_url","destination":"https://example.com/"}]}"#,
        CaptureRoute::Task,
        "do that",
        "open tab comma new line",
        "open tab comma new line",
        None,
    ),
];

#[tokio::test(start_paused = true)]
async fn paste_applies_replacements_with_or_without_digits_and_tasks_keep_the_original() {
    LocalSet::new()
        .run_until(async {
            for &(name, config, route, ending, said, delivered, rewrites) in FINAL_TEXT_ROUTES {
                let dir = record_dir("number-formatting");
                let recorder = Recorder::in_dir(METRICS_ONLY, &dir).unwrap();
                let (mut rig, engine, frames) = Rig::recording(config, recorder);
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                rig.partial(said).await;
                assert_eq!(
                    rig.state(),
                    EngineState::Capturing {
                        committed: String::new(),
                        partial: Some(said.to_owned()),
                        notice: None,
                    },
                    "{name}: live partial is unchanged"
                );
                rig.finals(&format!("{said} {ending}")).await;
                rig.feed_until(3499, Kind::Quiet).await;
                rig.at(3600).await;
                assert_eq!(finished(task).await, accepted(route, delivered), "{name}");
                let counts: Vec<_> = read_lines(&dir.join("metrics.jsonl"))
                    .into_iter()
                    .filter(|line| line["event"] == "desktop_numbers")
                    .map(|line| line["count"].as_u64().unwrap())
                    .collect();
                assert_eq!(counts, rewrites.as_slice(), "{name}: count only rewrites");
            }
        })
        .await;
}

/// An app-scoped replacement applies on paste, submit and write only in its own app.
#[tokio::test(start_paused = true)]
async fn an_app_replacement_applies_on_paste_submit_and_write_only_in_its_app() {
    LocalSet::new()
        .run_until(async {
            let config = r#"{
                "apps": {"t3code": {"classes": ["t3code"]}, "other": {"classes": ["other"]}},
                "stt": {"replacements": [
                    {"heard": "neon", "written": "Global Neon"},
                    {"heard": "neon", "written": "T3 Neon", "app": "t3code"}
                ]}
            }"#;
            // (window, said, expected paste)
            let cases = [
                (
                    Some(WindowApp::new("t3code", "title")),
                    "say neon",
                    "say T3 Neon",
                ),
                (
                    Some(WindowApp::new("other", "title")),
                    "say neon",
                    "say Global Neon",
                ),
                (None, "say neon", "say Global Neon"),
            ];
            for (window, said, expected) in cases {
                let label = format!("window={window:?} said={said:?}");
                let (mut rig, engine, frames) = Rig::new(config);
                let task = capture_in(engine, frames, WakeTrigger::Capture, window);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                rig.finals(&format!("{said} paste that")).await;
                rig.feed_until(3499, Kind::Quiet).await;
                rig.at(3600).await;
                assert_eq!(
                    finished(task).await,
                    accepted(CaptureRoute::Paste, expected),
                    "{label}"
                );
            }

            // A submit shows the app-scoped replacement in its confirmation.
            let (mut rig, engine, frames) = Rig::new(config);
            let task = capture_in(
                engine,
                frames,
                WakeTrigger::Capture,
                Some(WindowApp::new("t3code", "title")),
            );
            rig.open().await;
            rig.feed_until(1000, Kind::Quiet).await;
            rig.finals("say neon submit").await;
            rig.live_submit_preview("say T3 Neon", false).await.shown();
            settle().await;
            rig.feed_until(3499, Kind::Quiet).await;
            rig.at(3600).await;
            assert_eq!(
                finished(task).await,
                accepted(CaptureRoute::Submit, "say T3 Neon")
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_write_sends_the_formatted_text_to_the_writing_model() {
    LocalSet::new()
        .run_until(async {
            // (replacements, spoken formatting, dictation style, said, what the model is asked)
            for (replacements, spoken_formatting, style, said, expected) in [
                (
                    None,
                    false,
                    None,
                    "I have fifteen open issues",
                    "I have 15 open issues",
                ),
                (
                    Some(json!([{"heard":"get hub","written":"GitHub"}])),
                    false,
                    None,
                    "there are fifteen get hub issues",
                    "there are 15 GitHub issues",
                ),
                (
                    None,
                    false,
                    None,
                    "see hashtag eleven ninety five",
                    "see #1195",
                ),
                (
                    None,
                    true,
                    None,
                    "I have fifteen issues new line Thanks",
                    "I have 15 issues\nThanks",
                ),
                (
                    None,
                    false,
                    Some("polished"),
                    "yeah so i'm gonna send it tomorrow",
                    "yeah so i'm gonna send it tomorrow",
                ),
            ] {
                let (stream, reply) = if style.is_some() {
                    (
                        says!("i'm gonna send it tomorrow"),
                        "i'm gonna send it tomorrow",
                    )
                } else {
                    (says!("I have 15 open issues."), "I have 15 open issues.")
                };
                let (url, mut asked, _feed) = chat(Chat::Stream(stream)).await;
                let mut config: serde_json::Value =
                    serde_json::from_str(&with_writing(&url)).unwrap();
                if let Some(replacements) = replacements {
                    config["stt"] = json!({"replacements": replacements});
                }
                if spoken_formatting {
                    config["writing"]["spoken_formatting"] = json!(true);
                }
                if let Some(style) = style {
                    config["writing"]["style"] = json!(style);
                }
                let (mut rig, engine, frames) = Rig::new(&config.to_string());
                let task = Ask::Ending.start(engine, frames);
                Ask::Ending.say(&mut rig, said).await;
                let asked = request(&mut asked).await;
                assert_eq!(
                    asked.body["messages"][1],
                    json!({"role": "user", "content": expected})
                );
                assert_eq!(finished(task).await, accepted(CaptureRoute::Paste, reply));
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_submit_confirms_the_formatted_text_that_is_then_accepted() {
    LocalSet::new()
        .run_until(async {
            for (config, said, expected) in [
                ("{}", "I have fifteen open issues submit", "I have 15 open issues"),
                ("{}", "look at PR hashtag eleven ninety five submit", "look at PR #1195"),
                (
                    r#"{"stt":{"replacements":[{"heard":"get hub","written":"GitHub"},{"heard":"GitHub","written":"Changed twice"}]}}"#,
                    "push two fixes to get hub submit",
                    "push 2 fixes to GitHub",
                ),
                (
                    r#"{"writing":{"spoken_formatting":true,"spoken_symbols":true}}"#,
                    "first new line open quote two close quote comma done submit",
                    "first\n\"2\", done",
                ),
                (
                    r#"{"writing":{"style":"polished"}}"#,
                    "yeah so i'm gonna send it tomorrow submit",
                    "Yeah so I'm going to send it tomorrow.",
                ),
            ] {
                let (mut rig, engine, frames) = Rig::new(config);
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                rig.finals(said).await;
                rig.live_submit_preview(expected, false).await.shown();
                settle().await;
                rig.feed_until(3499, Kind::Quiet).await;
                rig.at(3600).await;
                assert_eq!(finished(task).await, accepted(CaptureRoute::Submit, expected));
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn cleanup_gets_the_formatted_text_and_the_paste_counts_the_rewrites_without_recording_them()
{
    LocalSet::new()
        .run_until(async {
            // (name, style, the reply, what cleanup is asked, what is pasted)
            let cases = [
                (
                    "numbers",
                    None,
                    Chat::After(500, says!("I have 15 open issues.")),
                    "I have 15 open issues",
                    "I have 15 open issues.",
                ),
                (
                    "polished",
                    Some("polished"),
                    Chat::After(500, says!("i have fifteen open issues")),
                    "I have 15 open issues",
                    "I have fifteen open issues.",
                ),
            ];
            for (name, style, reply, asked_for, delivered) in cases {
                let dir = record_dir(&format!("numbers-cleanup-{name}"));
                let (url, mut asked, _feed) = chat(reply).await;
                let mut config: serde_json::Value = serde_json::from_str(&cleaning(&url)).unwrap();
                if let Some(style) = style {
                    config["writing"]["style"] = json!(style);
                }
                let (mut rig, engine, frames) =
                    Rig::recording(&config.to_string(), Recorder::in_dir(ALL, &dir).unwrap());
                let task = capture_in(engine, frames, WakeTrigger::Capture, None);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                rig.finals("I have fifteen open issues paste that").await;
                rig.feed_until(3499, Kind::Quiet).await;
                rig.at(3600).await;
                let body = request(&mut asked).await.body;
                assert_eq!(body["messages"][0]["content"], CLEANUP_PROMPT, "{name}");
                assert_eq!(body["messages"][1]["content"], asked_for, "{name}");
                assert_eq!(
                    finished(task).await,
                    accepted(CaptureRoute::Paste, delivered),
                    "{name}"
                );
                let metrics = read_lines(&dir.join("metrics.jsonl"));
                let numbers = metrics
                    .iter()
                    .find(|line| line["event"] == "desktop_numbers")
                    .expect("a numbers metric");
                assert_eq!(numbers["outcome"], "ok", "{name}");
                assert_eq!(numbers["count"], 1, "{name}");
                assert!(
                    !numbers.to_string().contains("I have"),
                    "no dictated text in the metrics: {numbers}"
                );
                std::fs::remove_dir_all(&dir).unwrap();
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_ordinary_submit_never_reformats_its_cleanup_reply_after_the_confirmation() {
    LocalSet::new()
        .run_until(async {
            for buffered in [false, true] {
                let (url, mut asked, _feed) =
                    chat(Chat::Stream(says!("I have fifteen open issues."))).await;
                let (mut rig, engine, frames) = Rig::new(&cleaning(&url));
                if buffered {
                    rig.server.buffer_audio();
                }
                let task = capture_task(engine, frames);
                rig.open().await;
                if buffered {
                    rig.feed_until(1200, Kind::Voice).await;
                    rig.feed_until(4200, Kind::Quiet).await;
                } else {
                    rig.feed_until(1000, Kind::Quiet).await;
                }
                rig.finals("I have three open issues submit").await;
                let cleanup = request(&mut asked).await;
                assert_eq!(
                    cleanup.body["messages"][1]["content"],
                    "I have 3 open issues"
                );
                rig.live_submit_preview("I have fifteen open issues.", false)
                    .await
                    .shown();
                settle().await;
                assert_eq!(rig.started(Cue::Provisional).len(), 1);
                let shown_at = rig.now();
                rig.feed_until(shown_at + 2499, Kind::Quiet).await;
                assert_eq!(rig.started(Cue::Accepted), Vec::<u64>::new());
                rig.at(shown_at + 2500).await;
                assert_eq!(
                    finished(task).await,
                    accepted(CaptureRoute::Submit, "I have fifteen open issues."),
                    "the reply shown before the pause is the text that is sent"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_entries_hint_or_the_detected_language_formats_the_dictation() {
    LocalSet::new()
        .run_until(async {
            const HINTED: &str = r#"{
                "stt": {"entries": [{"kind": "open_ai", "id": "de", "name": "German",
                    "active": true, "address": "http://127.0.0.1:9/v1", "model": "m",
                    "language": "de"}]}
            }"#;
            const GERMAN: &str = "Ich habe fünfzehn offene Tickets paste that";
            // (config, the language the recognizer detected, the words, what is pasted)
            // Plain ASCII is formatted as English only when no language was detected.
            let cases = [
                (HINTED, None, GERMAN, "Ich habe 15 offene Tickets"),
                ("{}", Some("German"), GERMAN, "Ich habe 15 offene Tickets"),
                (
                    "{}",
                    Some("french"),
                    "I have two cats paste that",
                    "I have two cats",
                ),
            ];
            for (config, detected, said, pasted) in cases {
                let (mut rig, engine, frames) = Rig::new(config);
                let task = capture_task(engine, frames);
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                if let Some(language) = detected {
                    rig.server.heard_language(Language::detected(language));
                }
                rig.finals(said).await;
                rig.feed_until(3499, Kind::Quiet).await;
                rig.at(3600).await;
                assert_eq!(
                    finished(task).await,
                    accepted(CaptureRoute::Paste, pasted),
                    "{config} {detected:?}"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
#[expect(
    clippy::too_many_lines,
    reason = "one table of the cleanup's replies, fallbacks and a cancel"
)]
async fn dictation_cleanup_pastes_the_reply_the_raw_words_or_nothing() {
    LocalSet::new()
        .run_until(async {
            // (name, route, style, the reply, what is delivered, the notice, how it went, the words before it)
            let cases = [
                (
                    "a reply in time",
                    CaptureRoute::Paste,
                    None,
                    Chat::After(500, says!("I think we should ship it on Friday.")),
                    Some("I think we should ship it on Friday."),
                    None,
                    "cleaned",
                    Some(WORDS),
                ),
                (
                    "a submit shows the cleaned text",
                    CaptureRoute::Submit,
                    None,
                    Chat::After(500, says!("Tell Anna I am late.")),
                    Some("Tell Anna I am late."),
                    None,
                    "cleaned",
                    Some(WORDS),
                ),
                (
                    "an error pastes the raw words",
                    CaptureRoute::Paste,
                    None,
                    Chat::Status(500),
                    Some(WORDS),
                    Some("Cleanup failed: The writing model failed with status 500. — pasted as said"),
                    "raw: The writing model failed with status 500.",
                    None,
                ),
                (
                    "no reply by the limit pastes the raw words",
                    CaptureRoute::Submit,
                    None,
                    Chat::Stall,
                    Some(WORDS),
                    Some("Cleanup failed: The cleanup took longer than 3 seconds. — pasted as said"),
                    "raw: The cleanup took longer than 3 seconds.",
                    None,
                ),
                (
                    "a styled submit shows the styled cleaned text",
                    CaptureRoute::Submit,
                    Some("casual"),
                    Chat::After(500, says!("Tell Anna I am late.")),
                    Some("tell Anna i am late"),
                    None,
                    "cleaned",
                    Some(WORDS),
                ),
                (
                    "a styled paste styles the raw fallback",
                    CaptureRoute::Paste,
                    Some("polished"),
                    Chat::Status(500),
                    Some("Tell Anna I'm late."),
                    Some("Cleanup failed: The writing model failed with status 500. — pasted as said"),
                    "raw: The writing model failed with status 500.",
                    None,
                ),
                (
                    "a styled unchanged reply keeps no raw words",
                    CaptureRoute::Paste,
                    Some("polished"),
                    Chat::After(500, says!("tell Anna I'm late")),
                    Some("Tell Anna I'm late."),
                    None,
                    "cleaned",
                    None,
                ),
                (
                    "a reply cut off at the length limit pastes the raw words",
                    CaptureRoute::Paste,
                    None,
                    Chat::Stream("data: {\"choices\":[{\"delta\":{\"content\":\"Tell Anna I am\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n"),
                    Some(WORDS),
                    Some("Cleanup failed: The writing model cut the reply off at its length limit. — pasted as said"),
                    "raw: The writing model cut the reply off at its length limit.",
                    None,
                ),
            ];
            for (name, route, style, reply, delivered, notice, cleanup, raw) in cases {
                let (url, mut asked, _feed) = chat(reply).await;
                let dir = record_dir(&format!("cleanup-{name}"));
                let mut config: serde_json::Value =
                    serde_json::from_str(&cleaning(&url)).unwrap();
                if let Some(style) = style {
                    config["writing"]["style"] = json!(style);
                }
                let (mut rig, mut engine, mut frames) = Rig::recording(
                    &config.to_string(),
                    Recorder::in_dir(ALL, &dir).unwrap(),
                );
                let _previews = rig.show_live_submit_previews();
                let task = tokio::task::spawn_local(async move {
                    assert_eq!(
                        engine.listen(&mut frames).await.unwrap(),
                        WakeTrigger::Capture
                    );
                    let window = Some(WindowApp::new("kitty", "secret"));
                    let settled = settled(&mut engine, &mut frames, window, |_| {}).await;
                    engine.finish().await;
                    settled
                });
                let decided = dictate(&mut rig, route).await;
                let body = request(&mut asked).await.body;
                assert_eq!(
                    body["messages"][0]["content"], CLEANUP_PROMPT,
                    "{name}: openings, the prompt and the app style never choose it"
                );
                assert_eq!(body["messages"][1]["content"], WORDS, "{name}");
                assert!(
                    !body.to_string().contains("kitty"),
                    "{name}: the app stays out of the request"
                );
                if matches!(reply, Chat::Stall) {
                    // A submit is cleaned before its confirmation, from the dictation final.
                    rig.state_is(EngineState::CleaningUp).await;
                    rig.at(decided + 2_999).await;
                    assert!(
                        !matches!(rig.state(), EngineState::PendingEnding { .. }),
                        "{name}: the confirmation waits for the cleanup"
                    );
                    assert!(!task.is_finished(), "{name}: still within the 3 s");
                    rig.at(decided + 3_000).await;
                    rig.live_submit_preview(WORDS, false).await;
                    rig.at(rig.now() + 2_500).await;
                } else if route == CaptureRoute::Submit {
                    rig.live_submit_preview(delivered.unwrap(), false).await;
                    rig.at(rig.now() + 2_500).await;
                }
                let text = delivered.unwrap();
                let Settled { outcome, cleanup: Cleanup { note, record } } = finished(task).await;
                assert_eq!(outcome, accepted(route, text), "{name}");
                assert_eq!(
                    note.as_deref(),
                    notice,
                    "{name}: delivery can keep showing the cleanup fallback"
                );
                assert_eq!(
                    record,
                    Some((cleanup.to_owned(), raw.map(str::to_owned))),
                    "{name}: the caller learns how the cleanup went and the words it changed"
                );
                assert_eq!(rig.notices(), notice.into_iter().collect::<Vec<_>>(), "{name}");
                let row = read_lines(&dir.join("metrics.jsonl"))
                    .into_iter()
                    .find(|line| line["event"] == "desktop_cleanup")
                    .expect("a cleanup metric");
                assert!(row["model_ms"].is_number(), "{name}: {row}");
                assert!(row["perceived_ms"].is_number(), "{name}: {row}");
                assert!(
                    row["perceived_ms"].as_f64().unwrap() >= row["model_ms"].as_f64().unwrap(),
                    "{name}: the wait from the final is its own field, {row}"
                );
                std::fs::remove_dir_all(&dir).unwrap();
            }

            // A cancel during cleanup pastes nothing and plays the cancelled cue.
            let (url, mut asked, _feed) = chat(Chat::Stall).await;
            let (mut rig, mut engine, mut frames) = Rig::new(&cleaning(&url));
            let task = tokio::task::spawn_local(async move {
                engine.listen(&mut frames).await.unwrap();
                let Captured::Finishing(step) = engine.capture(&mut frames, None).await else {
                    panic!("a paste is finished outside the capture");
                };
                engine.end_capture();
                let cancel = step.canceller();
                let finishing = tokio::task::spawn_local(step.finish(std::future::pending(), || {}));
                (engine.listen(&mut frames).await.unwrap(), finishing, cancel)
            });
            dictate(&mut rig, CaptureRoute::Paste).await;
            request(&mut asked).await;
            rig.state_is(EngineState::CleaningUp).await;
            // The accepted cue mutes the microphone until it ends.
            rig.at(rig.now() + 100).await;
            rig.wake_word().await;
            assert!(task.is_finished(), "the engine hears the next wake word meanwhile");
            let (next, finishing, cancel) = finished(task).await;
            assert_eq!(next, WakeTrigger::Capture);
            assert!(!finishing.is_finished(), "the cleanup has not answered yet");
            cancel.cancel();
            assert_eq!(
                finished(finishing).await.outcome,
                CaptureOutcome::Cancelled {
                    dictated: Some(WORDS.to_owned())
                }
            );
            assert_eq!(rig.started(Cue::Cancelled).len(), 1);
            assert_eq!(rig.notices(), Vec::<String>::new());
        })
        .await;
}

/// An endpoint that is not ready within 3 s of the dictation final falls back to the raw words
/// then, before any chat call. The confirmation of a submit shows those words.
#[tokio::test(start_paused = true)]
async fn cleanup_falls_back_when_the_endpoint_is_not_ready_within_3_s_of_the_final() {
    LocalSet::new()
        .run_until(async {
            let dir = record_dir("cleanup-slow-endpoint");
            let (chat, child) = fake_local_chat(&dir);
            child.loading_from_now();
            child.delay_health(ms(10_000));
            let config = DesktopConfig::from_json_str(
                r#"{"writing": {"local": true, "clean_dictation": true}}"#,
            )
            .unwrap();
            let (mut rig, engine, frames) =
                Rig::with_chat(&config, Recorder::in_dir(ALL, &dir).unwrap(), chat);
            let task = capture_task(engine, frames);
            let decided = dictate(&mut rig, CaptureRoute::Submit).await;
            // The child has been asked to start and stays unhealthy past the limit.
            settle().await;
            assert_eq!(child.spawns(), 1, "the endpoint was asked to start");
            rig.at(decided + 2_999).await;
            assert!(
                !matches!(rig.state(), EngineState::PendingEnding { .. }),
                "still waiting on the endpoint at 2999 ms: {:?}",
                rig.state()
            );
            assert!(!task.is_finished(), "the capture has not confirmed yet");
            rig.at(decided + 3_000).await;
            rig.live_submit_preview(WORDS, false).await.shown();
            settle().await;
            assert_eq!(
                rig.notices(),
                vec![
                    "Cleanup failed: The cleanup took longer than 3 seconds. — pasted as said"
                        .to_owned()
                ]
            );
            // No chat call was made: the endpoint never became ready.
            assert_eq!(child.spawns(), 1);
            rig.at(rig.now() + 2_500).await;
            assert_eq!(finished(task).await, accepted(CaptureRoute::Submit, WORDS));
            let row = read_lines(&dir.join("metrics.jsonl"))
                .into_iter()
                .find(|line| line["event"] == "desktop_cleanup")
                .expect("a cleanup metric");
            assert!(
                row.get("model_ms").is_none_or(serde_json::Value::is_null),
                "{row}"
            );
            assert_eq!(row["perceived_ms"], 3_000.0, "{row}");
            assert_eq!(row["outcome"], "timeout", "{row}");
            std::fs::remove_dir_all(&dir).unwrap();
        })
        .await;
}

fn fake_local_chat(
    dir: &std::path::Path,
) -> (
    thalvi_desktop::chat::Chat,
    thalvi_desktop::chat::fakes::LaunchControl,
) {
    use thalvi_desktop::chat::fakes::FakeLaunch;
    use thalvi_desktop::chat::{Build, Chat, Files};
    use thalvi_desktop::models::{Asset, ModelKind, ModelStore};

    std::fs::create_dir_all(dir.join("runtime")).unwrap();
    std::fs::write(dir.join("runtime/llama-server"), "fake").unwrap();
    std::fs::write(dir.join("model.gguf"), "gguf").unwrap();
    let files = Files {
        runtime: Build::Cpu.files().runtime,
        folder: "runtime",
        model: Asset {
            kind: ModelKind::ChatModel,
            file_name: "model.gguf",
            url: "http://127.0.0.1:9/unused",
            size: 4,
            sha256: "unused",
        },
    };
    let (launch, child) = FakeLaunch::new();
    let chat = Chat::new(
        ModelStore::in_dir(dir.to_owned()),
        Build::Cpu,
        files,
        Box::new(launch),
    );
    (chat, child)
}
