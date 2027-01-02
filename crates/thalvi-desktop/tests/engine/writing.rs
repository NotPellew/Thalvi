//! Writing a dictation out through the chat endpoint.

use serde_json::json;
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::engine::{CaptureError, CaptureOutcome, EngineState, WakeTrigger};
use thalvi_desktop::host::WindowApp;
use thalvi_desktop::metrics::{RecordKinds, Recorder};
use thalvi_desktop::writing::{DEFAULT_PROMPT, WritingError};
use tokio::task::LocalSet;

use super::*;

// ---- Writing a dictation out through the chat endpoint ----

/// What the fake endpoint streams before the test stops feeding it.
#[derive(Clone, Copy, Debug)]
enum Streamed {
    Nothing,
    Thinking,
    Text,
}

impl Streamed {
    /// Feeds it, unless nothing, and waits until the engine shows it.
    async fn feed(self, feed: &ChatFeed, rig: &Rig) {
        match self {
            Self::Nothing => {}
            Self::Thinking => {
                feed.thinking("Anna is late, so");
                rig.state_is(EngineState::Thinking).await;
            }
            Self::Text => {
                feed.text("Hi Anna, I am");
                rig.state_is(EngineState::Writing {
                    text: "Hi Anna, I am".to_owned(),
                })
                .await;
            }
        }
    }
}

fn writing_failed(error: WritingError, words: &str) -> CaptureOutcome {
    CaptureOutcome::Failed {
        error: CaptureError::Writing(error),
        recoverable_text: Some(words.to_owned()),
    }
}

