//! Thalvi's keys against a portal on a private connection, shaped as `gdbus introspect` shows
//! GNOME 50's.

use super::super::portal::tests::{connected, respond};
use super::super::portal::{UNKNOWN_METHOD, request_path_of};
use super::*;
use crate::hold::{Action, HoldInput, KeyMode, Presses};

const WAIT: Duration = Duration::from_secs(10);
const SESSION: &str = "/org/freedesktop/portal/desktop/session/1_0/thalvi";

/// What the portal does with the calls it gets.
#[derive(Clone, Copy)]
enum Portal {
    /// Grants the suggested keys, and opens its dialog when asked to change them.
    Grants,
    /// Answers `BindShortcuts` with this response.
    Responds(u32),
    /// Leaves its dialog up.
    Asks,
    /// Knows no app of Thalvi's id.
    KnowsNoApp,
    /// Has no `GlobalShortcuts`.
    Lacks,
}

/// How a session is lost.
#[derive(Clone, Copy, Debug)]
enum Loss {
    /// GNOME closes it.
    Closed,
    /// The process that owns this bus name ends.
    Gone(&'static str),
}

/// The ids, descriptions and suggested keys of one `BindShortcuts` call.
type Bound = Vec<(String, String, Option<String>)>;

/// Thalvi's end of a connection to `portal`, the portal's own, the binds it got, and a message for
/// each time GNOME's half was told to give the session's keys back.
fn portal(portal: Portal) -> (Connection, Connection, Receiver<Bound>, Receiver<()>) {
    let (ours, bus) = connected();
    let (binds, bound) = mpsc::channel();
    let (gives_back, freed) = mpsc::channel();
    let serving = bus.clone();
    let calls = MessageIterator::from(&bus);
    std::thread::spawn(move || {
        for message in calls.map_while(Result::ok) {
            let header = message.header();
            let body = message.body();
            let token = |options: &HashMap<String, OwnedValue>| {
                String::try_from(options["handle_token"].clone()).unwrap()
            };
            match (header.member().unwrap().as_str(), portal) {
                ("Register", Portal::KnowsNoApp) => serving
                    .reply_error(
                        &header,
                        "org.freedesktop.portal.Error.Failed",
                        &"Could not register app ID: App info not found for 'thalvi'",
                    )
                    .unwrap(),
                ("CreateSession", Portal::Lacks) => serving
                    .reply_error(&header, UNKNOWN_METHOD, &"No such interface")
                    .unwrap(),
                ("CreateSession", _) => {
                    let token = token(&body.deserialize().unwrap());
                    let request = request_path_of(":1.0", &token).unwrap();
                    serving.reply(&header, &request).unwrap();
                    let session = options(&[("session_handle", Value::new(SESSION))]);
                    respond(&serving, &token, 0, session);
                }
                ("BindShortcuts", _) => {
                    let (_, shortcuts, _, asked): (
                        OwnedObjectPath,
                        Granted,
                        String,
                        HashMap<String, OwnedValue>,
                    ) = body.deserialize().unwrap();
                    let token = token(&asked);
                    let request = request_path_of(":1.0", &token).unwrap();
                    serving.reply(&header, &request).unwrap();
                    let bound: Bound = shortcuts
                        .into_iter()
                        .map(|(id, mut shortcut)| {
                            let mut text =
                                |name| Some(String::try_from(shortcut.remove(name)?).unwrap());
                            (id, text("description").unwrap(), text("preferred_trigger"))
                        })
                        .collect();
                    let granted = options(&[("shortcuts", Value::new(granted(&bound)))]);
                    let _ = binds.send(bound);
                    match portal {
                        Portal::Responds(response) => {
                            respond(&serving, &token, response, Options::new());
                        }
                        Portal::Asks => {}
                        _ => respond(&serving, &token, 0, granted),
                    }
                }
                ("Close", _) if header.interface().unwrap() == GNOME_SESSION => {
                    assert_eq!(header.path().unwrap(), SESSION);
                    let _ = gives_back.send(());
                }
                _ => serving.reply(&header, &()).unwrap(),
            }
        }
    });
    (ours, bus, bound, freed)
}

/// The shortcuts of `bound` as GNOME lists them once the user took the suggested keys.
fn granted(bound: &Bound) -> Vec<(String, Options<'static>)> {
    bound
        .iter()
        .map(|(id, description, trigger)| {
            let mut shortcut = vec![("description", Value::new(description.clone()))];
            if let Some(trigger) = trigger {
                shortcut.push((
                    "trigger_description",
                    Value::new(format!("Press {trigger}")),
                ));
            }
            (id.clone(), options(&shortcut))
        })
        .collect()
}

fn signal_key(bus: &Connection, id: &str, down: bool) {
    let member = if down { "Activated" } else { "Deactivated" };
    let session = OwnedObjectPath::try_from(SESSION).unwrap();
    bus.emit_signal(
        None::<&str>,
        PORTAL_PATH,
        GLOBAL_SHORTCUTS,
        member,
        &(session, id, 7_u64, Options::new()),
    )
    .unwrap();
}

fn lose(bus: &Connection, loss: Loss) {
    match loss {
        Loss::Closed => bus.emit_signal(None::<&str>, SESSION, SESSION_IFACE, "Closed", &()),
        Loss::Gone(name) => bus.emit_signal(
            None::<&str>,
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameOwnerChanged",
            &(name, ":1.7", ""),
        ),
    }
    .unwrap();
}

fn bind(action: Action, mode: KeyMode, key: &str) -> KeyBind {
    KeyBind::new(action, mode, KeyName::parse(key).unwrap())
}

fn rows() -> Vec<KeyBind> {
    vec![
        bind(Action::Dictate, KeyMode::Hold, "F9"),
        bind(Action::Write, KeyMode::Toggle, "Ctrl+Win+KeyX"),
        bind(Action::Audio, KeyMode::Hold, "F10"),
    ]
}

/// A record in a folder of its own.
fn record(name: &str) -> Record {
    let dir = std::env::temp_dir().join(format!("thalvi-keys-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Record(Some(dir.join("gnome-keys")))
}

/// Watches [`rows`] over `connection`, sending each key change and report that is not a metric.
fn watching(
    connection: Result<Connection, PortalFailure>,
    request: KeyRequest,
    record: Record,
    input: Option<HoldInput>,
) -> (
    HoldWatch,
    Receiver<(usize, HoldChange)>,
    Receiver<KeyReport>,
) {
    let (changes, seen) = mpsc::channel();
    let (reports, reported) = mpsc::channel();
    let binds = rows();
    let watch = watch(
        rows(),
        request,
        record,
        || connection,
        move |row, change| {
            if let Some(input) = &input {
                input.apply(row, &binds[row], change);
            }
            let _ = changes.send((row, change));
        },
        move |report| {
            let _ = reports.send(report);
        },
    )
    .unwrap();
    (watch, seen, reported)
}

/// The next grant that is no longer a question.
fn answer(reports: &Receiver<KeyReport>) -> KeyGrant {
    loop {
        match reports.recv_timeout(WAIT).unwrap() {
            KeyReport::Grant(KeyGrant::Asking) | KeyReport::Hold(_) | KeyReport::Call(_) => {}
            KeyReport::Grant(grant) => return grant,
        }
    }
}

#[test]
fn a_hold_lasts_while_its_shortcut_is_active_and_a_toggle_acts_on_the_press_alone() {
    const HOLD: &str = "dictate-hold-F9";
    const TOGGLE: &str = "write-toggle-Ctrl+Win+KeyX";
    const OTHER: &str = "audio-hold-F10";
    use HoldChange::{Down, Up};
    // (case, signals, key changes, rows whose presses the engine takes, metrics of the presses)
    type Case = (
        &'static str,
        &'static [(&'static str, bool)],
        &'static [(usize, HoldChange)],
        &'static [usize],
        &'static [&'static str],
    );
    let cases: [Case; 3] = [
        (
            "one capture, however often GNOME repeats the key",
            &[(HOLD, true), (HOLD, true), (HOLD, true), (HOLD, false)],
            &[(0, Down), (0, Up)],
            &[0],
            &["ok"],
        ),
        (
            "another Hold key during a capture starts nothing",
            &[(HOLD, true), (OTHER, true), (OTHER, true), (HOLD, false)],
            &[(0, Down), (2, Down), (0, Up)],
            &[0],
            &["ok"],
        ),
        (
            "a Toggle row acts on each press and not on its release",
            &[
                (TOGGLE, true),
                (TOGGLE, true),
                (TOGGLE, false),
                (TOGGLE, true),
            ],
            &[(1, Down), (1, Up), (1, Down)],
            &[1, 1],
            &["ok"],
        ),
    ];
    for (case, signals, expected, taken, outcomes) in cases {
        let (ours, bus, ..) = portal(Portal::Grants);
        let (input, state) = HoldInput::new();
        let mut presses = Presses::new(state);
        let (_watch, changes, reports) =
            watching(Ok(ours), KeyRequest::SetUp, Record(None), Some(input));
        assert!(
            matches!(answer(&reports), KeyGrant::Granted { .. }),
            "{case}"
        );
        let mut rows = Vec::new();
        let mut look = |change: (usize, HoldChange)| {
            assert_eq!(changes.recv_timeout(WAIT), Ok(change), "{case}");
            rows.extend(std::iter::from_fn(|| presses.take()).map(|press| press.row));
        };
        // The engine takes a press while its key is down, so the last signal waits for that.
        let ((last, down), before) = signals.split_last().unwrap();
        let (end, earlier) = expected.split_last().unwrap();
        for (id, down) in before {
            signal_key(&bus, id, *down);
        }
        for change in earlier {
            look(*change);
        }
        signal_key(&bus, last, *down);
        look(*end);
        let told = std::iter::from_fn(|| reports.recv_timeout(WAIT).ok())
            .filter_map(|report| match report {
                KeyReport::Call(call) if call.name == "shortcuts_key" => Some(call.outcome),
                _ => None,
            })
            .take(outcomes.len())
            .collect::<Vec<_>>();
        assert_eq!(told, outcomes, "{case}");
        assert_eq!(rows, taken, "{case}");
        assert_eq!(presses.take_lost(), 0, "{case}");
    }
}

