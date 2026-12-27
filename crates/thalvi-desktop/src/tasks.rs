//! Scripted task decisions and their execution through the desktop host.

use crate::config::{Script, ScriptAction};
use crate::host::{App, Host, HostError, WebUrl};
use crate::report::UserError;

/// What the task ending asked for, as a typed action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Task {
    OpenUrl { url: WebUrl, label: String },
    FocusApp { app: App, label: String },
}

/// Why no task was chosen. `Display` is the plain notice for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("That task isn't configured yet.")]
pub struct NotConfigured;

impl UserError for NotConfigured {
    fn headline(&self) -> String {
        "That task isn't configured yet".to_owned()
    }
}

/// Chooses the task `text` asks for: a configured phrase, else `open <host>`.
///
/// # Errors
/// [`NotConfigured`] when the text matches no script and is not a valid `open` request.
pub fn decide(text: &str, scripts: &[Script]) -> Result<Task, NotConfigured> {
    let spoken = normalize(text);
    if let Some(script) = scripts
        .iter()
        .find(|script| normalize(&script.phrase) == spoken)
    {
        let label = script.label.clone();
        return Ok(match &script.action {
            ScriptAction::OpenUrl(url) => Task::OpenUrl {
                url: url.clone(),
                label,
            },
            ScriptAction::FocusApp { app, .. } => Task::FocusApp {
                app: app.clone(),
                label,
            },
        });
    }
    spoken_url(text).ok_or(NotConfigured)
}

/// Runs `task` on the desktop and returns the notice to show.
///
/// # Errors
/// Why the host could not do it.
pub fn execute(task: &Task, host: &impl Host) -> Result<String, HostError> {
    match task {
        Task::OpenUrl { url, label } => {
            host.open_url(url)?;
            Ok(format!("Asked the browser to open {label}."))
        }
        Task::FocusApp { app, label } => {
            host.focus_app(app)?;
            Ok(format!("Focused {label}."))
        }
    }
}

pub(crate) fn validate_phrase(phrase: &str, scripts: &[Script]) -> Result<(), String> {
    let spoken = normalize(phrase);
    if spoken.is_empty() {
        return Err("A script phrase needs more than punctuation.".to_owned());
    }
    if scripts
        .iter()
        .any(|known| normalize(&known.phrase) == spoken)
    {
        return Err("Script phrases must be distinct.".to_owned());
    }
    Ok(())
}

