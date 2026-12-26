//! The replacement formatter's rule tables and the tests over them.

use super::*;
use serde_json::json;
use std::collections::BTreeMap;

fn no_apps() -> BTreeMap<String, App> {
    BTreeMap::new()
}

fn apps_with(names: &[&str]) -> BTreeMap<String, App> {
    names
        .iter()
        .map(|name| {
            (
                name.to_string(),
                App {
                    classes: vec![name.to_string()],
                    executables: vec![],
                    shortcut: None,
                    references: None,
                },
            )
        })
        .collect()
}

fn context<'a>(window: Option<&'a WindowApp>, apps: &'a BTreeMap<String, App>) -> AppContext<'a> {
    AppContext { window, apps }
}

const NAMES: [(&str, &str); 6] = [
    ("get hub", "GitHub"),
    ("GitHub", "Never"),
    ("Neon", "Gemini 4 Neon in Antigravity"),
    ("Terra", "GPT-6.1 Terra in Codex"),
    ("alias", "two"),
    ("gap", " "),
];
type Case = (
    &'static str,
    &'static [(&'static str, &'static str)],
    bool,
    Option<&'static str>,
    &'static str,
);
const CASES: &[Case] = &[
    (
        "push to (GET HUB), then githubish.",
        &NAMES,
        true,
        None,
        "push to (GitHub), then githubish.",
    ),
    (
        "ask Neon to review it",
        &NAMES,
        true,
        None,
        "ask Gemini 4 Neon in Antigravity to review it",
    ),
    (
        "hand it to terra.",
        &NAMES,
        true,
        None,
        "hand it to GPT-6.1 Terra in Codex.",
    ),
    (
        "two, then alias, then two.",
        &NAMES,
        true,
        None,
        "2, then two, then 2.",
    ),
    ("two gap three", &NAMES, true, None, "2   3"),
    ("two, then alias.", &NAMES, false, None, "two, then two."),
    (
        "two and get hub",
        &NAMES,
        true,
        Some("es"),
        "two and GitHub",
    ),
    ("zwei und get hub", &NAMES, true, Some("de"), "2 und GitHub"),
    (
        "two and alias",
        &[("alias", "München")],
        true,
        None,
        "2 and München",
    ),
    (
        "two and München",
        &[("münchen", "Munich")],
        true,
        None,
        "two and Munich",
    ),
    (
        "ÄPFEL, Äpfelbaum und Äpfel\u{301}.",
        &[("äpfel", "Apples")],
        true,
        None,
        "Apples, Äpfelbaum und Äpfel\u{301}.",
    ),
    (
        "team’s team",
        &[("team", "group")],
        true,
        None,
        "team’s group",
    ),
    (
        "Σ, ς, σ, \u{212a}.",
        &[("σ", "Sigma"), ("k", "Kelvin")],
        true,
        None,
        "Sigma, Sigma, Sigma, Kelvin.",
    ),
    (
        "red blue green",
        &[("red blue", "Short"), ("blue green", "Long")],
        true,
        None,
        "red Long",
    ),
    (
        "aa bb cc dd ee",
        &[
            ("cc dd ee", "Right"),
            ("aa bb", "Short"),
            ("bb cc dd", "Left"),
        ],
        true,
        None,
        "aa Left ee",
    ),
    (
        "a b c d",
        &[("a b", "Short"), ("a b c", "Long")],
        true,
        None,
        "Long d",
    ),
    (
        "go go go, go go",
        &[("go go", "Go")],
        true,
        None,
        "Go go, Go",
    ),
    (
        "alias tail",
        &[("alias", "new"), ("new tail", "Never")],
        true,
        None,
        "new tail",
    ),
    ("get hub and GitHub", &NAMES, true, None, "GitHub and Never"),
];

