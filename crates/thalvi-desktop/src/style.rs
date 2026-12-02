//! Shapes delivered dictation in the chosen dictation style with fixed local rules.

use serde::{Deserialize, Serialize};

use crate::secondary::Language;

/// How delivered dictation is shaped before it is pasted or submitted.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Style {
    #[default]
    AsSaid,
    Polished,
    Casual,
    Notes,
}

/// `text` in `style`, using `language` to choose the rules.
#[must_use]
pub(crate) fn apply(text: &str, _style: Style, _language: Option<Language>) -> String {
    text.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn language(code: &str) -> Option<Language> {
        Language::parse(code).unwrap()
    }

    // (name, said, language, as said, polished, casual, notes)
    const CASES: &[(
        &str,
        &str,
        &str,
        &str,
        &str,
        &str,
        &str,
    )] = &[
        (
            "the issue example",
            "yeah so i'm gonna send it tomorrow",
            "en",
            "yeah so i'm gonna send it tomorrow",
            "Yeah so I'm going to send it tomorrow.",
            "yeah so i'm gonna send it tomorrow",
            "I'm gonna send it tomorrow",
        ),
        (
            "a german filler",
            "äh, ich bin heute müde",
            "de",
            "äh, ich bin heute müde",
            "Ich bin heute müde.",
            "ich bin heute müde",
            "Ich bin heute müde",
        ),
        (
            "quotes",
            "he said \"i'm gonna do it\" and left",
            "en",
            "he said \"i'm gonna do it\" and left",
            "He said \"i'm gonna do it\" and left.",
            "he said \"i'm gonna do it\" and left",
            "He said \"i'm gonna do it\" and left",
        ),
        (
            "acronyms",
            "ok, API and OK are fine",
            "en",
            "ok, API and OK are fine",
            "Ok, API and OK are fine.",
            "ok, API and OK are fine",
            "Ok, API and OK are fine",
        ),
        (
            "a url",
            "um, see https://example.com/a?b=1 for details",
            "en",
            "um, see https://example.com/a?b=1 for details",
            "See https://example.com/a?b=1 for details.",
            "see https://example.com/a?b=1 for details",
            "See https://example.com/a?b=1 for details",
        ),
        (
            "a single word",
            "hello",
            "en",
            "hello",
            "Hello.",
            "hello",
            "Hello",
        ),
        (
            "a line break",
            "first line\nsecond line",
            "en",
            "first line\nsecond line",
            "First line.\nSecond line.",
            "first line\nsecond line",
            "First line\nSecond line",
        ),
        (
            "spoken lines",
            "one new line two",
            "en",
            "one new line two",
            "One new line two.",
            "one new line two",
            "One\nTwo",
        ),
        (
            "only fillers",
            "um, uh hmm",
            "en",
            "um, uh hmm",
            "um, uh hmm",
            "um, uh hmm",
            "um, uh hmm",
        ),
        (
            "another language",
            "bonjour, je suis là",
            "fr",
            "bonjour, je suis là",
            "bonjour, je suis là.",
            "bonjour, je suis là",
            "bonjour, je suis là",
        ),
        (
            "two sentences",
            "erste Sache. Zweite Sache.",
            "de",
            "erste Sache. Zweite Sache.",
            "Erste Sache. Zweite Sache.",
            "erste Sache. zweite Sache.",
            "- Erste Sache\n- Zweite Sache",
        ),
        (
            "german bullet points",
            "punkt bullet eins bullet point zwei",
            "de",
            "punkt bullet eins bullet point zwei",
            "Punkt bullet eins bullet point zwei.",
            "punkt bullet eins bullet point zwei",
            "Punkt\n- Eins\n- Zwei",
        ),
        (
            "connectives",
            "Yeah, so, I think it works",
            "en",
            "Yeah, so, I think it works",
            "Yeah, so, I think it works.",
            "yeah, so, i think it works",
            "I think it works",
        ),
    ];

    #[test]
    fn each_style_shapes_the_same_dictation_with_local_rules() {
        for (name, said, code, as_said, polished, casual, notes) in CASES {
            let language = language(code);
            assert_eq!(apply(said, Style::AsSaid, language), *as_said, "{name}");
            assert_eq!(apply(said, Style::Polished, language), *polished, "{name}");
            assert_eq!(apply(said, Style::Casual, language), *casual, "{name}");
            assert_eq!(apply(said, Style::Notes, language), *notes, "{name}");
        }
    }
}
