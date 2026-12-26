//! How Thalvi keeps a cleanup of one pasted dictation and suggests corrected names.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use thalvi_desktop::learn::{
    Field, FieldEnd, FieldLimit, FieldProbe, Learned, Spans, Suggestion, suggestions, watch,
};
use thalvi_desktop::metrics::{Event, RecordKinds, Recorder};
use tokio::sync::{oneshot, watch as tokio_watch};

fn dir(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("learn-{test}"));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Read {
    Text(String),
    End(FieldEnd),
}

#[derive(Default)]
struct Shared {
    reads: Vec<Read>,
    taken: usize,
}

struct FakeField {
    shared: Arc<Mutex<Shared>>,
}

impl Field for FakeField {
    fn text(&mut self) -> Result<String, FieldEnd> {
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let read = shared.reads.get(shared.taken).cloned();
        shared.taken += 1;
        match read {
            Some(Read::Text(text)) => Ok(text),
            Some(Read::End(end)) => Err(end),
            None => Ok(String::new()),
        }
    }
}

struct FakeProbe {
    shared: Arc<Mutex<Shared>>,
    result: Option<FieldLimit>,
}

impl FieldProbe for FakeProbe {
    fn field(self: Box<Self>, _pasted: &str) -> Result<Box<dyn Field>, FieldLimit> {
        match self.result {
            Some(limit) => Err(limit),
            None => Ok(Box::new(FakeField {
                shared: self.shared,
            })),
        }
    }
}

fn resolved(
    shared: Arc<Mutex<Shared>>,
    limit: Option<FieldLimit>,
) -> Result<Box<dyn Field>, FieldLimit> {
    Box::new(FakeProbe {
        shared,
        result: limit,
    })
    .field("cyber x2")
}

fn reads(shared: &Arc<Mutex<Shared>>) -> usize {
    shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .taken
}

struct SpanCase {
    label: &'static str,
    first: String,
    later: Vec<String>,
    expected: Option<String>,
}

fn case(label: &'static str, first: &str, later: &[&str], expected: Option<&str>) -> SpanCase {
    SpanCase {
        label,
        first: first.to_owned(),
        later: later.iter().map(|text| (*text).to_owned()).collect(),
        expected: expected.map(str::to_owned),
    }
}

fn span_cases() -> Vec<SpanCase> {
    vec![
        case(
            "an edit inside the paste",
            "before cyber x2 after",
            &["before Cybrex2 after"],
            Some("Cybrex2"),
        ),
        case(
            "text typed outside the paste is excluded",
            "before cyber x2 after",
            &["typed before Cybrex2 after typed later"],
            Some("Cybrex2"),
        ),
        case(
            "a missing anchor keeps the last good version",
            "before cyber x2 after",
            &["before Cybrex2 after", "everything changed"],
            Some("Cybrex2"),
        ),
        case(
            "a twice-found anchor keeps the last good version",
            "before cyber x2 after",
            &[
                "before Cybrex2 after",
                "before Cybrex2 after before something",
            ],
            Some("Cybrex2"),
        ),
        case(
            "an unchanged paste keeps nothing",
            "before cyber x2 after",
            &["before cyber x2 after"],
            None,
        ),
        case(
            "a field emptied after edits keeps the version before it emptied",
            "before cyber x2 after",
            &["before Cybrex2 after", ""],
            Some("Cybrex2"),
        ),
        case(
            "empty anchors at the field's start and end",
            "cyber x2",
            &["Cybrex2"],
            Some("Cybrex2"),
        ),
        case(
            "a whole-field paste edited then sent keeps the edit",
            "cyber x2",
            &["Cybrex2", ""],
            Some("Cybrex2"),
        ),
        case(
            "a whole-field paste emptied without edits keeps nothing",
            "cyber x2",
            &[""],
            None,
        ),
        case(
            "an edit after the words before it were deleted keeps nothing",
            "before cyber x2 after",
            &["Cybrex2 after"],
            None,
        ),
        case(
            "text appended after a paste at the field's end keeps nothing",
            "before cyber x2",
            &["before cyber x2 Some other text."],
            None,
        ),
        case(
            "text added before a paste at the field's start keeps nothing",
            "cyber x2 after",
            &["Some other text. cyber x2 after"],
            None,
        ),
        case(
            "a whole-field paste followed by appended text keeps nothing",
            "cyber x2",
            &["cyber x2 Some other text."],
            None,
        ),
        case(
            "an edit inside a paste at the field's end keeps the edit",
            "before cyber x2",
            &["before Cybrex2 Some other text."],
            Some("Cybrex2 Some other text."),
        ),
    ]
}