#[test]
fn a_session_lost_during_a_hold_ends_it_and_gives_its_keys_back() {
    for loss in [
        Loss::Closed,
        Loss::Gone(PORTAL_DEST),
        Loss::Gone(GNOME_PORTAL),
    ] {
        let (ours, bus, _, freed) = portal(Portal::Grants);
        let (input, state) = HoldInput::new();
        let mut presses = Presses::new(state);
        let (_watch, changes, reports) =
            watching(Ok(ours), KeyRequest::SetUp, Record(None), Some(input));
        assert!(matches!(answer(&reports), KeyGrant::Granted { .. }));

        signal_key(&bus, "dictate-hold-F9", true);
        assert_eq!(changes.recv_timeout(WAIT), Ok((0, HoldChange::Down)));
        let press = presses.take().unwrap().number;
        assert!(!presses.is_over(press), "{loss:?}");

        lose(&bus, loss);
        assert_eq!(
            changes.recv_timeout(WAIT),
            Ok((0, HoldChange::Up)),
            "{loss:?}"
        );
        assert!(presses.is_over(press), "{loss:?}");
        assert_eq!(
            answer(&reports),
            KeyGrant::Failed {
                reason: "GNOME stopped reporting Thalvi's keys.".to_owned()
            },
            "{loss:?}"
        );
        assert_eq!(freed.recv_timeout(WAIT), Ok(()), "{loss:?}");
    }
}

