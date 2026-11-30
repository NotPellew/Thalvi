//! Filters text whole-clip recognizers invent from silence or from their word-list prompt.

use serde_json::json;

use crate::metrics::{Event, Metrics};
use crate::phrases::WordList;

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

#[must_use]
pub fn clean(text: &str, words: &WordList) -> Cleaned {
    let _ = words;
    Cleaned {
        text: text.to_owned(),
        dropped: None,
    }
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
        type Case = (&'static str, Vec<&'static str>, String, String, Option<Drop>);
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