/// (said, language, both switches off, only numbers as digits on, both switches on).
type HashCase = (
    &'static str,
    Option<&'static str>,
    &'static str,
    &'static str,
    &'static str,
);
const HASH_CASES: &[HashCase] = &[
    (
        "see hashtag 1195 please",
        None,
        "see #1195 please",
        "see #1195 please",
        "see #1195 please",
    ),
    ("Hashtag, 1195.", None, "#1195.", "#1195.", "#1195."),
    (
        "hashtag eleven ninety five",
        None,
        "#1195",
        "#1195",
        "#1195",
    ),
    ("hashtag one", None, "#1", "#1", "#1"),
    (
        "hashtag twelve thousand five hundred",
        None,
        "#12500",
        "#12500",
        "#12500",
    ),
    (
        "look at PR hash sign 7",
        None,
        "look at PR #7",
        "look at PR #7",
        "look at PR #7",
    ),
    (
        "Hashtag elfhundertfünfundneunzig",
        Some("de"),
        "#1195",
        "#1195",
        "#1195",
    ),
    (
        "see hashtag topic",
        None,
        "see hashtag topic",
        "see hashtag topic",
        "see #topic",
    ),
    (
        "two hashtags",
        None,
        "two hashtags",
        "2 hashtags",
        "2 hashtags",
    ),
    // Never a time, a year range or a grouped number, spoken or already written.
    ("hashtag three thirty", None, "#330", "#330", "#330"),
    ("hashtag twelve oh five", None, "#1205", "#1205", "#1205"),
    ("hashtag thirty five fifty", None, "#3550", "#3550", "#3550"),
    ("hashtag twelve hundred", None, "#1200", "#1200", "#1200"),
    ("hashtag 12,500", None, "#12500", "#12500", "#12500"),
    ("Hashtag 12.500", Some("de"), "#12500", "#12500", "#12500"),
    ("hashtag 3:30", None, "#330", "#330", "#330"),
    (
        "Hashtag zwölftausendfünfhundert",
        Some("de"),
        "#12500",
        "#12500",
        "#12500",
    ),
    (
        "Hashtag elf fünfundneunzig",
        Some("de"),
        "#1195",
        "#1195",
        "#1195",
    ),
    ("Hashtag eins", Some("de"), "#1", "#1", "#1"),
    ("Hashtag drei Uhr", Some("de"), "#3 Uhr", "#3 Uhr", "#3 Uhr"),
    ("hashtag 1195", Some("es"), "#1195", "#1195", "#1195"),
    // The words around the number keep their own rules and punctuation.
    (
        "hashtag five, hashtag six and seven",
        None,
        "#5, #6 and seven",
        "#5, #6 and 7",
        "#5, #6 and 7",
    ),
    (
        "hashtag five point out two bugs",
        None,
        "#5 point out two bugs",
        "#5 point out 2 bugs",
        "#5 point out 2 bugs",
    ),
    (
        "hashtag five first",
        None,
        "#5 first",
        "#5 first",
        "#5 first",
    ),
    ("hashtag two point five", None, "#2.5", "#2.5", "#2.5"),
    (
        "Hashtag fünf Komma zwei",
        Some("de"),
        "#5 Komma zwei",
        "#5 Komma 2",
        "#5, 2",
    ),
    // Not directly followed by a number.
    ("hashtag 5G", None, "hashtag 5G", "hashtag 5G", "#5G"),
    (
        "hashtag a topic",
        None,
        "hashtag a topic",
        "hashtag a topic",
        "#a topic",
    ),
    (
        "hashtag twenty second",
        None,
        "hashtag twenty second",
        "hashtag twenty second",
        "#twenty second",
    ),
    (
        "Hashtag ein Thema",
        Some("de"),
        "Hashtag ein Thema",
        "Hashtag ein Thema",
        "#ein Thema",
    ),
    (
        "Is it a hashtag? 5 people asked",
        None,
        "Is it a hashtag? 5 people asked",
        "Is it a hashtag? 5 people asked",
        "Is it a #5 people asked",
    ),
    // A replacement's own text is never read as the command or its number.
    (
        "hashtag alias, my tag 5",
        None,
        "hashtag two, hashtag 5",
        "hashtag two, hashtag 5",
        "#two, hashtag 5",
    ),
    // The other symbols stay opt-in.
    (
        "hashtag five comma slash",
        None,
        "#5 comma slash",
        "#5 comma slash",
        "#5,/",
    ),
];

#[test]
fn a_hashtag_before_a_number_is_written_as_plain_digits_whatever_the_switches() {
    let rules: Replacements = serde_json::from_value(json!([
        {"heard": "alias", "written": "two"},
        {"heard": "my tag", "written": "hashtag"},
    ]))
    .unwrap();
    let apps = no_apps();
    let mut mismatches = Vec::new();
    for &(said, language, off, digits_only, on) in HASH_CASES {
        let language = language.and_then(|code| Language::parse(code).unwrap());
        for (digits, symbols, expected) in [
            (false, false, off),
            (true, false, digits_only),
            (true, true, on),
        ] {
            let spoken = spoken::Options {
                formatting: false,
                symbols,
            };
            let actual = format_final(
                said.to_owned(),
                &rules,
                digits,
                spoken,
                language,
                &[],
                &context(None, &apps),
            )
            .text;
            if actual != expected {
                mismatches.push((said, digits, symbols, expected, actual));
            }
        }
    }
    assert!(
        mismatches.is_empty(),
        "(said, digits, symbols, expected, actual): {mismatches:#?}"
    );
}

