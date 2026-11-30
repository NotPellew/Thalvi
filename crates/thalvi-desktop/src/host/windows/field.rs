//! Windows field probe: finds the text field that received a paste through UI Automation.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::Hwnd;
use crate::learn::{Field, FieldEnd, FieldLimit, FieldProbe};

/// The wait for a focused element after the paste, kept off the paste path.
const WAIT: Duration = Duration::from_secs(1);
/// The same cap the Hyprland probe uses.
const MAX_CHARS: usize = 20_000;
/// Advice for Windows users; unlike Linux, no renderer flags help here.
const HINT: &str = "Windows will not share text from an app running with more permissions than \
                    Thalvi, such as an administrator window.";

/// The focused element, read without asking for any of its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Focused {
    root: Option<Hwnd>,
    protected: bool,
}

/// What a watch asks Windows for. Arming a probe touches none of it.
trait Automation: Send + Sync + 'static {
    /// Whether a UI Automation client can be made at all.
    fn available(&self) -> bool;
    /// The focused element, waited for until `until`; never reads text.
    fn focused(&self, since: Instant, until: Instant) -> Option<Focused>;
    /// Whether `window` still exists.
    fn alive(&self, window: Hwnd) -> bool;
    /// The focused element's text in `window`, asking for at most `max` characters.
    fn text(&self, window: Hwnd, max: usize) -> Result<String, FieldEnd>;
}

/// Whether the bound window still has the keyboard, checked without UI Automation.
trait Focus: Send + Sync + 'static {
    fn foreground(&self) -> Option<Hwnd>;
}

fn arm_with(
    _automation: Arc<dyn Automation>,
    _focus: Arc<dyn Focus>,
    _window: Hwnd,
    _app: String,
    _since: Instant,
) -> Box<dyn FieldProbe> {
    // Stub: the old host answered that this desktop could not watch fields.
    Box::new(Unavailable)
}

struct Unavailable;