#[tokio::test(start_paused = true)]
async fn the_written_text_streams_into_the_state_after_any_thinking_and_only_it_is_pasted() {
    LocalSet::new()
        .run_until(async {
            for ask in [Ask::Ending, Ask::Key] {
                let (url, mut asked, feed) = chat(Chat::Live).await;
                let (mut rig, engine, frames) = Rig::new(&with_writing(&url));
                let task = ask.start(engine, frames);
                ask.say(&mut rig, WORDS).await;
                request(&mut asked).await;
                let writing = |text: &str| EngineState::Writing {
                    text: text.to_owned(),
                };
                rig.state_is(writing("")).await;
                feed.thinking("Anna is late, so");
                rig.state_is(EngineState::Thinking).await;
                feed.thinking(" an apology.");
                feed.text("Hi Anna,");
                rig.state_is(writing("Hi Anna,")).await;
                feed.text(" I'm late, sorry.\n");
                rig.state_is(writing("Hi Anna, I'm late, sorry.\n")).await;
                assert!(!task.is_finished(), "{ask:?}: nothing is pasted mid-stream");
                feed.finish();
                assert_eq!(
                    finished(task).await,
                    accepted(CaptureRoute::Paste, "Hi Anna, I'm late, sorry."),
                    "{ask:?}"
                );
                assert_eq!(rig.notices(), Vec::<String>::new(), "{ask:?}");
                assert_eq!(rig.state(), EngineState::Listening, "{ask:?}");
                assert!(rig.gate.is_enabled(), "{ask:?}");
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_very_long_text_shows_its_newest_part_and_is_pasted_whole() {
    LocalSet::new()
        .run_until(async {
            let (url, mut asked, feed) = chat(Chat::Live).await;
            let (mut rig, engine, frames) = Rig::new(&with_writing(&url));
            let task = Ask::Ending.start(engine, frames);
            Ask::Ending.say(&mut rig, WORDS).await;
            request(&mut asked).await;
            // The cut lands inside a two-byte letter, which is left out.
            let text = format!("first {}", "é".repeat(10_000)) + "!";
            feed.text(&text);
            rig.state_is(EngineState::Writing {
                text: "é".repeat(8_191) + "!",
            })
            .await;
            feed.finish();
            assert_eq!(finished(task).await, accepted(CaptureRoute::Paste, &text));
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn only_the_spoken_words_are_sent_with_the_default_prompt() {
    LocalSet::new()
        .run_until(async {
            for (ask, words, key) in [
                (Ask::Ending, WORDS, "k"),
                // Every word of a hold is text, even the words of an ending.
                (Ask::Key, "ok never mind write that out", "k"),
                (Ask::Ending, WORDS, ""),
            ] {
                let (url, mut asked, _feed) = chat(Chat::Stream("data: [DONE]\n\n")).await;
                let config = with_writing(&url)
                    .replace(r#""api_key": "k""#, &format!(r#""api_key": "{key}""#));
                let (mut rig, engine, frames) = Rig::new(&config);
                let task = ask.start(engine, frames);
                ask.say(&mut rig, words).await;
                let asked = request(&mut asked).await;
                finished(task).await;
                let label = format!("{ask:?} {words:?}");
                assert_eq!(asked.path, "/v1/chat/completions", "{label}");
                assert_eq!(
                    asked.authorization,
                    (!key.is_empty()).then(|| format!("Bearer {key}")),
                    "{label}"
                );
                let body = asked.body.as_object().unwrap();
                let mut keys: Vec<&str> = body.keys().map(String::as_str).collect();
                keys.sort_unstable();
                assert_eq!(keys, ["messages", "model", "stream"], "{label}");
                assert_eq!(body["model"], "m", "{label}");
                assert_eq!(body["stream"], true, "{label}");
                let messages = body["messages"].as_array().unwrap();
                assert_eq!(messages.len(), 2, "{label}");
                assert_eq!(messages[0]["role"], "system", "{label}");
                assert_eq!(messages[0]["content"], DEFAULT_PROMPT, "{label}");
                assert_eq!(
                    messages[1],
                    json!({"role": "user", "content": words}),
                    "{label}"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_opening_of_the_words_picks_the_system_message_and_the_words_stay_whole() {
    LocalSet::new()
        .run_until(async {
            let fallback = "Write short emails.\nSign off with “Best”.";
            let openings = json!([
                {"phrase": "write me an email", "prompt": "EMAIL"},
                {"phrase": "write me", "prompt": "ME"},
                {"phrase": "write a message", "prompt": "MESSAGE"},
            ]);
            // (how it is asked, the words as recognized, the system message expected)
            for (ask, words, prompt) in [
                (
                    Ask::Ending,
                    "Write me an email, tell Anna I'm late",
                    "EMAIL",
                ),
                (Ask::Key, "Write me an email, tell Anna I'm late", "EMAIL"),
                (Ask::Ending, "write a message that I am late", "MESSAGE"),
                (Ask::Key, "write me a poem", "ME"),
                (Ask::Ending, "please write me an email", fallback),
                (Ask::Key, WORDS, fallback),
            ] {
                let (url, mut asked, _feed) = chat(Chat::Stream("data: [DONE]\n\n")).await;
                let config = json!({
                    "ending_pause": {"paste": 2.5},
                    "writing": {"url": url, "model": "m", "prompt": fallback, "openings": openings},
                })
                .to_string();
                let (mut rig, engine, frames) = Rig::new(&config);
                let task = ask.start(engine, frames);
                ask.say(&mut rig, words).await;
                let asked = request(&mut asked).await;
                finished(task).await;
                assert_eq!(
                    asked.body["messages"],
                    json!([
                        {"role": "system", "content": prompt},
                        {"role": "user", "content": words},
                    ]),
                    "{ask:?} {words:?}"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn writing_uses_the_bound_app_prompt_and_records_only_the_prompt_source() {
    LocalSet::new()
        .run_until(async {
            let kinds = RecordKinds {
                metrics: true,
                text: true,
                audio: false,
            };
            for ask in [Ask::Ending, Ask::Key] {
                for (words, window, prompt, source) in [
                    (
                        WORDS,
                        Some(WindowApp::new("kitty", "secret-title")),
                        "APP",
                        "app",
                    ),
                    (
                        "write me an email to Anna",
                        Some(WindowApp::new("kitty", "secret-title")),
                        "OPENING",
                        "opening",
                    ),
                    (
                        WORDS,
                        Some(WindowApp::new("kitty", "different-title")),
                        "FALLBACK",
                        "default",
                    ),
                    (WORDS, None, "FALLBACK", "default"),
                ] {
                    let (url, mut asked, feed) = chat(Chat::Live).await;
                    let config = json!({
                        "ending_pause": {"paste": 2.5},
                        "writing": {
                            "url": url, "model": "m", "prompt": "FALLBACK",
                            "openings": [{"phrase": "write me an email", "prompt": "OPENING"}],
                            "apps": [{"app": "kitty", "title": "secret-title", "prompt": "APP"}],
                        },
                    })
                    .to_string();
                    let dir =
                        record_dir(&format!("app-style-{ask:?}-{source}-{}", window.is_some()));
                    let (mut rig, engine, frames) =
                        Rig::recording(&config, Recorder::in_dir(kinds, &dir).unwrap());
                    let task = capture_in(engine, frames, ask.trigger(), window);
                    ask.say(&mut rig, words).await;
                    let body = request(&mut asked).await.body;
                    for private in ["kitty", "secret-title"] {
                        assert!(
                            !body.to_string().contains(private),
                            "window metadata must stay out of the writing request: {body}"
                        );
                    }
                    assert_eq!(
                        body,
                        json!({
                            "model": "m", "stream": true,
                            "messages": [
                                {"role": "system", "content": prompt},
                                {"role": "user", "content": words},
                            ],
                        }),
                        "{ask:?} {source}"
                    );
                    feed.text("Written.");
                    feed.finish();
                    assert_eq!(
                        finished(task).await,
                        accepted(CaptureRoute::Paste, "Written.")
                    );
                    let metrics = read_lines(&dir.join("metrics.jsonl"));
                    let calls: Vec<_> = metrics
                        .iter()
                        .filter(|line| line["event"] == "desktop_writing")
                        .collect();
                    assert_eq!(calls.len(), 1);
                    assert_eq!(calls[0]["prompt_source"], source, "{ask:?}");
                    let saved = std::fs::read_to_string(dir.join("metrics.jsonl")).unwrap();
                    assert_eq!(dictation_dirs(&dir).len(), 1);
                    for private in ["kitty", "secret-title"] {
                        assert!(
                            !saved.contains(private),
                            "window metadata must stay out of metrics"
                        );
                        for path in dictation_dirs(&dir) {
                            let text = std::fs::read_to_string(path.join("text.txt")).unwrap();
                            assert!(
                                !text.contains(private),
                                "window metadata must stay out of recordings"
                            );
                        }
                    }
                    std::fs::remove_dir_all(dir).unwrap();
                }
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn nothing_is_written_unless_it_is_asked_for() {
    LocalSet::new()
        .run_until(async {
            // (how it is dictated, the words as recognized, what is pasted)
            for (name, expected) in [
                ("paste ending", accepted(CaptureRoute::Paste, WORDS)),
                (
                    "hold key",
                    accepted(CaptureRoute::Paste, "tell Anna I'm late write that out"),
                ),
                (
                    "write ending without words",
                    accepted(CaptureRoute::Paste, ""),
                ),
            ] {
                let (url, mut asked, _feed) = chat(Chat::Live).await;
                // The dictated words begin with an opening phrase, which alone starts nothing.
                let config = with_writing(&url).replace(
                    r#""model": "m""#,
                    r#""model": "m", "openings": [{"phrase": "tell anna", "prompt": "P"}], "apps": [{"app": "kitty", "prompt": "APP"}]"#,
                );
                let (mut rig, engine, frames) = Rig::new(&config);
                let task = if name == "hold key" {
                    let task = capture_in(engine, frames, WakeTrigger::Key, Some(WindowApp::new("kitty", "secret-title")));
                    rig.hold().await;
                    rig.say(1000, Say::Partial("tell Anna I'm late write that out"))
                        .await;
                    rig.release(1200).await;
                    rig.say(1250, Say::Final("tell Anna I'm late write that out"))
                        .await;
                    task
                } else {
                    let task = capture_in(engine, frames, WakeTrigger::Capture, Some(WindowApp::new("kitty", "secret-title")));
                    rig.open().await;
                    rig.feed_until(1000, Kind::Quiet).await;
                    let said = if name == "paste ending" {
                        format!("{WORDS} paste that")
                    } else {
                        "write that out".to_owned()
                    };
                    rig.finals(&said).await;
                    rig.feed_until(3500, Kind::Quiet).await;
                    task
                };
                rig.at(4000).await;
                assert_eq!(finished(task).await, expected, "{name}");
                assert!(asked.try_recv().is_err(), "{name}: no request was made");
                assert!(
                    !matches!(rig.state(), EngineState::Writing { .. }),
                    "{name}"
                );
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_writing_call_that_gives_no_text_pastes_nothing_keeps_the_words_and_says_where_to_set_it_up()
 {
    use WritingError::{BadResponse, CutOff, Empty, NotSetUp, Status, Unreachable};

    LocalSet::new()
        .run_until(async {
            // Port 0 fails at once everywhere; Windows retries a refused port for seconds, past the paused clock's deadline.
            let refused = "http://127.0.0.1:0/v1".to_owned();
            // (name, endpoint, the reason, whether a request reached the endpoint)
            let cases = [
                ("no endpoint is set up", None, NotSetUp, false),
                ("the endpoint is down", Some((refused, Chat::Live)), Unreachable, false),
                ("it answers with an error status", Some((String::new(), Chat::Status(500))), Status(500), true),
                (
                    "it returns nothing",
                    Some((String::new(), Chat::Stream("data: [DONE]\n\n"))),
                    Empty,
                    true,
                ),
                (
                    "it returns only blanks",
                    Some((
                        String::new(),
                        Chat::Stream("data: {\"choices\":[{\"delta\":{\"content\":\" \\n\"}}]}\n\ndata: [DONE]\n\n"),
                    )),
                    Empty,
                    true,
                ),
                (
                    "it sends what is not a chat reply",
                    Some((String::new(), Chat::Stream("data: nonsense\n\n"))),
                    BadResponse,
                    true,
                ),
                (
                    "the reply is cut off at the length limit",
                    Some((
                        String::new(),
                        Chat::Stream("data: {\"choices\":[{\"delta\":{\"content\":\"Hi Anna\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n"),
                    )),
                    CutOff,
                    true,
                ),
            ];
            for (name, endpoint, reason, reached) in cases {
                let (config, mut asked) = match endpoint {
                    None => (r#"{"ending_pause": {"paste": 2.5}}"#.to_owned(), None),
                    Some((url, reply)) if url.is_empty() => {
                        let (url, asked, _feed) = chat(reply).await;
                        (with_writing(&url), Some(asked))
                    }
                    Some((url, _)) => (with_writing(&url), None),
                };
                let (mut rig, engine, frames) = Rig::new(&config);
                let task = capture_task(engine, frames);
                Ask::Ending.say(&mut rig, WORDS).await;
                assert_eq!(
                    finished(task).await,
                    writing_failed(reason, WORDS),
                    "{name}"
                );
                if let Some(asked) = asked.as_mut() {
                    assert_eq!(asked.try_recv().is_ok(), reached, "{name}");
                }
                assert_eq!(rig.state(), EngineState::Listening, "{name}");
                assert!(rig.gate.is_enabled(), "{name}");
            }
            assert_eq!(
                CaptureError::Writing(NotSetUp).to_string(),
                "No writing model is set up. Add one under Settings → Providers. Nothing was pasted.",
                "the user is told where to set up writing"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn writing_that_takes_longer_than_fifteen_seconds_pastes_none_of_what_arrived() {
    LocalSet::new()
        .run_until(async {
            // (name, the reply, what it streams first, the reason given)
            let cases = [
                (
                    "no reply at all",
                    Chat::Stall,
                    Streamed::Nothing,
                    WritingError::Timeout,
                ),
                (
                    "a reply that stops",
                    Chat::Live,
                    Streamed::Text,
                    WritingError::Timeout,
                ),
                (
                    "a model still thinking",
                    Chat::Live,
                    Streamed::Thinking,
                    WritingError::StillThinking,
                ),
            ];
            for (name, reply, streamed, reason) in cases {
                let (url, mut asked, feed) = chat(reply).await;
                let (mut rig, engine, frames) = Rig::new(&with_writing(&url));
                let task = capture_task(engine, frames);
                Ask::Ending.say(&mut rig, WORDS).await;
                request(&mut asked).await;
                let began = rig.now();
                streamed.feed(&feed, &rig).await;
                rig.at(began + 14_999).await;
                assert!(!task.is_finished(), "{name}: still within the 15 s");
                rig.at(began + 15_000).await;
                assert_eq!(
                    finished(task).await,
                    writing_failed(reason, WORDS),
                    "{name}"
                );
                assert_eq!(rig.state(), EngineState::Listening, "{name}");
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn cancelling_before_the_paste_drops_the_written_text() {
    LocalSet::new()
        .run_until(async {
            for ask in [Ask::Ending, Ask::Key] {
                for streamed in [Streamed::Nothing, Streamed::Thinking, Streamed::Text] {
                    let label = format!("{ask:?}, {streamed:?}");
                    let reply = match streamed {
                        Streamed::Nothing => Chat::Stall,
                        Streamed::Thinking | Streamed::Text => Chat::Live,
                    };
                    let (url, mut asked, feed) = chat(reply).await;
                    let (mut rig, engine, frames) = Rig::new(&with_writing(&url));
                    let (task, finishing) = cancellable_task(engine, frames, ask.trigger());
                    ask.say(&mut rig, WORDS).await;
                    request(&mut asked).await;
                    streamed.feed(&feed, &rig).await;
                    finishing.await.unwrap().cancel();
                    assert_eq!(
                        finished(task).await,
                        CaptureOutcome::Cancelled {
                            dictated: Some(WORDS.to_owned())
                        },
                        "{label}"
                    );
                    assert_eq!(rig.state(), EngineState::Listening, "{label}");
                    assert_eq!(rig.notices(), Vec::<String>::new(), "{label}");
                }
            }
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn each_writing_call_records_its_times_to_first_reasoning_and_first_text_total_time_and_outcome()
 {
    LocalSet::new()
        .run_until(async {
            let all = RecordKinds {
                metrics: true,
                text: false,
                audio: false,
            };
            // (the reply, the outcome recorded, whether reasoning and then text arrived)
            let cases = [
                (Some(Chat::Live), "ok", true),
                (Some(Chat::Status(503)), "status", false),
                (None, "not_set_up", false),
            ];
            for (index, (reply, outcome, first)) in cases.into_iter().enumerate() {
                let dir = record_dir(&format!("writing-{index}"));
                let (config, feed) = match reply {
                    Some(reply) => {
                        let (url, mut asked, feed) = chat(reply).await;
                        tokio::task::spawn_local(
                            async move { while asked.recv().await.is_some() {} },
                        );
                        (with_writing(&url), Some(feed))
                    }
                    None => (r#"{"ending_pause": {"paste": 2.5}}"#.to_owned(), None),
                };
                let recorder = Recorder::in_dir(all, &dir).unwrap();
                let (mut rig, engine, frames) = Rig::recording(&config, recorder);
                let task = capture_task(engine, frames);
                Ask::Ending.say(&mut rig, WORDS).await;
                if let Some(feed) = feed.filter(|_| first) {
                    feed.thinking("Anna is late");
                    rig.state_is(EngineState::Thinking).await;
                    rig.at(rig.now() + 200).await;
                    feed.text("Hi Anna.");
                    rig.state_is(EngineState::Writing {
                        text: "Hi Anna.".to_owned(),
                    })
                    .await;
                    rig.at(rig.now() + 400).await;
                    feed.finish();
                }
                finished(task).await;
                let lines = read_lines(&dir.join("metrics.jsonl"));
                let calls: Vec<_> = lines
                    .iter()
                    .filter(|line| line["event"] == "desktop_writing")
                    .collect();
                assert_eq!(calls.len(), 1, "{outcome}: {lines:?}");
                let call = calls[0];
                assert_eq!(call["outcome"], outcome);
                if outcome == "not_set_up" {
                    assert!(call.get("model").is_none(), "{call}");
                    continue;
                }
                assert_eq!(call["model"], "m", "{call}");
                for field in ["first_reasoning_ms", "first_token_ms"] {
                    assert_eq!(call[field].is_f64(), first, "{field}: {call}");
                }
                if first {
                    let near = |field: &str, ms: f64| {
                        assert!(
                            (call[field].as_f64().unwrap() - ms).abs() < 50.0,
                            "{field}: {call}"
                        );
                    };
                    near("first_reasoning_ms", 0.0);
                    near("first_token_ms", 200.0);
                    near("duration_ms", 600.0);
                }
                for words in [WORDS, "Hi Anna", "Anna is late"] {
                    assert!(
                        !call.to_string().contains(words),
                        "{call}: no text in metrics"
                    );
                }
            }
        })
        .await;
}