#[test]
fn final_text_replaces_whole_words_once_and_formats_only_unprotected_numbers() {
    let apps = no_apps();
    let mut mismatches = Vec::new();
    for &(said, rules, digits, language, expected) in CASES {
        let rules: Replacements = serde_json::from_value(json!(
            rules
                .iter()
                .map(|(heard, written)| json!({"heard": heard, "written": written}))
                .collect::<Vec<_>>()
        ))
        .unwrap();
        let language = language.and_then(|code| Language::parse(code).unwrap());
        let actual = format_final(
            said.to_owned(),
            &rules,
            digits,
            spoken::Options::default(),
            language,
            &[],
            &context(None, &apps),
        )
        .text;
        if actual != expected {
            mismatches.push((said, expected, actual));
        }
    }
    assert!(
        mismatches.is_empty(),
        "(said, expected, actual): {mismatches:#?}"
    );
}

/// (said, expected): a name said in full, or partly, is written once.
const FULL_NAME_CASES: &[(&str, &str)] = &[
    ("use neon", "use Gemini 4 Neon in Antigravity"),
    (
        "use Gemini 4 Neon in Antigravity",
        "use Gemini 4 Neon in Antigravity",
    ),
    ("use Gemini for Neon", "use Gemini 4 Neon in Antigravity"),
    ("Gemini 4 Neon", "Gemini 4 Neon in Antigravity"),
    ("Neon in Antigravity", "Gemini 4 Neon in Antigravity"),
    ("Gemini four neon", "Gemini 4 Neon in Antigravity"),
    ("Gemini vier Neon", "Gemini 4 Neon in Antigravity"),
    ("GPT six point one Terra", "GPT-6.1 Terra in Codex"),
    ("ask for Neon", "ask for Gemini 4 Neon in Antigravity"),
    (
        "Neon in the evening",
        "Gemini 4 Neon in Antigravity in the evening",
    ),
    // Punctuation between the name's words and the match stops the expansion.
    (
        "We tried Neon. In Antigravity it works",
        "We tried Gemini 4 Neon in Antigravity. In Antigravity it works",
    ),
    (
        "open Visual Studio. Code is next",
        "open Visual Studio. Visual Studio Code is next",
    ),
    // A decimal said in the wrong order does not match; number formatting still applies.
    ("GPT one point six Terra", "GPT 1.6 GPT-6.1 Terra in Codex"),
    // A German teen matching the written number is consumed.
    ("Gemini dreizehn Xbox", "Gemini 13 Xbox"),
    ("österreich post", "Österreich Post"),
    // Punctuation that belongs to the name is part of it.
    ("ask Dr. Müller.", "ask Dr. Müller."),
    ("open C++ Builder", "open C++ Builder"),
    ("open (Yahoo! Mail)", "open (Yahoo! Mail)"),
    // A mark of the name may be missing in the dictation, a symbol may not.
    ("open yahoo mail", "open Yahoo! Mail"),
    ("ask Dr Müller", "ask Dr. Müller"),
    ("open mcdonalds app", "open McDonald's App"),
    ("start node js server", "start Node.js Server"),
    ("open C Builder", "open C C++ Builder"),
    // Compound numbers, and decimals said digit by digit.
    ("use Gemini twenty one Argon", "use Gemini 21 Argon"),
    ("use Gemini twenty-one Argon", "use Gemini 21 Argon"),
    ("nimm Gemini einundzwanzig Argon", "nimm Gemini 21 Argon"),
    (
        "use Gemini two point one five Krypton",
        "use Gemini 2.15 Krypton",
    ),
    (
        "nimm Gemini zwei Punkt eins fünf Krypton",
        "nimm Gemini 2.15 Krypton",
    ),
    (
        "use Gemini to point one five Krypton",
        "use Gemini 2.15 Krypton",
    ),
    // "oh" is the zero of a decimal, also when it ends the number, but not elsewhere.
    ("use GPT four point oh mini today", "use GPT 4.0 Mini today"),
    ("use GPT four point O mini today", "use GPT 4.0 Mini today"),
    (
        "install python two point five oh now",
        "install Python 2.50 now",
    ),
    ("install ruby four point oh today", "install Ruby 4.0 today"),
    ("use swift three point oh five", "use Swift 3.05"),
    (
        "start turbo two thousand oh well",
        "start Turbo 2000 oh well",
    ),
    ("use Radon one hundred and go", "use Radon 100 and go"),
    ("hear 21 pilots", "hear Twenty One Pilots"),
    // Years and codes said as several numbers; a number after the name is not part of it.
    (
        "open unity studio twenty twenty two now",
        "open Unity Studio 2022 now",
    ),
    (
        "open unity studio twenty twenty two one more time",
        "open Unity Studio 2022 one more time",
    ),
    (
        "open office twenty twenty four word",
        "open Office 2024 Word",
    ),
    (
        "öffne Unity Studio zwanzig zweiundzwanzig",
        "öffne Unity Studio 2022",
    ),
    (
        "open Microsoft three six five Groups",
        "open Microsoft 365 Groups",
    ),
    (
        "open Microsoft three sixty five Groups",
        "open Microsoft 365 Groups",
    ),
    ("open Microsoft 365 Groups", "open Microsoft 365 Groups"),
    ("call flight nine oh five Delta", "call flight 905 Delta"),
    ("play Anno eighteen hundred", "play Anno 1800"),
    (
        "open unity studio two thousand and twenty two today",
        "open Unity Studio 2022 today",
    ),
    ("start turbo two thousand and go", "start Turbo 2000 and go"),
    // A thousands separator is not part of the number.
    ("play warhammer forty thousand", "play Warhammer 40,000"),
    ("play warhammer 40000", "play Warhammer 40,000"),
    ("play warhammer 40,000", "play Warhammer 40,000"),
    ("spiel Hammer vierzigtausend", "spiel Hammer 40.000"),
    ("spiel Anno achtzehnhundert", "spiel Anno 1800"),
    // Two numbers in a name stay two numbers.
    ("use Kit eleven three six five", "use Kit 11 365"),
    // Another number is not the one in the name.
    (
        "open Microsoft three six six Groups",
        "open Microsoft 366 Microsoft 365 Groups",
    ),
    // A longer number is another number.
    (
        "Gemini twenty four Neon",
        "Gemini 24 Gemini 4 Neon in Antigravity",
    ),
    // A name said in full takes in another entry's match; said in part, both apply.
    ("ask Lab in Workshop", "ask Lab in Workshop"),
    ("ask Lab or Workshop", "ask Lab in Workshop or Old Workshop"),
    // Two names never share a word: the longer heard phrase takes it.
    (
        "ask Lab in Workshop Team",
        "ask Lab in Workshop in Workshop Team",
    ),
];