fn set_off_span_cases() -> Vec<SpanCase> {
    vec![
        case(
            "an edit to a paste set off with a space at the field's start",
            " cyber x2 is up",
            &[" Cybrex2 is up"],
            Some("Cybrex2"),
        ),
        case(
            "an edit to a paste set off with a non-breaking space at the field's start",
            "\u{a0}cyber x2 is up",
            &["\u{a0}Cybrex2 is up"],
            Some("Cybrex2"),
        ),
        case(
            "an edit to a paste set off with a non-breaking space on a new line",
            "We met today.\n\u{a0}cyber x2",
            &["We met today.\n\u{a0}Cybrex2"],
            Some("Cybrex2"),
        ),
        case(
            "an unchanged paste set off with a space keeps nothing",
            " cyber x2",
            &[" cyber x2"],
            None,
        ),
    ]
}

fn wide_span_case() -> SpanCase {
    // Distinct three-byte characters, so 200 bytes before and after the paste cut one in two.
    let han = |from: u32| {
        ('\u{4e00}'..)
            .skip(from as usize)
            .take(100)
            .collect::<String>()
    };
    let wide = |text: &str| format!("{}{text}{}", han(0), han(100));
    SpanCase {
        label: "anchors that cut a multibyte character in two still find the edit",
        first: wide("cyber x2"),
        later: vec![wide("Cybrex2")],
        expected: Some("Cybrex2".to_owned()),
    }
}

#[test]
fn the_span_keeps_only_the_users_edit_between_the_anchors() {
    for case in span_cases()
        .into_iter()
        .chain(set_off_span_cases())
        .chain([wide_span_case()])
    {
        let mut spans = Spans::new("cyber x2");
        for text in std::iter::once(&case.first).chain(case.later.iter()) {
            if spans.observe(text).is_break() {
                break;
            }
        }
        assert_eq!(spans.kept(), case.expected.as_deref(), "{}", case.label);
    }
}

