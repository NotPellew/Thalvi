//! The config loader and its settings, tested.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::capture::{CaptureRoute, Ending};
use crate::cues::Cue;
use crate::entries::LiveKind;
use crate::models::{CatalogHead, CatalogSpeech};
use crate::transducer::SpeechChoice;
use crate::wake::HeadModel;
use crate::writing::DEFAULT_PROMPT;

fn parse(json: &str) -> Result<DesktopConfig, ConfigError> {
    DesktopConfig::from_json_str(json)
}

#[test]
fn gnome_paste_is_off_by_default_and_stored_only_when_on() {
    let config = parse("{}").unwrap();
    assert!(!config.gnome_paste);
    let written = serde_json::to_value(&config).unwrap();
    assert!(
        written.get("gnome_paste").is_none(),
        "off is not written: {written}"
    );
    let on = parse(r#"{"gnome_paste": true}"#).unwrap();
    assert!(on.gnome_paste);
    let written = serde_json::to_value(&on).unwrap();
    assert_eq!(written["gnome_paste"], serde_json::json!(true));
    assert_eq!(parse(&written.to_string()).unwrap(), on);
    assert!(parse(r#"{"gnome_paste": "yes"}"#).is_err());
}

#[test]
fn desktop_control_is_off_by_default_and_stored_only_when_on() {
    let config = parse("{}").unwrap();
    assert!(!config.desktop_control);
    let written = serde_json::to_value(&config).unwrap();
    assert!(
        written.get("desktop_control").is_none(),
        "off is not written: {written}"
    );
    let on = parse(r#"{"desktop_control": true}"#).unwrap();
    assert!(on.desktop_control);
    let written = serde_json::to_value(&on).unwrap();
    assert_eq!(written["desktop_control"], serde_json::json!(true));
    assert_eq!(parse(&written.to_string()).unwrap(), on);
    assert!(parse(r#"{"desktop_control": "yes"}"#).is_err());
}

#[test]
fn an_empty_config_uses_the_defaults() {
    let config = parse("{}").unwrap();
    assert_eq!(config.stt, SttConfig::default());
    assert_eq!(
        config.stt.entries.active_live().kind,
        LiveKind::OnDevice(SpeechChoice::Catalog(CatalogSpeech::Nemotron160ms))
    );
    assert_eq!(config.wake, WakeConfig::default());
    assert_eq!(config.cues, Cues::default());
    assert_eq!(config.endings, Endings::default());
    assert!(!config.start_at_login);
    assert!(!config.show_in_menu);
    assert!(!config.desktop_control);
    assert_eq!(config.keys, default_keys(&desktop_defaults()));
    assert_eq!(config.writing, None);
}

const WINDOWS: fn() -> KeyDefaults = || (KeyName::alt_z(), KeyName::alt_x(), KeyName::alt_c());
const HYPRLAND: fn() -> KeyDefaults = || (KeyName::f9(), KeyName::f10(), KeyName::f11());

/// The config `json` as a desktop with `defaults` loads it.
fn loaded(json: &str, defaults: &KeyDefaults) -> Result<DesktopConfig, String> {
    build(
        serde_json::from_str(json).map_err(|error| error.to_string())?,
        defaults,
    )
}

#[test]
fn wake_words_are_on_unless_the_file_turns_them_off_and_only_off_is_stored() {
    for (json, enabled) in [
        ("{}", true),
        (r#"{"wake": {}}"#, true),
        (r#"{"wake": {"enabled": true}}"#, true),
        (r#"{"wake": {"enabled": false}}"#, false),
        (
            r#"{"wake": {"capture": {"model": "hey_jarvis"}, "enabled": false}}"#,
            false,
        ),
    ] {
        let config = DesktopConfig::from_json_str(json).unwrap();
        assert_eq!(config.wake.enabled(), enabled, "{json}");
        let written = serde_json::to_value(&config).unwrap();
        assert_eq!(
            written["wake"].get("enabled"),
            (!enabled).then_some(&serde_json::json!(false)),
            "{json}"
        );
        let again = DesktopConfig::from_json_str(&written.to_string()).unwrap();
        assert_eq!(again.wake, config.wake, "{json}");
    }
    assert!(DesktopConfig::from_json_str(r#"{"wake": {"enabled": "no"}}"#).is_err());
}

/// The rows `config` lists, as `"action mode key"`.
fn rows(config: &DesktopConfig) -> Vec<String> {
    config
        .keys
        .iter()
        .map(|bind| format!("{} {} {}", bind.action.name(), bind.mode.name(), bind.key))
        .collect()
}

#[test]
fn the_keys_are_the_desktops_defaults_and_are_stored_only_when_they_differ() {
    // (desktop, stored in the file, rows in effect, stored again)
    type Case = (
        fn() -> KeyDefaults,
        &'static str,
        &'static [&'static str],
        bool,
    );
    let cases: [Case; 4] = [
        (
            HYPRLAND,
            "{}",
            &["dictate hold F9", "audio hold F10"],
            false,
        ),
        (
            WINDOWS,
            "{}",
            &["dictate hold Alt+KeyZ", "audio hold Alt+KeyX"],
            false,
        ),
        (
            HYPRLAND,
            r#"{"keys": [{"action": "dictate", "mode": "toggle", "key": "F7"}]}"#,
            &["dictate toggle F7"],
            true,
        ),
        (
            HYPRLAND,
            r#"{"keys": [
                {"action": "dictate", "mode": "hold", "key": "F9"},
                {"action": "audio", "mode": "hold", "key": "F10"}
            ]}"#,
            &["dictate hold F9", "audio hold F10"],
            false,
        ),
    ];
    for (desktop, json, in_effect, stored) in cases {
        let defaults = desktop();
        let config = loaded(json, &defaults).unwrap();
        assert_eq!(rows(&config), in_effect, "{json}");
        let written = config
            .serialize_for(serde_json::value::Serializer, &defaults)
            .unwrap();
        assert_eq!(written.get("keys").is_some(), stored, "{json}");
        assert_eq!(loaded(&written.to_string(), &defaults).unwrap(), config);
    }
}

#[test]
fn the_control_key_is_the_desktops_default_and_is_stored_only_when_it_differs() {
    for (defaults, key) in [(WINDOWS, "Alt+KeyZ"), (HYPRLAND, "F9")] {
        let conflict = format!(r#"{{"desktop_control":true,"control_key":"{key}"}}"#);
        assert!(loaded(&conflict, &defaults()).unwrap_err().contains(key));
    }
    for (desktop, json, in_effect, stored) in [
        (HYPRLAND, "{}", "F11", false),
        (HYPRLAND, r#"{"control_key": "F11"}"#, "F11", false),
        (HYPRLAND, r#"{"control_key": "F7"}"#, "F7", true),
        (WINDOWS, "{}", "Alt+KeyC", false),
        (WINDOWS, r#"{"control_key": "F11"}"#, "F11", true),
    ] {
        let defaults = desktop();
        let config = loaded(json, &defaults).unwrap();
        assert_eq!(config.control_key.to_string(), in_effect, "{json}");
        let written = config
            .serialize_for(serde_json::value::Serializer, &defaults)
            .unwrap();
        assert_eq!(written.get("control_key").is_some(), stored, "{json}");
        assert_eq!(
            loaded(&written.to_string(), &defaults).unwrap(),
            config,
            "{json}"
        );
    }
    for (json, because) in [
        (r#"{"control_key": "Nope"}"#, "is not a key name"),
        (r#"{"control_key": "KeyZ"}"#, "needs a modifier"),
    ] {
        let refused = loaded(json, &HYPRLAND()).unwrap_err();
        assert!(refused.contains(because), "{json}: {refused}");
    }
}

#[test]
fn the_control_key_is_read_before_desktop_control_is_checked_against_it() {
    let accept = |_: &[KeyBind]| -> Result<(), HostError> { Ok(()) };
    // (desktop, the default Control key another shortcut takes, the Control key moved to)
    for (desktop, taken, moved) in [(HYPRLAND, "F11", "F7"), (WINDOWS, "Alt+KeyC", "F7")] {
        let defaults = desktop();
        let json = format!(
            r#"{{"keys": [{{"action": "audio", "mode": "hold", "key": "{taken}"}}], "desktop_control": true, "control_key": "{moved}"}}"#
        );
        let config = loaded(&json, &defaults).unwrap();

        let written = config
            .serialize_for(serde_json::value::Serializer, &defaults)
            .unwrap()
            .to_string();
        let LoadedConfig {
            config: again,
            unreadable,
            ..
        } = load_with(Path::new("desktop.json"), &written, &defaults, accept)
            .unwrap_or_else(|error| panic!("{written}: {error}"));
        assert_eq!(again, config, "{written}");
        assert!(unreadable.is_empty(), "{written}: {unreadable:?}");

        let conflict = format!(
            r#"{{"keys": [{{"action": "audio", "mode": "hold", "key": "{moved}"}}], "desktop_control": true, "control_key": "{moved}"}}"#
        );
        let LoadedConfig {
            config, unreadable, ..
        } = load_with(Path::new("desktop.json"), &conflict, &defaults, accept)
            .unwrap_or_else(|error| panic!("{conflict}: {error}"));
        assert!(!config.desktop_control, "{conflict}");
        assert_eq!(unreadable.len(), 1, "{conflict}: {unreadable:?}");
        assert_eq!(unreadable[0].key, "desktop_control", "{conflict}");
        assert!(
            unreadable[0]
                .reason
                .contains(&format!("{moved} is already assigned")),
            "{conflict}: {}",
            unreadable[0].reason
        );
    }
}

#[test]
fn every_action_needs_a_key_that_starts_it_and_one_that_ends_it() {
    let keys = |json: &str| loaded(json, &HYPRLAND());
    for (json, expected) in [
        (
            r#"{"keys": [{"action": "t3_audio", "mode": "hold", "key": "F7"}]}"#,
            "unknown variant `t3_audio`",
        ),
        (
            r#"{"keys": [{"action": "audio", "mode": "toggle", "key": "F7"}]}"#,
            "Record audio requires Hold mode",
        ),
        (
            r#"{"keys": [{"action": "paste_last", "mode": "toggle", "key": "F7"}]}"#,
            "Paste last dictation requires Start mode",
        ),
        (
            r#"{"keys": [{"action": "paste_last", "mode": "start", "key": "Ctrl+Alt+KeyV"}]}"#,
            "Paste last dictation needs a key without a modifier",
        ),
        (
            r#"{"keys": [{"action": "paste_last", "mode": "start", "key": "AltRight"}]}"#,
            "Paste last dictation needs a key without a modifier",
        ),
        (
            r#"{"keys": [{"action": "dictate", "mode": "stop", "key": "F7"}]}"#,
            "The Dictate keys can end a capture but none can start one. Give a row Hold or Toggle mode, or add a Start key.",
        ),
        (
            r#"{"keys": [{"action": "write", "mode": "start", "key": "F7"}]}"#,
            "The Write keys can start a capture but none can end it. Give a row Hold or Toggle mode, or add a Stop key.",
        ),
    ] {
        let error = keys(json).unwrap_err();
        assert!(error.contains(expected), "{json}: {error}");
    }
    for good in [
        r#"{"keys": [{"action": "audio", "mode": "hold", "key": "F7"},
                     {"action": "write", "mode": "hold", "key": "F8"}]}"#,
        r#"{"keys": [{"action": "dictate", "mode": "start", "key": "F7"},
                     {"action": "dictate", "mode": "stop", "key": "F8"}]}"#,
        r#"{"keys": [{"action": "dictate", "mode": "toggle", "key": "F7"}]}"#,
        r#"{"keys": [{"action": "paste_last", "mode": "start", "key": "F7"}]}"#,
        r#"{"keys": []}"#,
    ] {
        let config = keys(good).unwrap_or_else(|error| panic!("{good}: {error}"));
        assert_eq!(
            loaded(&serde_json::to_string(&config).unwrap(), &HYPRLAND()).unwrap(),
            config
        );
    }
}

#[test]
fn key_rows_refuse_a_key_twice_and_a_mode_that_is_no_mode() {
    let error = loaded(
        r#"{"keys": [{"action": "dictate", "mode": "hold", "key": "F7"},
                     {"action": "write", "mode": "toggle", "key": "F7"}]}"#,
        &HYPRLAND(),
    )
    .unwrap_err();
    assert!(error.contains("F7 is bound more than once"), "{error}");
    let error = loaded(
        r#"{"keys": [{"action": "dictate", "mode": "strt", "key": "F7"}]}"#,
        &HYPRLAND(),
    )
    .unwrap_err();
    assert!(
        error.contains("mode must be hold, toggle, start or stop"),
        "{error}"
    );
    let error = loaded(
        r#"{"keys": [{"action": "listen", "mode": "hold", "key": "F7"}]}"#,
        &HYPRLAND(),
    )
    .unwrap_err();
    assert!(error.contains("unknown variant `listen`"), "{error}");
    let error = loaded(
        r#"{"keys": [{"action": "dictate", "mode": "hold", "key": "KeyZ"}]}"#,
        &HYPRLAND(),
    )
    .unwrap_err();
    assert!(error.contains("needs a modifier"), "{error}");
}

#[test]
fn the_writing_endpoint_is_absent_by_default_and_refused_when_it_cannot_be_used() {
    let writing = |json: &str| parse(json).map(|config| config.writing);
    assert_eq!(writing(r#"{"writing": null}"#).unwrap(), None);
    assert_eq!(
        writing(r#"{"writing": {"numbers_as_digits": true}}"#).unwrap(),
        None,
        "on with no endpoint is the default and is not kept"
    );
    assert_eq!(writing(r#"{"writing": {}}"#).unwrap(), None);
    let off = writing(r#"{"writing": {"numbers_as_digits": false}}"#)
        .unwrap()
        .unwrap();
    assert!(!off.numbers_as_digits());
    assert!(!off.has_endpoint(), "the switch needs no endpoint");
    let endpoint = writing(r#"{"writing": {"url": "http://127.0.0.1:9/v1/", "model": " m "}}"#)
        .unwrap()
        .unwrap();
    assert_eq!(endpoint.model(), "m");
    assert_eq!(
        endpoint.prompt(),
        DEFAULT_PROMPT,
        "no prompt means the default"
    );
    for (json, expected) in [
        (
            r#"{"writing": {"url": "http://x", "model": "m", "prompt": " \n"}}"#,
            "writing.prompt must not be blank",
        ),
        (
            r#"{"writing": {"url": "ftp://x", "model": "m"}}"#,
            "writing.url must be",
        ),
        (
            r#"{"writing": {"url": "http://x", "model": " "}}"#,
            "writing.model must be",
        ),
        (
            r#"{"writing": {"url": "http://x"}}"#,
            "writing.model must be",
        ),
        (
            r#"{"writing": {"url": "http://x", "prompt": "Be brief."}}"#,
            "writing.model must be",
        ),
        (
            r#"{"writing": {"prompt": " \n"}}"#,
            "writing.prompt must not be blank",
        ),
        (
            r#"{"writing": {"url": "http://x", "model": "m", "tone": 1}}"#,
            "unknown field `tone`",
        ),
        (
            r#"{"writing": {"url": "http://x", "model": "m", "openings": [{"phrase": "?!", "prompt": "p"}]}}"#,
            "writing.openings needs a phrase",
        ),
        (
            r#"{"writing": {"url": "http://x", "model": "m", "openings": [{"phrase": "a b", "prompt": " "}]}}"#,
            "writing.openings has a blank prompt for “a b”",
        ),
        (
            r#"{"writing": {"url": "http://x", "model": "m", "openings": [{"phrase": "A b", "prompt": "p"}, {"phrase": "a, B!", "prompt": "q"}]}}"#,
            "writing.openings has “a b” twice.",
        ),
        (
            r#"{"writing": {"url": "http://x", "model": "m", "apps": [{"app": " ", "prompt": "p"}]}}"#,
            "writing.apps has a blank app.",
        ),
        (
            r#"{"writing": {"url": "http://x", "model": "m", "apps": [{"app": "kitty", "prompt": " \n"}]}}"#,
            "writing.apps has a blank prompt.",
        ),
        (
            r#"{"writing": {"clean_dictation": true}}"#,
            "writing.clean_dictation needs a writing endpoint",
        ),
        (
            r#"{"writing": {"prompt": "Be brief."}}"#,
            "writing.prompt needs a writing endpoint",
        ),
        (
            r#"{"writing": {"openings": [{"phrase": "a b", "prompt": "p"}]}}"#,
            "writing.openings needs a writing endpoint",
        ),
        (
            r#"{"writing": {"apps": [{"app": "kitty", "prompt": "p"}]}}"#,
            "writing.apps needs a writing endpoint",
        ),
        (
            r#"{"writing": {"chat_build": "cpu"}}"#,
            "writing.chat_build needs a writing endpoint",
        ),
        (
            r#"{"writing": {"api_key": "k"}}"#,
            "writing.api_key needs a writing endpoint",
        ),
    ] {
        let error = writing(json).unwrap_err().to_string();
        assert!(error.contains(expected), "{json}: {error}");
    }
}

#[test]
fn a_writing_prompt_is_kept_only_when_it_differs_from_the_default() {
    let stored = |prompt: &str| {
        let json = json!({"writing": {"url": "http://x", "model": "m", "prompt": prompt}});
        let config = parse(&json.to_string()).unwrap();
        let written = serde_json::to_value(&config).unwrap();
        assert_eq!(parse(&written.to_string()).unwrap(), config);
        (
            config.writing.unwrap().prompt().to_owned(),
            written["writing"].get("prompt").cloned(),
        )
    };
    let cleaned =
        parse(r#"{"writing": {"url": "http://x", "model": "m", "clean_dictation": true}}"#)
            .unwrap();
    assert!(cleaned.writing.as_ref().unwrap().clean_dictation());
    let stored_flag = serde_json::to_value(&cleaned).unwrap();
    assert_eq!(stored_flag["writing"]["clean_dictation"], true);
    let off = parse(r#"{"writing": {"url": "http://x", "model": "m"}}"#).unwrap();
    assert!(!off.writing.as_ref().unwrap().clean_dictation());
    assert!(
        serde_json::to_value(&off).unwrap()["writing"]
            .get("clean_dictation")
            .is_none()
    );
    assert_eq!(stored(DEFAULT_PROMPT), (DEFAULT_PROMPT.to_owned(), None));
    assert_eq!(
        stored("  Be brief.\n"),
        ("Be brief.".to_owned(), Some(json!("Be brief.")))
    );
}

#[test]
fn writing_rules_round_trip_normalized_and_empty_lists_are_not_written() {
    let endpoint = json!({"url": "http://x", "model": "m"});
    for (field, input, normalized) in [
        (
            "openings",
            json!([{"phrase": "Write me an e-mail", "prompt": " Short. "}]),
            json!([{"phrase": "write me an e mail", "prompt": "Short."}]),
        ),
        (
            "openings",
            json!([{"phrase": "Never mindİ", "prompt": "p"}]),
            json!([{"phrase": "never mindi", "prompt": "p"}]),
        ),
        (
            "apps",
            json!([
                {"app": " kitty ", "prompt": " One line. "},
                {"app": " firefox ", "title": " Gmail ", "prompt": " Polite. "},
                {"app": " editor ", "title": " ", "prompt": " Clear. "}
            ]),
            json!([
                {"app": "kitty", "prompt": "One line."},
                {"app": "firefox", "title": "Gmail", "prompt": "Polite."},
                {"app": "editor", "prompt": "Clear."}
            ]),
        ),
    ] {
        let written = |rules: serde_json::Value| {
            let mut writing = endpoint.clone();
            writing[field] = rules;
            let config = parse(&json!({"writing": writing}).to_string()).unwrap();
            let written = serde_json::to_value(&config).unwrap();
            assert_eq!(parse(&written.to_string()).unwrap(), config);
            written["writing"].clone()
        };
        assert_eq!(written(input)[field], normalized, "{field}");
        assert!(written(json!([])).get(field).is_none(), "{field}");
        let plain = parse(&json!({"writing": endpoint}).to_string()).unwrap();
        assert!(
            serde_json::to_value(&plain).unwrap()["writing"]
                .get(field)
                .is_none(),
            "{field}"
        );
    }
}

#[test]
fn the_word_list_round_trips_trimmed_and_a_refused_one_names_the_limit() {
    let config = parse(r#"{"stt": {"phrases": [" Cybrex2 ", "Thalvi"]}}"#).unwrap();
    assert_eq!(config.stt.phrases.phrases(), ["Cybrex2", "Thalvi"]);
    let written = serde_json::to_string(&config).unwrap();
    assert_eq!(parse(&written).unwrap().stt.phrases, config.stt.phrases);
    assert!(
        !serde_json::to_string(&parse("{}").unwrap())
            .unwrap()
            .contains("phrases")
    );
    let error = parse(r#"{"stt": {"phrases": [""]}}"#)
        .unwrap_err()
        .to_string();
    assert!(error.contains("1 to 40 characters"), "{error}");
}

#[test]
fn replacements_round_trip_exactly_and_an_empty_list_is_omitted() {
    let entries = json!([{"heard": "get hub", "written": " GitHub  "},
        {"heard": "Ä".repeat(60), "written": "Ä".repeat(60)}]);
    let config = parse(&json!({"stt": {"replacements": entries}}).to_string()).unwrap();
    let written = serde_json::to_value(&config).unwrap();
    assert_eq!(written["stt"]["replacements"], entries);
    assert_eq!(parse(&written.to_string()).unwrap(), config);
    for input in ["{}", r#"{"stt":{"replacements":[]}}"#] {
        assert!(
            serde_json::to_value(parse(input).unwrap()).unwrap()["stt"]
                .get("replacements")
                .is_none()
        );
    }
    let full: Vec<_> = (0..100)
        .map(|index| json!({"heard": format!("term {index}"), "written": "term"}))
        .collect();
    let config = parse(&json!({"stt": {"replacements": full}}).to_string()).unwrap();
    assert_eq!(
        serde_json::to_value(config).unwrap()["stt"]["replacements"],
        json!(full)
    );
}

#[test]
fn replacement_validation_names_the_failed_rule() {
    let entry = |heard: &str, written: &str| json!({"heard": heard, "written": written});
    let too_many: Vec<_> = (0..101)
        .map(|index| entry(&format!("term {index}"), "term"))
        .collect();
    let mut mismatches = Vec::new();
    for (entries, reason) in [
        (
            json!([entry("", "GitHub")]),
            "Heard phrases must be 1 to 60 characters.",
        ),
        (
            json!([entry(&"ä".repeat(61), "GitHub")]),
            "Heard phrases must be 1 to 60 characters.",
        ),
        (
            json!([entry("?!", "GitHub")]),
            "A heard phrase must contain a letter or digit.",
        ),
        (
            json!([entry("get hub", "")]),
            "Written replacements must be 1 to 60 characters.",
        ),
        (
            json!([entry("get hub", &"ä".repeat(61))]),
            "Written replacements must be 1 to 60 characters.",
        ),
        (
            json!([entry("ÄΣ", "one"), entry("äς", "two")]),
            "Each heard phrase must be unique, ignoring case.",
        ),
        (
            json!(too_many),
            "Replacements can hold at most 100 entries.",
        ),
    ] {
        let actual = parse(&json!({"stt": {"replacements": entries}}).to_string())
            .err()
            .map(|error| error.to_string());
        let expected = format!("The desktop config is not valid: {reason}");
        if actual.as_deref() != Some(expected.as_str()) {
            mismatches.push((expected, actual));
        }
    }
    assert!(mismatches.is_empty(), "(expected, actual): {mismatches:#?}");
}

#[test]
fn every_setting_is_read() {
    let config = DesktopConfig::from_json_str(
        r#"{
            "wake": {"capture": {"model": "hey_jarvis", "threshold": 0.7}},
            "cues": {"wake": false, "error": false},
            "ending_pause": {"paste": 1, "submit": 3},
            "capture_limits": {"idle": 90},
            "endings": {
                "Send It": "submit", "paste": "paste", "write it": "write", "do it": "task",
                "scratch": "scratch", "cancel": "cancel"
            },
            "recordings": {"metrics": true, "audio": true}
        }"#,
    )
    .unwrap();
    assert_eq!(
        config.stt.entries.active_live().kind,
        LiveKind::OnDevice(SpeechChoice::Catalog(CatalogSpeech::ALL[0]))
    );
    assert_eq!(
        config.wake.capture().model,
        HeadModel::Catalog(CatalogHead::HeyJarvis)
    );
    assert!((config.wake.capture().threshold.get() - 0.7).abs() < f32::EPSILON);
    assert_eq!(
        config.cues,
        Cues {
            wake: false,
            error: false,
            ..Cues::default()
        }
    );
    assert_eq!(
        [
            CaptureRoute::Paste,
            CaptureRoute::Submit,
            CaptureRoute::Task
        ]
        .map(|route| config.ending_pause.get(route)),
        [
            Duration::from_secs(1),
            Duration::from_secs(3),
            Duration::from_millis(2500)
        ]
    );
    assert_eq!(
        [config.capture_limits.idle(), config.capture_limits.max()],
        [Duration::from_secs(90), Duration::from_secs(300)]
    );
    assert_eq!(
        config.endings,
        Endings::try_from(BTreeMap::from([
            ("send it".to_owned(), Ending::Submit),
            ("paste".to_owned(), Ending::Paste),
            ("write it".to_owned(), Ending::Write),
            ("do it".to_owned(), Ending::Task),
            ("scratch".to_owned(), Ending::Scratch),
            ("cancel".to_owned(), Ending::Cancel),
        ]))
        .unwrap()
    );
    assert_eq!(
        config.recordings,
        RecordKinds {
            metrics: true,
            text: false,
            audio: true
        }
    );
}

#[test]
fn each_cue_switch_turns_off_only_its_own_cue() {
    let all = [
        Cue::Wake,
        Cue::Provisional,
        Cue::Cancelled,
        Cue::Accepted,
        Cue::Error,
    ];
    for (key, off) in [
        ("wake", Cue::Wake),
        ("provisional", Cue::Provisional),
        ("cancelled", Cue::Cancelled),
        ("accepted", Cue::Accepted),
        ("error", Cue::Error),
    ] {
        let config = parse(&format!(r#"{{"cues": {{"{key}": false}}}}"#)).unwrap();
        for cue in all {
            assert_eq!(config.cues.enabled(cue), cue != off, "{key} {cue:?}");
        }
    }
}

fn script(fields: &str) -> String {
    format!(r#"{{"apps": {{"t3": {{"classes": ["a"]}}}}, "scripts": [{{{fields}}}]}}"#)
}

#[test]
fn saving_a_script_preserves_its_named_app_when_two_apps_have_the_same_settings() {
    let config = parse(
        r#"{"apps": {"a": {"classes": ["terminal"]}, "b": {"classes": ["terminal"]}},
            "scripts": [{"phrase": "switch", "action": "focus_app", "destination": "b"}]}"#,
    )
    .unwrap();
    let mut saved = serde_json::to_value(&config).unwrap();
    assert_eq!(saved["scripts"][0]["destination"], "b");
    saved["apps"]["a"]["classes"] = serde_json::json!(["other-terminal"]);
    let reloaded = parse(&saved.to_string()).unwrap();
    assert_eq!(reloaded.scripts, config.scripts);
}

#[test]
fn apps_and_scripts_are_read_into_typed_actions() {
    let config = parse(
        r#"{
            "apps": {
                "t3": {"classes": [" T3 Code "], "executables": ["T3 Code.exe"],
                       "input_keys": ["Ctrl", "SHIFT", "k"], "references": "t3-pull-request"},
                "term": {"executables": ["wt.exe"]}
            },
            "scripts": [
                {"phrase": "  Switch   To T3 ", "action": "focus_app", "destination": " t3 ",
                 "label": " T3 Code "},
                {"phrase": "project", "action": "open_url",
                 "destination": " https://github.com/NotPellew/Thalvi "}
            ]
        }"#,
    )
    .unwrap();
    let t3 = App {
        classes: vec!["T3 Code".to_owned()],
        executables: vec!["T3 Code.exe".to_owned()],
        shortcut: Some(Shortcut {
            modifiers: vec![Modifier::Ctrl, Modifier::Shift],
            key: "k".to_owned(),
        }),
        references: Some(References::T3PullRequest),
    };
    assert_eq!(
        config.scripts,
        [
            Script {
                phrase: "switch to t3".to_owned(),
                action: ScriptAction::FocusApp {
                    name: "t3".to_owned(),
                    app: t3
                },
                label: "T3 Code".to_owned(),
            },
            Script {
                phrase: "project".to_owned(),
                action: ScriptAction::OpenUrl(
                    WebUrl::parse("https://github.com/NotPellew/Thalvi").unwrap()
                ),
                label: "project".to_owned(),
            },
        ]
    );
    assert_eq!(parse("{}").unwrap().scripts, []);
    let saved = serde_json::to_string(&config).unwrap();
    assert_eq!(parse(&saved).unwrap().apps, config.apps);
}

#[test]
fn an_app_without_input_keys_has_no_shortcut_and_one_key_needs_no_modifier() {
    for (keys, expected) in [
        ("[]", None),
        (
            r#"["Return"]"#,
            Some(Shortcut {
                modifiers: Vec::new(),
                key: "Return".to_owned(),
            }),
        ),
    ] {
        let config = parse(&format!(
            r#"{{"apps": {{"a": {{"classes": ["a"], "input_keys": {keys}}}}},
                "scripts": [{{"phrase": "x", "action": "focus_app", "destination": "a"}}]}}"#
        ))
        .unwrap();
        assert_eq!(
            config.scripts[0].action,
            ScriptAction::FocusApp {
                name: "a".to_owned(),
                app: App {
                    classes: vec!["a".to_owned()],
                    executables: Vec::new(),
                    shortcut: expected,
                    references: None,
                },
            }
        );
    }
}

fn rejected_settings() -> Vec<(String, &'static str)> {
    const HISTORY_LIMIT: &str = "history limit must be a whole number of entries from 1 to 1000";
    let valid_endings = r#""paste": "paste", "write": "write", "send": "submit", "do it": "task",
        "scratch": "scratch", "cancel": "cancel""#;
    vec![
        (r#"{"discord": {}}"#.to_owned(), "unknown field `discord`"),
        (r#"{"server": "http://127.0.0.1:8080"}"#.to_owned(), "unknown field `server`"),
        (r#"{"server": "ws://127.0.0.1:8080/session"}"#.to_owned(), "unknown field `server`"),
        (r#"{"server": "ws://127.0.0.1:8080"}"#.to_owned(), "unknown field `server`"),
        (r#"{"hold_key": "F8"}"#.to_owned(), "unknown field `hold_key`"),
        (r#"{"write_key": "F10"}"#.to_owned(), "unknown field `write_key`"),
        (r#"{"stt": {"engine": "local", "model": "nemotron_160ms"}}"#.to_owned(), "unknown field `engine`"),
        (r#"{"stt": {"secondary": {"enabled": true, "url": "http://127.0.0.1:9/v1", "model": "m"}}}"#.to_owned(), "unknown field `secondary`"),
        (r#"{"stt": {"merge": true}}"#.to_owned(), "unknown field `merge`"),
        (r#"{"stt": {"entries": [{"kind": "thalvi_server", "id": "s", "name": "S", "active": true}]}}"#.to_owned(), "unknown variant `thalvi_server`"),
        (r#"{"stt": {"entries": [{"kind": "on_device", "id": "d", "name": "D", "active": true}, {"kind": "extra", "id": "x", "name": "X", "active": false}]}}"#.to_owned(), "unknown variant `extra`"),
        (r#"{"stt": {"entries": [{"kind": "on_device", "id": "d", "name": "D", "active": true}, {"kind": "second_pass", "id": "x", "name": "X", "active": false}]}}"#.to_owned(), "unknown variant `second_pass`"),
        (r#"{"stt": {"entries": [{"kind": "on_device", "id": "d", "name": "D", "active": true, "extra": true}]}}"#.to_owned(), "unknown field `extra`"),
        (r#"{"stt": {"entries": [{"kind": "on_device", "id": "d", "name": "D", "active": true, "final_pass": true}]}}"#.to_owned(), "unknown field `final_pass`"),
        (
            r#"{"stt": {"primary": {}}}"#.to_owned(),
            "unknown field `primary`",
        ),
        (
            r#"{"metrics": "m.jsonl"}"#.to_owned(),
            "unknown field `metrics`",
        ),
        (
            r#"{"record": ["audio"]}"#.to_owned(),
            "unknown field `record`",
        ),
        (
            r#"{"wake": {"capture_model": "x.onnx"}}"#.to_owned(),
            "unknown field `capture_model`",
        ),
        (
            r#"{"wake": {"capture": {"model": "hey_jarvis", "threshold": 0}}}"#.to_owned(),
            "A wake threshold must be above 0",
        ),
        (
            r#"{"wake": {"conversation": {"model": "hey_jarvis"}}}"#.to_owned(),
            "unknown field `conversation`",
        ),
        (r#"{"cues": {"wake": 1}}"#.to_owned(), "invalid type"),
        (r#"{"cues": {"wake": null}}"#.to_owned(), "invalid type"),
        (
            r#"{"cues": {"chime": true}}"#.to_owned(),
            "unknown field `chime`",
        ),
        (
            r#"{"endings": {"enter": "submit"}}"#.to_owned(),
            "Configure paste, write, submit, task, scratch, and cancel",
        ),
        (
            format!(r#"{{"endings": {{{valid_endings}, "Do  It": "task"}}}}"#),
            "Ending phrases must be distinct",
        ),
        (
            format!(r#"{{"endings": {{{valid_endings}, " ": "task"}}}}"#),
            "must not be empty",
        ),
        (
            format!(r#"{{"endings": {{{valid_endings}, "x": "enter"}}}}"#),
            "unknown variant `enter`",
        ),
        (r#"{"stt": {"model": "nemotron_160ms"}}"#.to_owned(), "unknown field `model`"),
        (r#"{"stt": {"engine": "local", "model": "whisper"}}"#.to_owned(), "unknown field `engine`"),
        (r#"{"stt": {"engine": "cloud"}}"#.to_owned(), "unknown field `engine`"),
        (r#"{"history": {"limit": 0}}"#.to_owned(), HISTORY_LIMIT),
        (r#"{"history": {"limit": 1001}}"#.to_owned(), HISTORY_LIMIT),
        (r#"{"history": {"limit": -1}}"#.to_owned(), "invalid value"),
        (r#"{"history": {"enabled": "yes"}}"#.to_owned(), "boolean"),
        (
            r#"{"history": {"audio": true}}"#.to_owned(),
            "unknown field `audio`",
        ),
        (
            r#"{"themes": {"version": 1}}"#.to_owned(),
            "unknown field `themes`",
        ),
    ]
}

fn rejected_apps() -> Vec<(String, &'static str)> {
    vec![
        (
            r#"{"apps": {"t3": {"classes": ["a"], "keys": []}}}"#.to_owned(),
            "unknown field `keys`",
        ),
        (
            r#"{"apps": {"t3": {}}}"#.to_owned(),
            "apps.t3 needs window classes or executables.",
        ),
        (
            r#"{"apps": {"t3": {"classes": ["a"], "references": "gitlab"}}}"#.to_owned(),
            "unknown variant `gitlab`, expected `t3-pull-request`",
        ),
        (
            r#"{"apps": {"t3": {"classes": [" "]}}}"#.to_owned(),
            "apps.t3 window class must be nonempty text.",
        ),
        (
            r#"{"apps": {"t3": {"executables": [""]}}}"#.to_owned(),
            "apps.t3 executable must be nonempty text.",
        ),
        (
            r#"{"apps": {"t3": {"classes": ["a"], "input_keys": ["ctrl", " "]}}}"#.to_owned(),
            "apps.t3 key must be nonempty text.",
        ),
        (
            r#"{"apps": {"t3": {"classes": ["a"], "input_keys": ["meta", "l"]}}}"#.to_owned(),
            "Input keys must be modifiers followed by one named key.",
        ),
        (
            r#"{"apps": {"t3": {"classes": ["a"], "input_keys": ["ctrl", "k l"]}}}"#.to_owned(),
            "Input keys must be modifiers followed by one named key.",
        ),
        (
            r#"{"apps": {"t3": {"classes": ["a"], "input_keys": ["ctrl", "-"]}}}"#.to_owned(),
            "Input keys must be modifiers followed by one named key.",
        ),
    ]
}

fn rejected_scripts() -> Vec<(String, &'static str)> {
    vec![
        (
            script(r#""phrase": "x", "action": "open_url", "destination": "ftp://x.com""#),
            "A script URL must be an http or https address",
        ),
        (
            script(
                r#""phrase": "x", "action": "open_url", "destination": "https://u:p@x.com""#,
            ),
            "A script URL must be an http or https address",
        ),
        (
            script(r#""phrase": "x", "action": "focus_app", "destination": "nope""#),
            "The script \"x\" still uses nope. Remove that script or point it at another app first.",
        ),
        (
            script(
                r#""phrase": "open discord", "action": "focus_app", "destination": "discord", "label": "Discord Desktop""#,
            ),
            "The script \"Discord Desktop\" still uses discord. Remove that script or point it at another app first.",
        ),
        (
            r#"{"apps": {"t3": {"classes": ["a"]}}, "scripts": [
                {"phrase": "open discord", "action": "focus_app", "destination": "discord", "label": "Discord Desktop"},
                {"phrase": "open discord again", "action": "focus_app", "destination": "discord", "label": "Open Discord"}
            ]}"#
                .to_owned(),
            "The scripts \"Discord Desktop\" and \"Open Discord\" still use discord. Remove those scripts or point them at another app first.",
        ),
        (
            script(
                r#""phrase": "open work chat", "action": "focus_app", "destination": "work  chat", "label": "Work  Chat""#,
            ),
            "The script \"Work  Chat\" still uses work  chat. Remove that script or point it at another app first.",
        ),
        (
            script(r#""phrase": "x", "action": "run", "destination": "x""#),
            "unknown variant `run`",
        ),
        (
            script(
                r#""phrase": "x", "action": "discord_message", "destination": "https://discord.com/channels/1/2""#,
            ),
            "unknown variant `discord_message`",
        ),
        (
            script(r#""phrase": " ", "action": "open_url", "destination": "https://x.com""#),
            "script phrase must be nonempty text.",
        ),
        (
            script(
                r#""phrase": "x", "action": "open_url", "destination": "https://x.com", "label": " ""#,
            ),
            "script label must be nonempty text.",
        ),
        (
            script(
                r#""phrase": "x", "action": "open_url", "destination": "https://x.com", "color": 1"#,
            ),
            "unknown field `color`",
        ),
        (
            script(r#""phrase": "x", "action": "open_url""#),
            "missing field `destination`",
        ),
        (
            r#"{"scripts": [
                {"phrase": "Open  Site", "action": "open_url", "destination": "https://x.com"},
                {"phrase": "open site", "action": "open_url", "destination": "https://y.com"}
            ]}"#
            .to_owned(),
            "Script phrases must be distinct.",
        ),
    ]
}

#[test]
fn invalid_settings_are_rejected_in_plain_words() {
    for (json, expected) in rejected_settings()
        .into_iter()
        .chain(rejected_apps())
        .chain(rejected_scripts())
    {
        let error = parse(&json).unwrap_err();
        assert!(matches!(error, ConfigError::Invalid(_)), "{json}");
        assert!(error.to_string().contains(expected), "{json}: {error}");
    }
}

#[test]
fn recordings_are_off_unless_the_file_turns_them_on_and_name_only_known_kinds() {
    for (json, expected) in [
        ("{}", Ok((false, false, false))),
        (r#"{"recordings": {}}"#, Ok((false, false, false))),
        (
            r#"{"recordings": {"text": true}}"#,
            Ok((false, true, false)),
        ),
        (
            r#"{"recordings": {"metrics": true, "text": true, "audio": true}}"#,
            Ok((true, true, true)),
        ),
        (r#"{"recordings": {"speech": true}}"#, Err("speech")),
        (r#"{"recordings": {"audio": "yes"}}"#, Err("boolean")),
    ] {
        let result = parse(json).map(|config| {
            (
                config.recordings.metrics,
                config.recordings.text,
                config.recordings.audio,
            )
        });
        match (result, expected) {
            (Ok(kinds), Ok(expected)) => assert_eq!(kinds, expected, "{json}"),
            (Err(error), Err(expected)) => {
                assert!(error.to_string().contains(expected), "{json}: {error}");
            }
            (other, expected) => panic!("{json}: {other:?} vs {expected:?}"),
        }
    }
}

#[test]
fn history_is_on_with_200_entries_unless_the_file_says_otherwise() {
    for (json, expected) in [
        ("{}", (true, 200)),
        (r#"{"history": {}}"#, (true, 200)),
        (r#"{"history": {"enabled": false}}"#, (false, 200)),
        (r#"{"history": {"limit": 1}}"#, (true, 1)),
        (
            r#"{"history": {"enabled": false, "limit": 1000}}"#,
            (false, 1000),
        ),
    ] {
        let config = parse(json).unwrap();
        assert_eq!(
            (config.history.enabled(), config.history.limit()),
            expected,
            "{json}"
        );
        let written = serde_json::to_string(&config).unwrap();
        assert!(
            written.contains(&format!(
                r#""history":{{"enabled":{},"limit":{}}}"#,
                expected.0, expected.1
            )),
            "{written}"
        );
    }
}

#[test]
fn the_config_serializes_to_the_file_form_it_was_read_from() {
    let full = r#"{
        "stt": {"entries": [{"kind": "on_device", "id": "d", "name": "Device",
                             "active": true, "model": "/models/speech"}]},
        "wake": {"capture": {"model": "/models/me.onnx", "threshold": 0.7}},
        "cues": {"wake": false, "error": false},
        "ending_pause": {"paste": 1, "submit": 3, "task": 2.5},
        "capture_limits": {"idle": 90, "max": 120},
        "endings": {"Send It": "submit", "paste": "paste", "write it": "write", "do it": "task",
                    "scratch": "scratch", "cancel": "cancel"},
        "apps": {"editor": {"classes": ["Code"], "executables": ["Code.exe"],
                            "input_keys": ["ctrl", "Shift", "p"]},
                 "term": {"classes": ["kitty"]}},
        "scripts": [
            {"phrase": "open site", "action": "open_url", "destination": "https://y.com/a"},
            {"phrase": "switch to editor", "action": "focus_app", "destination": "editor",
             "label": "the editor"}
        ],
        "overlay": {"show": false, "draft": true},
        "microphone": " USB Mic ",
        "look": "gunmetal",
        "update_channel": "development",
        "recordings": {"metrics": true, "text": false, "audio": true},
        "history": {"enabled": false, "limit": 50},
        "start_at_login": true,
        "show_in_menu": true,
        "writing": {"url": "http://127.0.0.1:9/v1", "model": "m", "api_key": "k"}
    }"#;
    for json in ["{}", full] {
        let config = parse(json).unwrap();
        let written = serde_json::to_string(&config).unwrap();
        assert_eq!(parse(&written).unwrap(), config, "{written}");
    }
}

#[test]
fn overlay_and_microphone_default_and_are_validated() {
    let config = parse("{}").unwrap();
    assert_eq!(
        config.overlay,
        OverlayConfig {
            show: true,
            draft: true
        }
    );
    assert_eq!(config.microphone, None);

    let config = parse(r#"{"overlay": {"draft": false}, "microphone": " USB Mic "}"#).unwrap();
    assert_eq!(
        config.overlay,
        OverlayConfig {
            show: true,
            draft: false
        }
    );
    assert_eq!(config.microphone.as_deref(), Some("USB Mic"));

    for (json, expected) in [
        (
            r#"{"microphone": "  "}"#,
            "microphone must be nonempty text.",
        ),
        (r#"{"overlay": {"show": "yes"}}"#, "invalid type"),
        (r#"{"overlay": {"size": 3}}"#, "unknown field `size`"),
    ] {
        let error = parse(json).unwrap_err();
        assert!(error.to_string().contains(expected), "{json}: {error}");
    }
}

#[test]
fn look_defaults_to_plain_rejects_unknown_names_and_round_trips_byte_for_byte() {
    assert_eq!(parse("{}").unwrap().look.name(), "plain");
    for name in ["plain", "neon", "holo", "gunmetal"] {
        let config = parse(&format!(r#"{{"look": "{name}"}}"#)).unwrap();
        assert_eq!(config.look.name(), name);
    }
    for json in [r#"{"look": "classic"}"#, r#"{"look": "Holo"}"#] {
        let error = parse(json).unwrap_err().to_string();
        assert!(
            error.contains("look must be plain, gunmetal, holo or neon."),
            "{json}: {error}"
        );
    }
    for original in ["{\n  \"look\": \"holo\"\n}", "{\n  \"look\": \"plain\"\n}"] {
        let config = parse(original).unwrap();
        let written = serde_json::to_string_pretty(&config).unwrap();
        assert!(
            !written.contains("\"themes\""),
            "a save adds no themes: {written}"
        );
        let again = parse(&written).unwrap();
        assert_eq!(serde_json::to_string_pretty(&again).unwrap(), written);
    }
}

#[test]
fn the_color_scheme_defaults_to_system_and_round_trips() {
    assert_eq!(parse("{}").unwrap().color_scheme, ColorScheme::System);
    for (scheme, value) in [
        (ColorScheme::System, "system"),
        (ColorScheme::Light, "light"),
        (ColorScheme::Dark, "dark"),
    ] {
        let config = parse(&format!(r#"{{"color_scheme": "{value}"}}"#)).unwrap();
        assert_eq!(config.color_scheme, scheme);
        let written = serde_json::to_string(&config).unwrap();
        assert_eq!(parse(&written).unwrap().color_scheme, scheme);
    }
    assert!(parse(r#"{"color_scheme": "automatic"}"#).is_err());
}

#[test]
fn the_update_channel_defaults_to_stable_and_rejects_unknown_names() {
    assert_eq!(parse("{}").unwrap().update_channel, UpdateChannel::Stable);
    for (name, channel) in [
        ("stable", UpdateChannel::Stable),
        ("development", UpdateChannel::Development),
    ] {
        let config = parse(&format!(r#"{{"update_channel": "{name}"}}"#)).unwrap();
        assert_eq!(config.update_channel, channel);
        assert_eq!(channel.name(), name, "the name the metrics use");
    }
    for json in [
        r#"{"update_channel": "nightly"}"#,
        r#"{"update_channel": "Stable"}"#,
    ] {
        let error = parse(json).unwrap_err().to_string();
        assert!(
            error.contains("update_channel must be stable or development."),
            "{json}: {error}"
        );
    }
}

fn assert_loading_and_file_errors(dir: &Path, path: &Path) {
    std::fs::write(path, r#"{"ending_pause": {"task": 2}}"#).unwrap();

    let loaded = DesktopConfig::load(path).unwrap().config;
    let missing = DesktopConfig::load(&dir.join("missing.json")).unwrap_err();
    let broken_path = dir.join("broken.json");
    std::fs::write(&broken_path, "{1: 2}").unwrap();
    let broken = DesktopConfig::load(&broken_path).unwrap_err();

    assert_eq!(
        loaded.ending_pause.get(CaptureRoute::Task),
        Duration::from_secs(2)
    );
    assert!(matches!(missing, ConfigError::Read { .. }));
    assert!(missing.to_string().contains("missing.json"));
    assert_eq!(
        broken.to_string(),
        format!(
            "The desktop config at {} is not valid: key must be a string at line 1 column 2. \
             Fix or remove the file, then start Thalvi again.",
            broken_path.display()
        )
    );
}

#[test]
fn load_reads_a_file_and_names_one_it_cannot_read_or_understand() {
    let dir = std::env::temp_dir().join(format!("thalvi-config-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    assert_loading_and_file_errors(&dir, &path);

    let defaults = DesktopConfig::from_json_str(
        r#"{"microphone": "USB Mic", "look": "neon", "start_at_login": true}"#,
    )
    .unwrap();
    for (case, bad, key, reasons) in [
        (
            "a wrong type",
            r#""ending_pause": "later""#,
            "ending_pause",
            &["ending_pause: invalid type"][..],
        ),
        (
            "an out-of-range number",
            r#""history": {"limit": 0}"#,
            "history",
            &["history: The history limit"][..],
        ),
        (
            "an unknown choice",
            r#""update_channel": "nightly""#,
            "update_channel",
            &["update_channel: update_channel must be"][..],
        ),
        (
            // High risk: #988 — an unknown key is dropped quietly, not named as ignored.
            "an unknown top-level key",
            r#""colour": "blue""#,
            "colour",
            &[][..],
        ),
        (
            "a repeated unknown top-level key",
            r#""colour": "blue", "colour": "red""#,
            "colour",
            &[][..],
        ),
        (
            "a duplicated key in a setting",
            r#""ending_pause": {"paste": 9, "paste": 2}"#,
            "ending_pause",
            &["ending_pause: duplicate field"][..],
        ),
        (
            "a duplicated key deeper in a setting",
            r#""apps": {"editor": {"classes": ["Code"], "classes": ["Other"]}}"#,
            "apps",
            &["apps: duplicate field"][..],
        ),
        (
            "a duplicated top-level key",
            r#""ending_pause": {"paste": 9}, "ending_pause": {"paste": 2}"#,
            "ending_pause",
            &["ending_pause: duplicate field"][..],
        ),
        (
            "a script naming a defaulted app",
            r#""apps": {"t3": {}}, "scripts": [{"phrase": "open docs", "action": "focus_app", "destination": "t3"}]"#,
            "apps",
            &[
                "apps: apps.t3",
                "scripts: The script \"open docs\" still uses t3. Remove that script or point it at another app first.",
            ][..],
        ),
    ] {
        let json = format!(
            "{{\"microphone\": \"USB Mic\", \"look\": \"neon\", \"start_at_login\": true, {bad}}}"
        );
        std::fs::write(&path, &json).unwrap();
        let LoadedConfig {
            config,
            unreadable: ignored,
            unknown,
        } = DesktopConfig::load(&path)
            .unwrap_or_else(|error| panic!("{case} should start: {error}"));
        assert_eq!(config, defaults, "{case}: only {key} should be defaulted");
        assert_eq!(ignored.len(), reasons.len(), "{case}: {ignored:?}");
        let expected_unknown = match key {
            "colour" => &["colour"][..],
            _ => &[][..],
        };
        assert_eq!(unknown, expected_unknown, "{case}");
        for (reason, expected) in ignored.iter().zip(reasons) {
            assert!(reason.to_string().contains(expected), "{case}: {reason}");
        }
    }
    std::fs::write(&path, "[]").unwrap();
    assert!(
        DesktopConfig::load(&path).is_err(),
        "a file that is not an object stays an error"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_key_this_desktop_cannot_bind_falls_back_to_the_default_rows() {
    let path = Path::new("desktop.json");
    let refuses_other = |keys: &[KeyBind]| {
        (keys == default_keys(&HYPRLAND()))
            .then_some(())
            .ok_or_else(|| {
                HostError::Unsupported("Hyprland binds only F1 to F12 alone.".to_owned())
            })
    };
    let json = r#"{"keys": [{"action": "dictate", "mode": "hold", "key": "Alt+KeyA"}], "microphone": "USB Mic"}"#;
    let LoadedConfig {
        config,
        unreadable: ignored,
        ..
    } = load_with(path, json, &HYPRLAND(), refuses_other)
        .unwrap_or_else(|error| panic!("unbindable keys should start: {error}"));
    assert_eq!(config.keys, default_keys(&HYPRLAND()));
    assert_eq!(config.microphone.as_deref(), Some("USB Mic"));
    assert_eq!(ignored.len(), 1, "{ignored:?}");
    assert_eq!(ignored[0].key, "keys");
    assert!(
        ignored[0].reason.contains("F1 to F12"),
        "{}",
        ignored[0].reason
    );

    // The default rows restored after the fallback can conflict with the Control key; the
    // dictation keys win, so the Control key setting is set aside and the app starts.
    let json = r#"{"keys": [{"action": "dictate", "mode": "hold", "key": "Alt+KeyA"}], "control_key": "F9", "desktop_control": true}"#;
    let LoadedConfig {
        config,
        unreadable: ignored,
        ..
    } = load_with(path, json, &HYPRLAND(), refuses_other).unwrap_or_else(|error| {
        panic!("unbindable keys with a Control key conflict should start: {error}")
    });
    assert_eq!(config.keys, default_keys(&HYPRLAND()));
    assert!(config.desktop_control);
    assert_eq!(config.control_key, KeyName::f11());
    assert_eq!(ignored.len(), 2, "{ignored:?}");
    // serde_json::Map sorts keys alphabetically, so control_key (position 0) precedes keys.
    assert_eq!(ignored[0].key, "control_key");
    assert_eq!(ignored[1].key, "keys");
    assert!(
        ignored[0].reason.contains("F9 is already assigned"),
        "{}",
        ignored[0].reason
    );

    let refuses_all =
        |_: &[KeyBind]| Err(HostError::Unsupported("no keys can be bound.".to_owned()));
    assert!(matches!(
        load_with(path, "{}", &HYPRLAND(), refuses_all),
        Err(ConfigError::UnbindableKeys { .. })
    ));
}
