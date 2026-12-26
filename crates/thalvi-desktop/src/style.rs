//! Shapes delivered dictation in the chosen dictation style with fixed local rules.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

use crate::secondary::Language;

/// How delivered dictation is shaped before it is pasted or submitted.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Style {
    #[default]
    AsSaid,
    Polished,
    Casual,
    Notes,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tongue {
    English,
    German,
    Other,
}

impl Tongue {
    fn of(language: Option<Language>, text: &str) -> Self {
        match language.map(Language::code) {
            Some("en") => Self::English,
            Some("de") => Self::German,
            None if text.is_ascii() => Self::English,
            Some(_) | None => Self::Other,
        }
    }

    fn fillers(self, reported: bool) -> &'static [&'static str] {
        match self {
            Self::English if reported => &["um", "umm", "uh", "uhh", "uhm", "erm", "hmm"],
            // Unreported ASCII text may be German, where "um" is an ordinary word.
            Self::English => &["umm", "uh", "uhh", "uhm", "erm", "hmm"],
            Self::German => &["äh", "ähm", "öh", "hm"],
            Self::Other => &[],
        }
    }
}

const ENGLISH_EXPANSIONS: [(&str, &str); 5] = [
    ("gonna", "going to"),
    ("wanna", "want to"),
    ("gotta", "got to"),
    ("kinda", "kind of"),
    ("lemme", "let me"),
];

/// Lowercase, one entry per spelling; a spaced one spans two chunks.
const ABBREVIATIONS: &[&str] = &[
    "e.g.", "i.e.", "etc.", "dr.", "mr.", "mrs.", "z. b.", "z.b.", "d. h.", "d.h.", "usw.", "bzw.",
    "ca.", "nr.",
];

const NOTE_BREAKS: &[(&[&str], &str)] = &[
    (&["new", "line"], ""),
    (&["neue", "zeile"], ""),
    (&["bullet", "point"], "- "),
    (&["bullet"], "- "),
    (&["stichpunkt"], "- "),
];

const ENGLISH_CONNECTIVES: &[&[&str]] = &[
    &["and", "then"],
    &["okay", "so"],
    &["so"],
    &["yeah"],
    &["well"],
    &["and"],
];
const GERMAN_CONNECTIVES: &[&[&str]] = &[
    &["und", "dann"],
    &["na", "ja"],
    &["also"],
    &["ja"],
    &["und"],
];

/// Shapes settled dictation using the detected language or the configured hint.
pub(crate) fn apply(text: &str, style: Style, language: Option<Language>) -> String {
    if style == Style::AsSaid {
        return text.to_owned();
    }
    let tongue = Tongue::of(language, text);
    let fillers = tongue.fillers(language.is_some());
    // German writes ordinals and dates as "3.", and an unreported language may be German.
    let ordinals = matches!(language.map(Language::code), None | Some("de"));
    let short = !text.contains('\n');
    let mut quotes = Quotes::default();
    let mut result = String::new();
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            result.push('\n');
        }
        let line = normalize(line);
        let line = drop_fillers(&line, fillers);
        if style == Style::Notes && tongue != Tongue::Other {
            let broken = note_breaks(&line, &mut quotes);
            for (index, line) in broken.split('\n').enumerate() {
                if index > 0 {
                    result.push('\n');
                }
                result.push_str(&note_items(line, tongue, ordinals));
            }
        } else {
            let cased = if tongue == Tongue::Other || style == Style::Notes {
                line.into_owned()
            } else {
                sentence_case(&line, style, tongue, ordinals, &mut quotes)
            };
            match style {
                Style::Polished if !cased.is_empty() && !ends_in_mark(&cased) => {
                    result.push_str(&cased);
                    result.push('.');
                }
                Style::Notes => result.push_str(without_period(&cased)),
                Style::Casual
                    if short && sentence_ends(&cased, true, ordinals).nth(1).is_none() =>
                {
                    result.push_str(without_period(&cased));
                }
                _ => result.push_str(&cased),
            }
        }
    }
    if result.chars().any(char::is_alphanumeric) {
        result
    } else {
        text.to_owned()
    }
}