#[test]
fn keys_that_cannot_be_had_say_why_and_only_a_start_tells_it_on_the_overlay() {
    let refused = "GNOME gave Thalvi no keys, because its dialog was closed without Add.";
    let cases = [
        ("a refused dialog", Some(Portal::Responds(1)), refused),
        ("a dismissed dialog", Some(Portal::Responds(2)), refused),
        (
            "no GlobalShortcuts",
            Some(Portal::Lacks),
            "This desktop's portal cannot give Thalvi keys. GNOME can from version 48.",
        ),
        ("no portal", None, "The desktop portal did not answer."),
        (
            "no app menu entry",
            Some(Portal::KnowsNoApp),
            "GNOME gives keys only to apps in its app menu. Turn on Show Thalvi in the app menu under App updates, then try again.",
        ),
    ];
    for (case, kind, reason) in cases {
        for request in [KeyRequest::SetUp, KeyRequest::Changed, KeyRequest::Start] {
            let connected = kind.map(portal);
            let connection = connected
                .as_ref()
                .map(|(ours, ..)| ours.clone())
                .ok_or(PortalFailure::NotReady);
            let record = record("refused");
            let path = record.0.clone().unwrap();
            let (_watch, _, reports) = watching(connection, request, record, None);
            let reports: Vec<KeyReport> =
                std::iter::from_fn(|| reports.recv_timeout(WAIT).ok()).collect();
            assert_eq!(
                reports.last(),
                Some(&KeyReport::Grant(KeyGrant::Failed {
                    reason: reason.to_owned()
                })),
                "{case} {request:?}"
            );
            let told = reports.iter().any(
                |report| matches!(report, KeyReport::Hold(HoldReport::Problem(notice)) if notice.starts_with(reason)),
            );
            assert_eq!(told, request == KeyRequest::Start, "{case} {request:?}");
            assert!(!path.exists(), "{case}: nothing was set up");
        }
    }
}