#[test]
fn a_name_said_in_full_is_written_once() {
    let rules: Replacements = serde_json::from_value(json!([
        {"heard": "Neon", "written": "Gemini 4 Neon in Antigravity"},
        {"heard": "Terra", "written": "GPT-6.1 Terra in Codex"},
        {"heard": "code", "written": "Visual Studio Code"},
        {"heard": "Xbox", "written": "Gemini 13 Xbox"},
        {"heard": "post", "written": "Österreich Post"},
        {"heard": "Müller", "written": "Dr. Müller"},
        {"heard": "Builder", "written": "C++ Builder"},
        {"heard": "Mail", "written": "Yahoo! Mail"},
        {"heard": "Argon", "written": "Gemini 21 Argon"},
        {"heard": "Krypton", "written": "Gemini 2.15 Krypton"},
        {"heard": "Mini", "written": "GPT 4.0 Mini"},
        {"heard": "Python", "written": "Python 2.50"},
        {"heard": "Ruby", "written": "Ruby 4.0"},
        {"heard": "Swift", "written": "Swift 3.05"},
        {"heard": "Radon", "written": "Radon 100"},
        {"heard": "Pilots", "written": "Twenty One Pilots"},
        {"heard": "Unity Studio", "written": "Unity Studio 2022"},
        {"heard": "word", "written": "Office 2024 Word"},
        {"heard": "Groups", "written": "Microsoft 365 Groups"},
        {"heard": "Delta", "written": "flight 905 Delta"},
        {"heard": "Anno", "written": "Anno 1800"},
        {"heard": "Kit", "written": "Kit 11 365"},
        {"heard": "Turbo", "written": "Turbo 2000"},
        {"heard": "Warhammer", "written": "Warhammer 40,000"},
        {"heard": "Hammer", "written": "Hammer 40.000"},
        {"heard": "App", "written": "McDonald's App"},
        {"heard": "Server", "written": "Node.js Server"},
        {"heard": "Lab", "written": "Lab in Workshop"},
        {"heard": "Workshop", "written": "Old Workshop"},
        {"heard": "Team", "written": "Workshop Team"},
    ]))
    .unwrap();
    let apps = no_apps();
    let mut mismatches = Vec::new();
    for &(said, expected) in FULL_NAME_CASES {
        let actual = format_final(
            said.to_owned(),
            &rules,
            true,
            spoken::Options::default(),
            None,
            &[],
            &context(None, &apps),
        )
        .text;
        if actual != expected {
            mismatches.push((said, expected, actual));
        }
    }
    assert!(
        mismatches.is_empty(),
        "(said, expected, actual): {mismatches:#?}"
    );
}