fn normalize(line: &str) -> String {
    line.trim()
        .split([' ', '\t'])
        .filter(|chunk| !chunk.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn chunks(line: &str) -> impl Iterator<Item = (usize, &str)> {
    line.split_inclusive(char::is_whitespace)
        .scan(0, |offset, chunk| {
            let start = *offset;
            *offset += chunk.len();
            Some((start, chunk.trim_end()))
        })
        .filter(|(_, chunk)| !chunk.is_empty())
}

fn is_link(chunk: &str) -> bool {
    chunk.contains("://")
        || chunk.contains('@')
        || chunk
            .trim_start_matches(['"', '“', '„', '«', '(', '[', '<'])
            .get(..4)
            .is_some_and(|start| start.eq_ignore_ascii_case("www."))
}

#[derive(Clone, Copy)]
struct Word<'a> {
    start: usize,
    text: &'a str,
    link: bool,
}

impl Word<'_> {
    fn end(self) -> usize {
        self.start + self.text.len()
    }
}

fn words(line: &str) -> impl Iterator<Item = Word<'_>> {
    chunks(line).flat_map(|(offset, chunk)| {
        let protected = is_link(chunk);
        protected
            .then_some((0, chunk))
            .into_iter()
            .chain(chunk.unicode_word_indices().filter(move |_| !protected))
            .map(move |(start, text)| Word {
                start: offset + start,
                text,
                link: protected,
            })
    })
}

fn drop_fillers<'a>(line: &'a str, fillers: &[&str]) -> Cow<'a, str> {
    if fillers.is_empty() {
        return Cow::Borrowed(line);
    }
    let mut out = String::new();
    let mut cursor = 0;
    for word in words(line)
        .filter(|word| !word.link && fillers.contains(&word.text.to_lowercase().as_str()))
    {
        let before = &line[cursor..word.start];
        let after = line[word.end()..].trim_start();
        if let Some(after_comma) = after.strip_prefix(',') {
            out.push_str(before);
            cursor = line.len() - after_comma.len();
        } else {
            let previous = before.trim_end();
            let previous_is_link = previous.split_whitespace().next_back().is_some_and(is_link);
            out.push_str(if previous_is_link {
                before
            } else {
                previous.strip_suffix(',').unwrap_or(before)
            });
            cursor = word.end();
        }
    }
    if cursor == 0 {
        Cow::Borrowed(line)
    } else {
        out.push_str(&line[cursor..]);
        Cow::Owned(normalize(&out))
    }
}

#[derive(Default)]
struct Quotes(Vec<char>);

impl Quotes {
    fn read(&mut self, text: &str) {
        for character in text.chars() {
            if self.0.last() == Some(&character) {
                self.0.pop();
            } else if let Some(closing) = match character {
                '"' => Some('"'),
                '“' => Some('”'),
                '„' => Some('“'),
                '«' => Some('»'),
                _ => None,
            } {
                self.0.push(closing);
            }
        }
    }

    fn inside(&self) -> bool {
        !self.0.is_empty()
    }
}

const CLOSING_QUOTES: &[char] = &['"', '”', '“', '»'];

fn ends_in_mark(line: &str) -> bool {
    line.trim_end_matches(CLOSING_QUOTES)
        .ends_with(['.', '!', '?', '…', ':', ';'])
}

fn sentence_ends(line: &str, ellipsis: bool, ordinals: bool) -> impl Iterator<Item = usize> {
    let chunks: Vec<_> = chunks(line).collect();
    (0..chunks.len()).filter_map(move |index| {
        let (start, chunk) = chunks[index];
        let ending = chunk.trim_end_matches(CLOSING_QUOTES);
        let previous = index.checked_sub(1).map(|index| chunks[index].1);
        let goes_on = ending.ends_with('.')
            && chunks.get(index + 1).is_some_and(|&(_, next)| {
                ordinals && is_number_with_period(ending) || is_abbreviation(previous, chunk, next)
            });
        (!goes_on
            && !is_link(chunk)
            && (ending.ends_with(['.', '!', '?']) || ellipsis && ending.ends_with('…')))
        .then_some(start + chunk.len())
    })
}