#[test]
fn each_row_asks_for_its_key_once_and_later_starts_ask_only_for_rows_already_set_up() {
    let known = record("known");
    let path = known.0.clone().unwrap();
    let again = || Record(Some(path.clone()));
    for request in [KeyRequest::Start, KeyRequest::Changed] {
        assert!(
            !again().allows(request, &rows()),
            "{request:?} before setup"
        );
    }
    assert!(again().allows(KeyRequest::SetUp, &rows()));

    let (ours, bus, bound, _) = portal(Portal::Grants);
    let (watch, _, reports) = watching(Ok(ours), KeyRequest::SetUp, known, None);
    let text = str::to_owned;
    assert_eq!(
        bound.recv_timeout(WAIT).unwrap(),
        [
            (
                text("dictate-hold-F9"),
                text("Dictate: Hold"),
                Some(text("F9"))
            ),
            (
                text("write-toggle-Ctrl+Win+KeyX"),
                text("Write: Toggle"),
                Some(text("CTRL+LOGO+x"))
            ),
            (
                text("audio-hold-F10"),
                text("Record audio: Hold"),
                Some(text("F10"))
            ),
        ]
    );
    assert_eq!(
        answer(&reports),
        KeyGrant::Granted {
            triggers: vec![
                Some(text("Press F9")),
                Some(text("Press CTRL+LOGO+x")),
                Some(text("Press F10")),
            ]
        }
    );
    assert!(watch.configure(), "the portal opened its own dialog");

    // The user changed the first key in GNOME's Settings and cleared the others.
    let session = OwnedObjectPath::try_from(SESSION).unwrap();
    let changed = granted(&vec![(text("dictate-hold-F9"), text(""), Some(text("F8")))]);
    bus.emit_signal(
        None::<&str>,
        PORTAL_PATH,
        GLOBAL_SHORTCUTS,
        "ShortcutsChanged",
        &(session, changed),
    )
    .unwrap();
    assert_eq!(
        answer(&reports),
        KeyGrant::Granted {
            triggers: vec![Some(text("Press F8")), None, None]
        }
    );

    let fewer = &rows()[1..];
    let other = [bind(Action::Dictate, KeyMode::Toggle, "F9")];
    for (keys, start) in [(&rows()[..], true), (fewer, true), (&other[..], false)] {
        assert_eq!(again().allows(KeyRequest::Start, keys), start, "{keys:?}");
        assert!(again().allows(KeyRequest::Changed, keys), "{keys:?}");
    }
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn a_new_watch_gets_its_turn_once_one_that_waits_for_the_dialog_is_dropped() {
    let (ours, _asking, bound, _) = portal(Portal::Asks);
    let (waiting, _, _) = watching(Ok(ours), KeyRequest::SetUp, Record(None), None);
    bound.recv_timeout(WAIT).unwrap();
    assert!(!waiting.configure(), "there are no keys to change yet");

    let (ours, _bus, ..) = portal(Portal::Grants);
    let (_next, _, reports) = watching(Ok(ours), KeyRequest::SetUp, Record(None), None);
    drop(waiting);
    assert!(matches!(answer(&reports), KeyGrant::Granted { .. }));
}

#[test]
fn a_key_with_a_modifier_is_let_go_once_its_repeats_stop() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    // (when GNOME reported the key down, looked at, has a modifier, presses, let go)
    let cases: [(&[u64], u64, bool, usize, bool); 6] = [
        (&[0], 5000, true, 1, false),
        (&[0, 500, 533], 1500, true, 1, false),
        (&[0, 500, 533], 1533, true, 1, true),
        // Another key pressed during the hold stops the repeats too.
        (&[0, 500, 533], 60_000, false, 1, false),
        // GNOME's longest repeat delay is no second press, a press after a lost release is.
        (&[0, 2000, 2030], 2100, false, 1, false),
        (&[0, 500, 533, 3100], 3200, false, 2, false),
    ];
    for (reported, looked, modified, presses, let_go) in cases {
        let mut down = DownKeys::default();
        let pressed = reported
            .iter()
            .filter(|ms| down.pressed(0, at(**ms)))
            .count();
        assert_eq!(pressed, presses, "{reported:?}");
        let quiet = down.take_quiet(at(looked), |_| modified);
        assert_eq!(quiet.len(), usize::from(let_go), "{reported:?} at {looked}");
    }
}

#[test]
fn a_suggested_key_is_written_as_the_portal_reads_it() {
    for (key, written) in [
        ("F9", Some("F9")),
        ("Alt+KeyZ", Some("ALT+z")),
        ("Ctrl+Shift+Digit1", Some("CTRL+SHIFT+1")),
        ("Win+Space", Some("LOGO+space")),
        ("AltRight", None),
    ] {
        let key = KeyName::parse(key).unwrap();
        assert_eq!(trigger(&key).as_deref(), written, "{key}");
    }
}
