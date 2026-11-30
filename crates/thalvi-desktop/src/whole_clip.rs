//! Filters text whole-clip recognizers invent from silence or from their word-list prompt.

use serde_json::json;

use crate::capture::has_words;
use crate::metrics::{Event, Metrics};
use crate::phrases::WordList;

/// Subtitle credits whole-clip models say at the end of silence.
const CREDITS: [&str; 8] = [
    "Thank you for watching",
    "Thanks for watching",
    "Subtitles by the Amara.org community",
    "Please subscribe",
    "Untertitel im Auftrag des ZDF",
    "Untertitelung des ZDF",
    "Vielen Dank fürs Zuschauen",
    "Untertitel der Amara.org-Community",
];

/// A rule that changed or dropped a whole-clip result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drop {
    /// The result repeated the word list.
    PromptEcho,
    /// A subtitle credit was removed from the end of the result.
    Credit,
}

impl Drop {
    /// The rule's name in metrics, never the result's text.
    fn name(self) -> &'static str {
        match self {
            Self::PromptEcho => "prompt_echo",
            Self::Credit => "credit",
        }
    }
}

/// What is left of a whole-clip result, and the rule that changed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cleaned {
    pub text: String,
    pub dropped: Option<Drop>,
}

/// Drops a prompt echo or a trailing credit from a whole-clip result.
#[must_use]
pub fn clean(text: &str, words: &WordList) -> Cleaned {
    if is_echo(text, words) {
        return Cleaned {
            text: String::new(),
            dropped: Some(Drop::PromptEcho),
        };
    }
    if let Some(start) = trailing_credit(text) {
        let kept = text[..start].trim();
        let dropped = Some(Drop::Credit);
        return Cleaned {
            text: if has_words(kept) {
                kept.to_owned()
            } else {
                String::new()
            },
            dropped,
        };
    }
    Cleaned {
        text: text.to_owned(),
        dropped: None,
    }
}

/// Whether the whole result is some of the word list's entries, once case, punctuation, accents
/// and separators are folded. One entry is not enough: it could be a word the user said.
fn is_echo(text: &str, words: &WordList) -> bool {
    if words.phrases().len() < 2 {
        return false;
    }
    let folded = fold(text);
    if folded.is_empty() {
        return false;
    }
    let entries: Vec<String> = words
        .phrases()
        .iter()
        .map(|word| fold(word))
        .filter(|word| !word.is_empty())
        .collect();
    let mut reached = vec![false; folded.len() + 1];
    reached[0] = true;
    for at in 0..folded.len() {
        if !reached[at] {
            continue;
        }
        for entry in &entries {
            if folded[at..].starts_with(entry) {
                reached[at + entry.len()] = true;
            }
        }
    }
    reached[folded.len()]
}

/// Where a known credit starts at the end of `text`, or `None` when it does not end one.
fn trailing_credit(text: &str) -> Option<usize> {
    for credit in CREDITS {
        let target = fold(credit);
        let mut folded = String::new();
        for (byte, ch) in text.char_indices().rev() {
            if let Some(folded_ch) = fold_char(ch) {
                folded.insert(0, folded_ch);
            }
            if folded.len() >= target.len() {
                if folded.len() == target.len()
                    && folded == target
                    && text[..byte]
                        .chars()
                        .next_back()
                        .is_none_or(|before| !before.is_alphanumeric())
                {
                    return Some(byte);
                }
                break;
            }
        }
    }
    None
}

fn fold(text: &str) -> String {
    text.chars().filter_map(fold_char).collect()
}

/// One lowercase letter or digit for comparisons, without accents or separators.
fn fold_char(c: char) -> Option<char> {
    let lower = c.to_lowercase().next()?;
    Some(match lower {
        '\u{0300}'..='\u{036f}' => return None,
        'à'..='å' | 'ą' | 'ă' | 'ā' => 'a',
        'ç' | 'ć' | 'č' | 'ĉ' | 'ċ' => 'c',
        'ď' | 'đ' => 'd',
        'è'..='ë' | 'ę' | 'ė' | 'ĕ' | 'ē' => 'e',
        'ì'..='ï' | 'į' | 'ĩ' | 'ī' => 'i',
        'ñ' | 'ń' | 'ň' | 'ņ' => 'n',
        'ò'..='ö' | 'ø' | 'ő' | 'ō' | 'ŏ' => 'o',
        'ŕ' | 'ř' => 'r',
        'ś' | 'š' | 'ş' | 'ș' => 's',
        'ť' | 'ț' | 'ţ' => 't',
        'ù'..='ü' | 'ű' | 'ů' | 'ū' | 'ŭ' => 'u',
        'ý' | 'ÿ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        lower if lower.is_alphanumeric() => lower,
        _ => return None,
    })
}