/// "3." or "3.10.", after any opening punctuation.
fn is_number_with_period(chunk: &str) -> bool {
    chunk
        .trim_start_matches(|character: char| !character.is_alphanumeric())
        .strip_suffix('.')
        .is_some_and(|number| {
            number.ends_with(|last: char| last.is_ascii_digit())
                && number
                    .chars()
                    .all(|character| character.is_ascii_digit() || character == '.')
        })
}

fn is_abbreviation(previous: Option<&str>, chunk: &str, next: &str) -> bool {
    let is = |chunk: &str, short: &str| {
        chunk
            .trim_start_matches(|character: char| !character.is_alphanumeric())
            .trim_end_matches(|character: char| !character.is_alphanumeric() && character != '.')
            .eq_ignore_ascii_case(short)
    };
    ABBREVIATIONS
        .iter()
        .any(|short| match short.split_once(' ') {
            Some((first, second)) => {
                is(chunk, first) && is(next, second)
                    || previous.is_some_and(|previous| is(previous, first)) && is(chunk, second)
            }
            None => is(chunk, short),
        })
}

fn without_period(line: &str) -> &str {
    match line.strip_suffix('.') {
        Some(before)
            if !before.ends_with(['.', '…'])
                && !line.split_whitespace().next_back().is_some_and(is_link) =>
        {
            before.trim_end()
        }
        _ => line,
    }
}

fn with_first_case(out: &mut String, word: &str, upper: bool) {
    let mut characters = word.chars();
    if let Some(first) = characters.next() {
        if upper {
            out.extend(first.to_uppercase());
        } else {
            out.extend(first.to_lowercase());
        }
        out.push_str(characters.as_str());
    }
}

fn has_inner_capital(word: &str) -> bool {
    word.chars()
        .filter(|character| character.is_alphabetic())
        .skip(1)
        .any(char::is_uppercase)
}

fn sentence_case(
    line: &str,
    style: Style,
    tongue: Tongue,
    ordinals: bool,
    quotes: &mut Quotes,
) -> String {
    let upper = style == Style::Polished;
    let mut ends = sentence_ends(line, false, ordinals).peekable();
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0;
    let mut starts = true;
    for word in words(line) {
        let gap = &line[cursor..word.start];
        out.push_str(gap);
        quotes.read(gap);
        while ends.next_if(|&end| end <= word.start).is_some() {
            starts = true;
        }

        if word.link {
            out.push_str(word.text);
            quotes.read(word.text);
        } else if tongue == Tongue::English
            && !quotes.inside()
            && let Some((shaped, capitalize)) = english_word(word.text, upper, starts)
        {
            with_first_case(&mut out, &shaped, capitalize);
        } else if starts && (upper || !has_inner_capital(word.text)) {
            with_first_case(&mut out, word.text, upper);
        } else {
            out.push_str(word.text);
        }
        cursor = word.end();
        if word.link || word.text.chars().any(char::is_alphabetic) {
            starts = false;
        }
    }
    out.push_str(&line[cursor..]);
    quotes.read(&line[cursor..]);
    out
}

fn english_word(word: &str, upper: bool, starts: bool) -> Option<(Cow<'_, str>, bool)> {
    let lower = word.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "i" | "i'm" | "i've" | "i'll" | "i'd" | "i’m" | "i’ve" | "i’ll" | "i’d"
    ) {
        return Some((Cow::Owned(lower), upper));
    }
    if upper {
        let capitalize = starts || word.starts_with(char::is_uppercase);
        return ENGLISH_EXPANSIONS.iter().find_map(|&(spoken, written)| {
            (spoken == lower).then_some((Cow::Borrowed(written), capitalize))
        });
    }
    None
}