#[test]
#[expect(clippy::too_many_lines, reason = "one row per case")]
fn only_name_like_single_edits_become_suggestions() {
    type Case<'a> = (&'a str, &'a str, &'a str, &'a [&'a str], &'a [Suggestion]);
    let log = "send the log";
    let cases: [Case; 16] = [
        (
            "a corrected name",
            "send the Cyber X2 build log",
            "Send the Cybrex2 build log.",
            &[],
            &[Suggestion {
                word: "Cybrex2".to_owned(),
                heard: "Cyber X2".to_owned(),
            }],
        ),
        (
            "an inserted link",
            log,
            "send the log https://gitea.example/x/y/issues/103",
            &[],
            &[],
        ),
        ("an inserted name", log, "send the log Cybrex2", &[], &[]),
        ("a lowercase edit", "hello wrld", "hello world", &[], &[]),
        (
            "an all-caps word",
            "run it on the gpu",
            "run it on the GPU",
            &[],
            &[Suggestion {
                word: "GPU".to_owned(),
                heard: "gpu".to_owned(),
            }],
        ),
        (
            "a single capital letter",
            "so i think",
            "so I think",
            &[],
            &[],
        ),
        (
            "a name next to words the user deleted at the start",
            "um so send the Cyber X2 build",
            "send the Cybrex2 build",
            &[],
            &[Suggestion {
                word: "Cybrex2".to_owned(),
                heard: "Cyber X2".to_owned(),
            }],
        ),
        (
            "a rewrite",
            "one two three four",
            "completely different words here with many more tokens",
            &[],
            &[],
        ),
        (
            "a word already in the list",
            "the cybrex2 build",
            "the Cybrex2 build",
            &["Cybrex2"],
            &[],
        ),
        (
            "at most five per paste",
            "meet ada lovelace and grace hopper and alan turing and cybrex2 and qwen and thalvi",
            "Meet Ada Lovelace and Grace Hopper and Alan Turing and Cybrex2 and Qwen and Thalvi",
            &[],
            &[
                Suggestion {
                    word: "Ada".to_owned(),
                    heard: "ada".to_owned(),
                },
                Suggestion {
                    word: "Lovelace".to_owned(),
                    heard: "lovelace".to_owned(),
                },
                Suggestion {
                    word: "Grace".to_owned(),
                    heard: "grace".to_owned(),
                },
                Suggestion {
                    word: "Hopper".to_owned(),
                    heard: "hopper".to_owned(),
                },
                Suggestion {
                    word: "Alan".to_owned(),
                    heard: "alan".to_owned(),
                },
            ],
        ),
        (
            "a corrected name when the sentence repeats an earlier word",
            "call Ben and email Ben",
            "call Ben and email Bernd",
            &[],
            &[Suggestion {
                word: "Bernd".to_owned(),
                heard: "Ben".to_owned(),
            }],
        ),
        (
            "a corrected name at the end after the same name appeared earlier",
            "the log goes to Berlin and the build to Berlin",
            "the log goes to Berlin and the build to Bern",
            &[],
            &[Suggestion {
                word: "Bern".to_owned(),
                heard: "Berlin".to_owned(),
            }],
        ),
        (
            "a repeated name corrected to match the earlier one",
            "fly to Bora Borer",
            "fly to Bora Bora",
            &[],
            &[Suggestion {
                word: "Bora".to_owned(),
                heard: "Borer".to_owned(),
            }],
        ),
        (
            "a repeated name corrected when the first word is also capitalized",
            "fly to Bora Borer",
            "Fly to Bora Bora.",
            &[],
            &[Suggestion {
                word: "Bora".to_owned(),
                heard: "Borer".to_owned(),
            }],
        ),
        (
            "a name corrected before the same name when the next word also changes",
            "I met Ben. Ben say no",
            "I met Bernd. Ben says no",
            &[],
            &[Suggestion {
                word: "Bernd".to_owned(),
                heard: "Ben.".to_owned(),
            }],
        ),
        (
            "a name corrected before the same name when a word is added after it",
            "I met Ben. Ben says no",
            "I met Bernd. Ben Smith says no",
            &[],
            &[Suggestion {
                word: "Bernd".to_owned(),
                heard: "Ben.".to_owned(),
            }],
        ),
    ];
    for (label, pasted, cleaned, known, expected) in cases {
        let known: Vec<String> = known.iter().map(ToString::to_string).collect();
        assert_eq!(suggestions(pasted, cleaned, &known), expected, "{label}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_watch_stops_on_each_field_end_and_keeps_the_latest_version() {
    let private = "CYBER-X2-PRIVATE-FIELD-TEXT-7f3a";
    let left = format!("{private}{} before ", "z".repeat(210));
    let right = format!(" after{}", "q".repeat(210));
    for (end, left, right) in [
        (FieldEnd::FocusLeft, "before ", ""),
        (FieldEnd::Closed, "before ", ""),
        (FieldEnd::Protected, "before ", ""),
        (FieldEnd::Unreadable, "before ", ""),
        (FieldEnd::FocusLeft, &left, &right),
    ] {
        let shared = Arc::new(Mutex::new(Shared {
            reads: vec![
                Read::Text(format!("{left}cyber x2{right}")),
                Read::Text(format!("{left}Cybrex2{right}")),
                Read::End(end),
                Read::Text("never read again".to_owned()),
            ],
            taken: 0,
        }));
        let (_enabled, enabled_rx) = tokio_watch::channel(true);
        let (_cancel, cancel_rx) = oneshot::channel();
        let root = dir(&format!("{end:?}"));
        let recorder = Recorder::in_dir(
            RecordKinds {
                metrics: true,
                text: false,
                audio: false,
            },
            &root,
        )
        .expect("the recorder starts");
        let learned = watch(
            resolved(Arc::clone(&shared), None),
            "cyber x2",
            &[],
            enabled_rx,
            cancel_rx,
            &recorder.metrics(),
        )
        .await;
        recorder.finish().await;
        assert_eq!(reads(&shared), 3, "{end:?}");
        assert_eq!(
            learned,
            Learned {
                corrected: Some("Cybrex2".to_owned()),
                suggestions: vec![Suggestion {
                    word: "Cybrex2".to_owned(),
                    heard: "cyber x2".to_owned(),
                }],
            },
            "{end:?}"
        );
        let log = std::fs::read_to_string(root.join("metrics.jsonl"))
            .expect("the watch wrote one metric");
        let line: serde_json::Value =
            serde_json::from_str(log.lines().next().expect("a metric line")).expect("a JSON line");
        assert_eq!(line["event"], Event::FieldWatch.name(), "{end:?}");
        assert_eq!(line["outcome"], "corrected", "{end:?}");
        assert_eq!(line["reads"], 3, "{end:?}");
        let ended = match end {
            FieldEnd::FocusLeft => "focus_left",
            FieldEnd::Closed => "closed",
            FieldEnd::Protected => "protected",
            FieldEnd::Unreadable => "unreadable",
        };
        assert_eq!(line["end"], ended, "{end:?}");

        // High risk: #875 - field text can include private text outside the paste.
        for text in [private, "before", "after", "cyber x2", "Cybrex2"] {
            assert!(!log.contains(text), "{end:?}: field text reached metrics");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_newer_delivery_or_the_switch_going_off_stops_the_watch() {
    for by_switch in [false, true] {
        let shared = Arc::new(Mutex::new(Shared {
            reads: vec![Read::Text("cyber x2".to_owned())],
            taken: 0,
        }));
        let (enabled, enabled_rx) = tokio_watch::channel(true);
        let (cancel, cancel_rx) = oneshot::channel();
        let task_shared = Arc::clone(&shared);
        let task = tokio::spawn(async move {
            watch(
                resolved(task_shared, None),
                "cyber x2",
                &[],
                enabled_rx,
                cancel_rx,
                &Recorder::disabled().metrics(),
            )
            .await
        });
        tokio::time::advance(Duration::from_millis(500)).await;
        tokio::task::yield_now().await;
        if by_switch {
            assert!(enabled.send(false).is_ok(), "the watch is still running");
        } else {
            assert!(cancel.send(()).is_ok(), "the watch is still running");
        }
        let Ok(learned) = task.await else {
            panic!("the watch task failed");
        };
        assert!(learned.corrected.is_none());
        let after = reads(&shared);
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(reads(&shared), after, "no reads after the stop");
    }
}

#[tokio::test(start_paused = true)]
async fn a_watch_ends_at_five_minutes() {
    let shared = Arc::new(Mutex::new(Shared::default()));
    let (_enabled, enabled_rx) = tokio_watch::channel(true);
    let (_cancel, cancel_rx) = oneshot::channel();
    let learned = watch(
        resolved(Arc::clone(&shared), None),
        "cyber x2",
        &[],
        enabled_rx,
        cancel_rx,
        &Recorder::disabled().metrics(),
    )
    .await;
    assert!(learned.corrected.is_none());
    assert!(
        reads(&shared) >= 1200,
        "a read every 250 ms for five minutes"
    );
}

#[tokio::test(start_paused = true)]
async fn a_field_limit_ends_the_watch_without_reading() {
    let shared = Arc::new(Mutex::new(Shared::default()));
    let (_enabled, enabled_rx) = tokio_watch::channel(true);
    let (_cancel, cancel_rx) = oneshot::channel();
    let learned = watch(
        resolved(Arc::clone(&shared), Some(FieldLimit::NoAccessibility)),
        "cyber x2",
        &[],
        enabled_rx,
        cancel_rx,
        &Recorder::disabled().metrics(),
    )
    .await;
    assert_eq!(learned, Learned::default());
    assert_eq!(reads(&shared), 0);
    assert_eq!(
        FieldLimit::NotShared {
            app: "T3 Code".to_owned(),
            hint: "For Chromium and Electron apps such as T3 Code, start them with ACCESSIBILITY_ENABLED=1 and --force-renderer-accessibility.",
        }
        .reason(),
        "T3 Code shares no text with Thalvi. For Chromium and Electron apps such as T3 Code, start them with ACCESSIBILITY_ENABLED=1 and --force-renderer-accessibility."
    );
}

#[tokio::test(start_paused = true)]
async fn text_typed_after_the_field_was_emptied_is_not_learned() {
    for (sent, expected) in [
        ("cyber x2", Learned::default()),
        (
            "Cybrex2",
            Learned {
                corrected: Some("Cybrex2".to_owned()),
                suggestions: vec![Suggestion {
                    word: "Cybrex2".to_owned(),
                    heard: "cyber x2".to_owned(),
                }],
            },
        ),
    ] {
        let shared = Arc::new(Mutex::new(Shared {
            reads: ["cyber x2", sent, "", "Pin is 4711 Keepass"]
                .map(|text| Read::Text(text.to_owned()))
                .into(),
            taken: 0,
        }));
        let (_enabled, enabled_rx) = tokio_watch::channel(true);
        let (_cancel, cancel_rx) = oneshot::channel();
        let learned = watch(
            resolved(Arc::clone(&shared), None),
            "cyber x2",
            &[],
            enabled_rx,
            cancel_rx,
            &Recorder::disabled().metrics(),
        )
        .await;
        assert_eq!(learned, expected, "sent {sent:?}");
        assert_eq!(reads(&shared), 3, "sent {sent:?}: no read after the blank");
    }
}