/// Records a rule that dropped or changed a result, without the text.
pub fn record(metrics: &Metrics, dropped: Drop, engine: &'static str) {
    metrics.metric(
        Event::RecognitionSkipped,
        dropped.name(),
        None,
        json!({"engine": engine}),
    );
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::metrics::{RecordKinds, Recorder};

    fn list(words: &[&str]) -> WordList {
        WordList::new(words.iter().map(ToString::to_string).collect()).unwrap()
    }

    #[test]
    fn whole_clip_inventions_are_dropped_without_touching_real_dictation() {
        // (case, word list, recognized text, kept text, rule)
        type Case = (
            &'static str,
            Vec<&'static str>,
            String,
            String,
            Option<Drop>,
        );
        let credits = [
            "Thank you for watching",
            "Thanks for watching",
            "Subtitles by the Amara.org community",
            "Please subscribe",
            "Untertitel im Auftrag des ZDF",
            "Untertitelung des ZDF",
            "Vielen Dank fürs Zuschauen",
            "Untertitel der Amara.org-Community",
        ];
        let mut cases: Vec<Case> = vec![
            (
                "one list entry is not an echo",
                vec!["Thalvi"],
                "Thalvi.".into(),
                "Thalvi.".into(),
                None,
            ),
            (
                "two entries echoed whole",
                vec!["Cybrex2", "Thalvi"],
                "Cybrex2, Thalvi".into(),
                String::new(),
                Some(Drop::PromptEcho),
            ),
            (
                "two entries echoed in part",
                vec!["Cybrex2", "Thalvi"],
                "Thalvi!".into(),
                String::new(),
                Some(Drop::PromptEcho),
            ),
            (
                "a multiword entry echoed with case and punctuation",
                vec!["New York Stock Exchange", "Thalvi"],
                "NEW YORK STOCK EXCHANGE!".into(),
                String::new(),
                Some(Drop::PromptEcho),
            ),
            (
                "a credit followed by speech",
                vec![],
                "Thanks for watching and goodbye".into(),
                "Thanks for watching and goodbye".into(),
                None,
            ),
            (
                "a dictation merely contains a list word",
                vec!["Cybrex2", "Thalvi"],
                "email Thalvi today".into(),
                "email Thalvi today".into(),
                None,
            ),
            (
                "accents and case fold",
                vec![],
                "VIELEN DANK FURS ZUSCHAUEN!".into(),
                String::new(),
                Some(Drop::Credit),
            ),
        ];
        for credit in credits {
            cases.push((
                "a credit alone",
                vec![],
                credit.into(),
                String::new(),
                Some(Drop::Credit),
            ));
            cases.push((
                "a credit at the end",
                vec![],
                format!("hello world {credit}!"),
                "hello world".into(),
                Some(Drop::Credit),
            ));
        }
        for (case, words, text, expected, dropped) in cases {
            let got = clean(&text, &list(&words));
            assert_eq!(got.text, expected, "{case}: {text:?}");
            assert_eq!(got.dropped, dropped, "{case}: {text:?}");
        }
    }

    #[tokio::test]
    async fn a_drop_records_its_rule_and_never_the_text() {
        let dir = std::env::temp_dir().join(format!("whole-clip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let recorder = Recorder::in_dir(
            RecordKinds {
                metrics: true,
                text: false,
                audio: false,
            },
            &dir,
        )
        .unwrap();
        record(&recorder.metrics(), Drop::PromptEcho, "whisper_helper");
        recorder.finish().await;
        let line = fs::read_to_string(dir.join("metrics.jsonl")).unwrap();
        assert!(line.contains("\"outcome\":\"prompt_echo\""), "{line}");
        assert!(!line.contains("Cybrex2"), "{line}");
        let _ = fs::remove_dir_all(&dir);
    }
}