fn phrase_end(line: &str, words: &[Word<'_>], phrase: &[&str]) -> Option<usize> {
    let first = words.first()?;
    let mut end = first.start;
    for (word, part) in words.get(..phrase.len())?.iter().zip(phrase) {
        if word.link
            || !word.text.eq_ignore_ascii_case(part)
            || !line[end..word.start].chars().all(char::is_whitespace)
        {
            return None;
        }
        end = word.end();
    }
    Some(end)
}

fn after_comma(text: &str) -> &str {
    text.trim_start()
        .strip_prefix(',')
        .unwrap_or(text)
        .trim_start()
}

fn note_breaks(line: &str, quotes: &mut Quotes) -> String {
    let words: Vec<_> = words(line).collect();
    let mut out = String::new();
    let mut cursor = 0;
    let mut quote_cursor = 0;
    for (index, word) in words.iter().enumerate() {
        if word.start < cursor {
            continue;
        }
        quotes.read(&line[quote_cursor..word.end()]);
        quote_cursor = word.end();
        if quotes.inside() {
            continue;
        }
        if let Some((end, prefix)) = NOTE_BREAKS.iter().find_map(|&(said, written)| {
            phrase_end(line, &words[index..], said).map(|end| (end, written))
        }) {
            out.push_str(line[cursor..word.start].trim_end());
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(prefix);
            cursor = line.len() - after_comma(&line[end..]).len();
        }
    }
    quotes.read(&line[quote_cursor..]);
    out.push_str(&line[cursor..]);
    out.trim_end().to_owned()
}

fn note_items(line: &str, tongue: Tongue, ordinals: bool) -> String {
    let last_word = line.rfind(char::is_alphanumeric).unwrap_or_default();
    let mut ends = sentence_ends(line, true, ordinals)
        .take_while(|&end| end <= last_word)
        .peekable();
    let list = ends.peek().is_some() || line.starts_with("- ");
    let mut start = 0;
    let mut out = String::new();
    for end in ends.chain(std::iter::once(line.len())) {
        let item = line[start..end].trim();
        start = end;
        let item = item.strip_prefix("- ").unwrap_or(item);
        let item = without_period(drop_connectives(item, tongue));
        if !out.is_empty() {
            out.push('\n');
        }
        if list && !item.is_empty() {
            out.push_str("- ");
        }
        match words(item).next() {
            Some(word) if !word.link && !has_inner_capital(word.text) => {
                out.push_str(&item[..word.start]);
                with_first_case(&mut out, word.text, true);
                out.push_str(&item[word.end()..]);
            }
            _ => out.push_str(item),
        }
    }
    out
}

fn drop_connectives(mut line: &str, tongue: Tongue) -> &str {
    let phrases = match tongue {
        Tongue::English => ENGLISH_CONNECTIVES,
        Tongue::German => GERMAN_CONNECTIVES,
        Tongue::Other => &[],
    };
    loop {
        let words: Vec<_> = words(line).take(2).collect();
        if words.first().is_none_or(|word| word.start != 0) {
            return line;
        }
        let Some(after) = phrases.iter().find_map(|phrase| {
            let end = phrase_end(line, &words, phrase)?;
            let after = &line[end..];
            (after.is_empty() || after.starts_with(',') || after.starts_with(char::is_whitespace))
                .then_some(after)
        }) else {
            return line;
        };
        line = after_comma(after);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn language(code: &str) -> Option<Language> {
        Language::parse(code).unwrap()
    }

    // (name, said, language, as said, polished, casual, notes)
    const CASES: &[(&str, &str, &str, &str, &str, &str, &str)] = &[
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
        (
            "adjacent fillers and line breaks",
            "um, uh, hello:\n uh, world",
            "en",
            "um, uh, hello:\n uh, world",
            "Hello:\nWorld.",
            "hello:\nworld",
            "Hello:\nWorld",
        ),
        (
            "ellipses stay intact",
            "Please wait...",
            "en",
            "Please wait...",
            "Please wait...",
            "please wait...",
            "Please wait...",
        ),
        (
            "spacing around a detached final period",
            "  please\t wait .  ",
            "en",
            "  please\t wait .  ",
            "Please wait .",
            "please wait",
            "Please wait",
        ),
        (
            "an expansion after a closed quote",
            "he said „gonna“ then «kinda» and i wanna go",
            "en",
            "he said „gonna“ then «kinda» and i wanna go",
            "He said „gonna“ then «kinda» and I want to go.",
            "he said „gonna“ then «kinda» and i wanna go",
            "He said „gonna“ then «kinda» and i wanna go",
        ),
        (
            "a final link keeps its punctuation",
            "write to Gonna@Example.test.",
            "en",
            "write to Gonna@Example.test.",
            "Write to Gonna@Example.test.",
            "write to Gonna@Example.test.",
            "Write to Gonna@Example.test.",
        ),
        (
            "spoken phrases stay within a line",
            "first new\nline second",
            "en",
            "first new\nline second",
            "First new.\nLine second.",
            "first new\nline second",
            "First new\nLine second",
        ),
        (
            "german um without a language",
            "Wir treffen uns um 8 im Park.",
            "",
            "Wir treffen uns um 8 im Park.",
            "Wir treffen uns um 8 im Park.",
            "wir treffen uns um 8 im Park",
            "Wir treffen uns um 8 im Park",
        ),
        (
            "an english filler without a language",
            "i will uh send it",
            "",
            "i will uh send it",
            "I will send it.",
            "i will send it",
            "I will send it",
        ),
        (
            "a german date",
            "wir treffen uns am 3. Oktober",
            "de",
            "wir treffen uns am 3. Oktober",
            "Wir treffen uns am 3. Oktober.",
            "wir treffen uns am 3. Oktober",
            "Wir treffen uns am 3. Oktober",
        ),
        (
            "a numeric german date without a language",
            "Am 3.10. geht es los.",
            "",
            "Am 3.10. geht es los.",
            "Am 3.10. geht es los.",
            "am 3.10. geht es los",
            "Am 3.10. geht es los",
        ),
        (
            "german abbreviations",
            "nimm z. B. Obst, d.h. Äpfel usw. Und „bzw. Birnen“",
            "de",
            "nimm z. B. Obst, d.h. Äpfel usw. Und „bzw. Birnen“",
            "Nimm z. B. Obst, d.h. Äpfel usw. Und „bzw. Birnen“.",
            "nimm z. B. Obst, d.h. Äpfel usw. Und „bzw. Birnen“",
            "Nimm z. B. Obst, d.h. Äpfel usw. Und „bzw. Birnen“",
        ),
        (
            "english abbreviations",
            "we need e.g. apples from Dr. Smith",
            "en",
            "we need e.g. apples from Dr. Smith",
            "We need e.g. apples from Dr. Smith.",
            "we need e.g. apples from Dr. Smith",
            "We need e.g. apples from Dr. Smith",
        ),
        (
            "a question mark after an abbreviation",
            "do you need milk, eggs, etc.? let me know.",
            "en",
            "do you need milk, eggs, etc.? let me know.",
            "Do you need milk, eggs, etc.? Let me know.",
            "do you need milk, eggs, etc.? let me know.",
            "- Do you need milk, eggs, etc.?\n- Let me know",
        ),
        (
            "an english number ends its sentence",
            "I have 3. That is enough.",
            "en",
            "I have 3. That is enough.",
            "I have 3. That is enough.",
            "i have 3. that is enough.",
            "- I have 3\n- That is enough",
        ),
        (
            "a number or abbreviation before a line break",
            "nimm Nr. 3.\ndann Obst usw.\ndanke",
            "de",
            "nimm Nr. 3.\ndann Obst usw.\ndanke",
            "Nimm Nr. 3.\nDann Obst usw.\nDanke.",
            "nimm Nr. 3.\ndann Obst usw.\ndanke",
            "Nimm Nr. 3\nDann Obst usw\nDanke",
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