/// Lowercase, whitespace collapsed, without sentence punctuation around it.
fn normalize(text: &str) -> String {
    text.to_lowercase()
        .trim_matches([' ', '.', ',', '!', '?', '\t', '\r', '\n'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `open <host>` with a plain web address: letters, digits and hyphens in dotted labels, the
/// dots written either as `.` or as the spoken word "dot".
fn spoken_url(text: &str) -> Option<Task> {
    let text = text.trim();
    let rest = text
        .get(4..)
        .filter(|_| text[..4].eq_ignore_ascii_case("open"))?;
    let value = rest.trim_start();
    if value.len() == rest.len() {
        return None;
    }
    // Recognizers end the sentence before "do that" with punctuation no host ends with.
    let value = value.trim_end_matches(['.', ',', '!', '?']);
    if value.is_empty() {
        return None;
    }
    let words: Vec<&str> = value.split_whitespace().collect();
    let is_dot = |word: &&str| word.eq_ignore_ascii_case("dot");
    let value = match words.iter().rposition(is_dot) {
        None => value.to_owned(),
        // A recognizer writes the host as words, "Google dot com"; its case carries no intent.
        Some(last) if last + 2 == words.len() => words
            .iter()
            .map(|word| if is_dot(word) { "." } else { word })
            .collect::<String>()
            .to_ascii_lowercase(),
        Some(_) => return None,
    };
    let candidate = if value.contains("://") {
        value.clone()
    } else {
        format!("https://{value}")
    };
    if candidate
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        || has_bad_percent(&candidate)
    {
        return None;
    }
    let authority = candidate
        .split_once("://")?
        .1
        .split(['/', '?', '#'])
        .next()?;
    let parsed = reqwest::Url::parse(&candidate).ok()?;
    let host = parsed.host_str()?;
    let plain_host = authority.is_ascii()
        && !authority.contains('%')
        && authority.contains('.')
        && host.contains('.')
        && host.split('.').all(|label| {
            let bytes = label.as_bytes();
            bytes.first().is_some_and(u8::is_ascii_alphanumeric)
                && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        });
    if !plain_host
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port() == Some(0)
    {
        return None;
    }
    Some(Task::OpenUrl {
        url: WebUrl::parse(&candidate).ok()?,
        label: value,
    })
}

fn has_bad_percent(candidate: &str) -> bool {
    let bytes = candidate.as_bytes();
    bytes.iter().enumerate().any(|(index, byte)| {
        *byte == b'%'
            && !bytes
                .get(index + 1..index + 3)
                .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DesktopConfig;

    fn config() -> DesktopConfig {
        DesktopConfig::from_json_str(
            r#"{
                "apps": {"editor": {"classes": ["Code"], "input_keys": ["ctrl", "l"]}},
                "scripts": [
                    {"phrase": "Open  the project page", "action": "open_url",
                     "destination": "https://github.com/NotPellew/Thalvi", "label": "the project page"},
                    {"phrase": "switch to editor", "action": "focus_app", "destination": "editor"}
                ]
            }"#,
        )
        .unwrap()
    }

    fn open(url: &str, label: &str) -> Task {
        Task::OpenUrl {
            url: WebUrl::parse(url).unwrap(),
            label: label.to_owned(),
        }
    }

    #[test]
    fn configured_phrases_match_ignoring_case_spacing_and_sentence_punctuation() {
        for saved in [
            "open the project page",
            "Open  the PROJECT   page",
            "  Open the project page. ",
            "Open the project page?!",
            "Open the project page,",
        ] {
            let config = DesktopConfig::from_json_str(&serde_json::json!({
                "apps": {"editor": {"classes": ["Code"], "input_keys": ["ctrl", "l"]}},
                "scripts": [
                    {"phrase": saved, "action": "open_url",
                     "destination": "https://github.com/NotPellew/Thalvi", "label": "the project page"},
                    {"phrase": "Switch  to Editor?", "action": "focus_app", "destination": "editor"}
                ]
            }).to_string()).unwrap();
            for spoken in [
                "open the project page",
                "  Open the PROJECT   page. ",
                "open the project page?!",
                "open the project page,",
                ", open the project page",
            ] {
                assert_eq!(
                    decide(spoken, &config.scripts),
                    Ok(open(
                        "https://github.com/NotPellew/Thalvi",
                        "the project page"
                    )),
                    "{saved:?} <- {spoken:?}"
                );
            }
            let focus = decide("Switch to Editor.", &config.scripts).unwrap();
            let Task::FocusApp { app, label } = focus else {
                panic!("expected a focus task");
            };
            assert_eq!(
                (app.classes, label.as_str()),
                (vec!["Code".to_owned()], "Switch  to Editor?")
            );
        }
    }

    #[test]
    fn spoken_open_requests_follow_the_url_rule() {
        let config = config();
        for (spoken, expected) in [
            (
                "open google.com",
                Some(("https://google.com/", "google.com")),
            ),
            (
                "OPEN https://Example.com/Case?q=Value",
                Some((
                    "https://example.com/Case?q=Value",
                    "https://Example.com/Case?q=Value",
                )),
            ),
            (
                "open http://127.0.0.1:8080/x",
                Some(("http://127.0.0.1:8080/x", "http://127.0.0.1:8080/x")),
            ),
            (
                "open sub-domain.example.co.uk/a%20b",
                Some((
                    "https://sub-domain.example.co.uk/a%20b",
                    "sub-domain.example.co.uk/a%20b",
                )),
            ),
            ("open javascript:alert(1)", None),
            ("open https://user@example.com", None),
            ("open https://user:pw@example.com", None),
            ("open example.com extra", None),
            ("open example.com;$(bad)", None),
            ("open https://example.com:bad", None),
            ("open https://example.com:0", None),
            ("open https://example.com/%zz", None),
            ("open https://example.com/%4", None),
            ("open https://example.com\\evil", None),
            ("open https://ex%41mple.com", None),
            ("open https://exämple.com", None),
            ("open ftp://example.com", None),
            ("open localhost", None),
            ("open 2130706433", None),
            ("open 0x7f000001", None),
            (
                "Open google.com.",
                Some(("https://google.com/", "google.com")),
            ),
            (
                "open example.com/a?",
                Some(("https://example.com/a", "example.com/a")),
            ),
            ("open .", None),
            ("open -example.com", None),
            ("open exa..mple.com", None),
            ("open [::1]", None),
            ("open", None),
            ("opengoogle.com", None),
            ("opens example.com", None),
            ("open\u{7f}example.com", None),
            (
                "Open Google dot com.",
                Some(("https://google.com/", "google.com")),
            ),
            (
                "open stack overflow DOT com",
                Some(("https://stackoverflow.com/", "stackoverflow.com")),
            ),
            (
                "open Google Dot co dot uk",
                Some(("https://google.co.uk/", "google.co.uk")),
            ),
            ("open example dot com extra", None),
            ("open dot com", None),
            ("open Google dot", None),
            ("open dot", None),
            ("open Google slash maps", None),
            ("open my site", None),
        ] {
            let expected = expected.map(|(url, label)| open(url, label));
            assert_eq!(decide(spoken, &config.scripts).ok(), expected, "{spoken:?}");
        }
    }
}