impl FieldProbe for Unavailable {
    fn field(self: Box<Self>, _pasted: &str) -> Result<Box<dyn Field>, FieldLimit> {
        Err(FieldLimit::Desktop(
            "Learning from corrections isn't available on this desktop yet.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use super::*;

    const TARGET: Hwnd = 42;
    const OTHER: Hwnd = 43;

    fn found() -> Focused {
        Focused {
            root: Some(TARGET),
            protected: false,
        }
    }

    struct Fake {
        state: Mutex<FakeState>,
        reads: Arc<AtomicUsize>,
    }

    #[derive(Default)]
    struct FakeState {
        available: bool,
        focused: Vec<Focused>,
        alive: bool,
        texts: Vec<Result<String, FieldEnd>>,
    }

    impl Fake {
        fn new(texts: Vec<Result<String, FieldEnd>>) -> Self {
            Self {
                state: Mutex::new(FakeState {
                    available: true,
                    focused: vec![found()],
                    alive: true,
                    texts,
                }),
                reads: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl Automation for Fake {
        fn available(&self) -> bool {
            self.state.lock().expect("no poison").available
        }

        fn focused(&self, since: Instant, until: Instant) -> Option<Focused> {
            assert_eq!(until - since, WAIT, "the probe waits at most one second");
            let mut state = self.state.lock().expect("no poison");
            if state.focused.is_empty() {
                None
            } else {
                Some(state.focused.remove(0))
            }
        }

        fn alive(&self, window: Hwnd) -> bool {
            assert_eq!(window, TARGET, "the field watches its bound window");
            self.state.lock().expect("no poison").alive
        }

        fn text(&self, window: Hwnd, max: usize) -> Result<String, FieldEnd> {
            assert_eq!(window, TARGET, "the field reads its bound window");
            assert_eq!(max, MAX_CHARS + 1, "reads are capped before logging");
            self.reads.fetch_add(1, Ordering::Relaxed);
            let mut state = self.state.lock().expect("no poison");
            assert!(
                !state.texts.is_empty(),
                "the fake was asked for more text than this row allows"
            );
            state.texts.remove(0)
        }
    }

    #[derive(Default)]
    struct FakeFocus(Mutex<Option<Hwnd>>);

    impl FakeFocus {
        fn set(&self, foreground: Option<Hwnd>) {
            *self.0.lock().expect("no poison") = foreground;
        }
    }

    impl Focus for FakeFocus {
        fn foreground(&self) -> Option<Hwnd> {
            *self.0.lock().expect("no poison")
        }
    }

    struct Row {
        name: &'static str,
        available: bool,
        focused: Vec<Focused>,
        foreground: Option<Hwnd>,
        alive: bool,
        texts: Vec<Result<String, FieldEnd>>,
        limit: Option<FieldLimit>,
        reads: Vec<Result<String, FieldEnd>>,
    }

    fn ordinary() -> Row {
        Row {
            name: "",
            available: true,
            focused: vec![found()],
            foreground: Some(TARGET),
            alive: true,
            texts: Vec::new(),
            limit: None,
            reads: Vec::new(),
        }
    }

    #[test]
    fn the_probe_selects_the_pasted_field_and_every_refusal_has_its_own_outcome() {
        let pasted = "cyber x2";
        let shared = format!("before {pasted} after");
        let edited = "before Cybrex2 after".to_owned();
        let not_shared = || FieldLimit::NotSharedWithHint {
            app: "notepad.exe".to_owned(),
            hint: HINT,
        };
        let cases = vec![
            Row {
                name: "the field with the paste is found",
                texts: vec![Ok(shared.clone())],
                reads: vec![Ok(shared.clone())],
                ..ordinary()
            },
            Row {
                name: "focus in another window shares no text",
                focused: vec![Focused {
                    root: Some(OTHER),
                    protected: false,
                }],
                limit: Some(not_shared()),
                ..ordinary()
            },
            Row {
                name: "an element without text shares nothing",
                texts: vec![Err(FieldEnd::Unreadable)],
                limit: Some(not_shared()),
                ..ordinary()
            },
            Row {
                name: "text without the paste is not the field",
                texts: vec![Ok("nothing pasted here".to_owned())],
                limit: Some(not_shared()),
                ..ordinary()
            },
            Row {
                name: "no UI Automation client is available",
                available: false,
                limit: Some(FieldLimit::NoAccessibility),
                ..ordinary()
            },
            // High risk: #875 - a password field must be refused before any text request.
            Row {
                name: "a password field is protected without a text request",
                focused: vec![Focused {
                    root: Some(TARGET),
                    protected: true,
                }],
                reads: vec![Err(FieldEnd::Protected)],
                ..ordinary()
            },
            Row {
                name: "focus leaving is read once more, then ends",
                foreground: Some(OTHER),
                texts: vec![Ok(shared.clone()), Ok(edited.clone())],
                reads: vec![Ok(edited), Err(FieldEnd::FocusLeft)],
                ..ordinary()
            },
            Row {
                name: "a window that is gone is closed",
                alive: false,
                texts: vec![Ok(shared.clone())],
                reads: vec![Err(FieldEnd::Closed)],
                ..ordinary()
            },
            Row {
                name: "a failed read is unreadable",
                texts: vec![Ok(shared.clone()), Err(FieldEnd::Unreadable)],
                reads: vec![Err(FieldEnd::Unreadable)],
                ..ordinary()
            },
            Row {
                name: "text over the cap is unreadable",
                texts: vec![
                    Ok(format!("{} {pasted}", "x".repeat(MAX_CHARS))),
                    Ok(format!("{} {pasted}", "x".repeat(MAX_CHARS))),
                ],
                reads: vec![Err(FieldEnd::Unreadable)],
                ..ordinary()
            },
        ];
        for row in cases {
            let fake = Fake::new(row.texts.clone());
            let reads = Arc::clone(&fake.reads);
            let focus = Arc::new(FakeFocus::default());
            focus.set(row.foreground);
            fake.state.lock().expect("no poison").available = row.available;
            fake.state.lock().expect("no poison").focused = row.focused.clone();
            fake.state.lock().expect("no poison").alive = row.alive;
            let probe = arm_with(
                Arc::new(fake),
                focus,
                TARGET,
                "notepad.exe".to_owned(),
                Instant::now(),
            );
            let resolved = match (probe.field(pasted), row.limit) {
                (Ok(field), None) => Some(field),
                (Err(actual), Some(want)) => {
                    assert_eq!(actual, want, "{}", row.name);
                    None
                }
                (Ok(_), Some(want)) => {
                    panic!("{}: a field was found instead of {want:?}", row.name)
                }
                (Err(actual), None) => panic!("{}: {actual:?}", row.name),
            };
            if let Some(mut field) = resolved {
                let actual: Vec<_> = row.reads.iter().map(|_| field.text()).collect();
                assert_eq!(actual, row.reads, "{}", row.name);
            }
            assert_eq!(
                reads.load(Ordering::Relaxed),
                row.texts.len(),
                "{}: text requests",
                row.name
            );
        }
    }
}