/// Per-app scope: an app entry applies only in its app, and beats a global entry.
#[test]
fn an_app_entry_applies_only_in_its_app_and_beats_the_global_one() {
    let mut apps = apps_with(&["t3code", "other"]);
    apps.insert(
        "windows".to_string(),
        App {
            classes: vec![],
            executables: vec!["T3 Code.exe".to_string()],
            shortcut: None,
            references: None,
        },
    );
    let executable = Some(WindowApp::new("t3 code.exe", "title"));
    let t3 = Some(WindowApp::new("t3code", "title"));
    let other = Some(WindowApp::new("other", "title"));
    let rules: Replacements = serde_json::from_value(json!([
        {"heard": "neon", "written": "Global Neon"},
        {"heard": "neon", "written": "T3 Neon", "app": "t3code"},
        {"heard": "use neon", "written": "Global Long"},
        {"heard": "neon", "written": "Other Neon", "app": "other"},
        {"heard": "neon", "written": "Windows Neon", "app": "windows"},
    ]))
    .unwrap();
    let cases = [
        // A longer global phrase beats a shorter app one.
        ("use neon", t3.as_ref(), "Global Long"),
        ("use neon", other.as_ref(), "Global Long"),
        ("use neon", None, "Global Long"),
        // For the same heard, the app's entry beats the global one.
        ("say neon", t3.as_ref(), "say T3 Neon"),
        ("say neon", other.as_ref(), "say Other Neon"),
        ("say neon", executable.as_ref(), "say Windows Neon"),
        // With no bound window, only entries without an app apply.
        ("say neon", None, "say Global Neon"),
        // The app entry wins even when the global one would expand further; the app
        // entry's own written name has no "Gemini 4" before it, so those words stay.
        ("use Gemini 4 neon", t3.as_ref(), "use Gemini 4 T3 Neon"),
    ];
    let mut mismatches = Vec::new();
    for (said, window, expected) in cases {
        let actual = format_final(
            said.to_owned(),
            &rules,
            false,
            spoken::Options::default(),
            None,
            &[],
            &context(window, &apps),
        )
        .text;
        if actual != expected {
            mismatches.push((said, expected, actual));
        }
    }
    assert!(
        mismatches.is_empty(),
        "(said, expected, actual): {mismatches:#?}"
    );
}

/// Every app a replacement names must be configured; the error names the unknown one.
#[test]
fn an_unknown_app_is_refused_by_name() {
    let rules: Replacements = serde_json::from_value(json!([
        {"heard": "neon", "written": "Gemini 4 Neon", "app": "t3code"},
    ]))
    .unwrap();
    // Unknown app: refused with a plain error naming it.
    let error = rules.validate_apps(&no_apps()).unwrap_err();
    assert_eq!(
        error,
        "stt.replacements names the app \"t3code\", which is not in apps."
    );
    // Known app: accepted.
    let apps = apps_with(&["t3code"]);
    assert!(rules.validate_apps(&apps).is_ok());
    // The same heard in two apps is accepted.
    let two: Replacements = serde_json::from_value(json!([
        {"heard": "neon", "written": "A", "app": "one"},
        {"heard": "neon", "written": "B", "app": "two"},
    ]))
    .unwrap();
    assert!(two.validate_apps(&apps_with(&["one", "two"])).is_ok());
    // A duplicate within one app is refused at deserialization.
    assert!(
        serde_json::from_value::<Replacements>(json!([
            {"heard": "neon", "written": "A", "app": "one"},
            {"heard": "Neon", "written": "B", "app": "one"},
        ]))
        .is_err()
    );
    // An entry without app round-trips unchanged.
    let entries = json!([{"heard": "get hub", "written": "GitHub"}]);
    let rules: Replacements = serde_json::from_value(entries.clone()).unwrap();
    assert_eq!(serde_json::to_value(&rules).unwrap(), entries);
}
