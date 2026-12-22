//! Formats the number words of a delivered dictation as digits, without a model call.

use std::collections::BTreeSet;
use std::ops::Range;

use crate::secondary::Language;

mod german;

use german::{
    german_clock_word, german_continues, german_digits, german_estimate, german_hyphen_digits,
    german_minute, german_replacement, german_value,
};

/// A text with its number words rewritten, and how many numbers were rewritten. The text is
/// never recorded, only the count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Formatted {
    pub text: String,
    pub rewritten: usize,
}

/// Which number rules apply to `text`: the recognizer's or entry's language, or English for
/// plain ASCII text whose language is unknown. Anything else is left as it was.
#[derive(Clone, Copy)]
enum Tongue {
    English,
    German,
    Other,
}

/// One word of the text, lower-case, with its span.
struct Word {
    lower: String,
    start: usize,
    end: usize,
}

const ENGLISH_UNITS: [(&str, u64); 10] = [
    ("zero", 0),
    ("one", 1),
    ("two", 2),
    ("three", 3),
    ("four", 4),
    ("five", 5),
    ("six", 6),
    ("seven", 7),
    ("eight", 8),
    ("nine", 9),
];

const ENGLISH_TEENS: [(&str, u64); 10] = [
    ("ten", 10),
    ("eleven", 11),
    ("twelve", 12),
    ("thirteen", 13),
    ("fourteen", 14),
    ("fifteen", 15),
    ("sixteen", 16),
    ("seventeen", 17),
    ("eighteen", 18),
    ("nineteen", 19),
];

const ENGLISH_TENS: [(&str, u64); 8] = [
    ("twenty", 20),
    ("thirty", 30),
    ("forty", 40),
    ("fifty", 50),
    ("sixty", 60),
    ("seventy", 70),
    ("eighty", 80),
    ("ninety", 90),
];

/// `text` with the number words in `language` written as digits, leaving every token of `words`
/// (the word list) as it was said. `None` formats only plain English: ASCII text.
#[must_use]
pub fn format(text: &str, language: Option<Language>, words: &[String]) -> Formatted {
    format_protected(
        text,
        language,
        words,
        &[],
        language.is_none() && text.is_ascii(),
    )
}

/// Formats the source spans between corrections. An inserted span is opaque to the grammar.
pub(crate) fn format_protected(
    text: &str,
    language: Option<Language>,
    words: &[String],
    spans: &[Range<usize>],
    source_is_ascii: bool,
) -> Formatted {
    let tongue = match language.map(Language::code) {
        Some("en") => Tongue::English,
        Some("de") => Tongue::German,
        None if source_is_ascii => Tongue::English,
        Some(_) | None => Tongue::Other,
    };
    if matches!(tongue, Tongue::Other) {
        return Formatted {
            text: text.to_owned(),
            rewritten: 0,
        };
    }
    let protected = protected_words(words);
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut rewritten = 0;
    for span in spans {
        rewritten += write_numbers(&text[copied..span.start], tongue, &protected, &mut out);
        out.push_str(&text[span.start..span.end]);
        copied = span.end;
    }
    rewritten += write_numbers(&text[copied..], tongue, &protected, &mut out);
    Formatted {
        text: out,
        rewritten,
    }
}

fn write_numbers(
    text: &str,
    tongue: Tongue,
    protected: &BTreeSet<String>,
    out: &mut String,
) -> usize {
    let tokens = tokenize(text, tongue);
    let mut copied = 0;
    let mut rewritten = 0;
    let mut at = 0;
    while at < tokens.len() {
        match replacement(text, &tokens, at, tongue, protected) {
            Some((end, digits)) => {
                out.push_str(&text[copied..tokens[at].start]);
                out.push_str(&digits);
                copied = tokens[end - 1].end;
                rewritten += 1;
                at = end;
            }
            None => at += 1,
        }
    }
    out.push_str(&text[copied..]);
    rewritten
}

/// The word list's words, whose tokens a rewrite never changes.
fn protected_words(words: &[String]) -> BTreeSet<String> {
    words
        .iter()
        .flat_map(|entry| {
            std::iter::once(entry.as_str()).chain(entry.split(|c: char| !c.is_alphanumeric()))
        })
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Every run of letters in `text`, with its span, and in German every run of digits too, so a
/// clock time or version may mix digits and words. A hyphen between two letters stays in the word,
/// so "twenty-two" is one compound and "twenty-second" never has its first half rewritten; a point,
/// comma or colon between two digits stays in the number, so "2.5" is never read as two numbers.
fn tokenize(text: &str, tongue: Tongue) -> Vec<Word> {
    enum Run {
        Letters,
        Digits,
    }
    let digits = matches!(tongue, Tongue::German);
    let mut tokens = Vec::new();
    let mut open: Option<(usize, Run)> = None;
    let mut characters = text.char_indices().peekable();
    while let Some((offset, character)) = characters.next() {
        let next = characters.peek().map(|(_, next)| *next);
        let continues = match open {
            Some((_, Run::Letters)) => {
                character.is_alphabetic()
                    || (character == '-' && next.is_some_and(char::is_alphabetic))
            }
            Some((_, Run::Digits)) => {
                character.is_ascii_digit()
                    || (matches!(character, '.' | ',' | ':')
                        && next.is_some_and(|next| next.is_ascii_digit()))
            }
            None => false,
        };
        if continues {
            continue;
        }
        if let Some((begin, _)) = open.take() {
            tokens.push(Word {
                lower: text[begin..offset].to_lowercase(),
                start: begin,
                end: offset,
            });
        }
        if character.is_alphabetic() {
            open = Some((offset, Run::Letters));
        } else if digits && character.is_ascii_digit() {
            open = Some((offset, Run::Digits));
        }
    }
    if let Some((begin, _)) = open {
        tokens.push(Word {
            lower: text[begin..].to_lowercase(),
            start: begin,
            end: text.len(),
        });
    }
    tokens
}

/// The digits for the number words starting at `at`, and the token after them. A token that is
/// part of a hyphenated word or of an alphanumeric token is never rewritten.
fn replacement(
    text: &str,
    tokens: &[Word],
    at: usize,
    tongue: Tongue,
    protected: &BTreeSet<String>,
) -> Option<(usize, String)> {
    let first = tokens.get(at)?;
    if !stands_alone(text, first) || protected.contains(&first.lower) {
        return None;
    }
    // A word that cannot begin a number ends the attempt here, so plain text is not scanned.
    if !starts_number(tongue, &first.lower) {
        return None;
    }
    let mut end = at + 1;
    while let Some(next) = tokens.get(end)
        && whitespace_between(text, &tokens[end - 1], next)
        && !protected.contains(&next.lower)
        && continues_number(tongue, &next.lower)
        // Digits glued to a letter or hyphen ("5G", "10-12") are an identifier, not a number.
        && (next.lower.starts_with(char::is_alphabetic) || stands_alone(text, next))
    {
        end += 1;
    }
    let lower: Vec<&str> = tokens[at..end]
        .iter()
        .map(|word| word.lower.as_str())
        .collect();
    let (used, digits) = match tongue {
        Tongue::English => english_replacement(&lower)?,
        Tongue::German => german_replacement(&lower)?,
        Tongue::Other => return None,
    };
    let last = at + used.checked_sub(1)?;
    if kept_in_context(tongue, text, tokens, at, last, protected) {
        return None;
    }
    if !stands_alone(text, &tokens[last]) {
        return None;
    }
    if tokens[at..=last]
        .iter()
        .any(|word| protected.contains(&word.lower))
    {
        return None;
    }
    // "twenty second" is an ordinal, so its first word stays; "twenty seconds" is a unit.
    if matches!(tongue, Tongue::English)
        && tokens.get(last + 1).is_some_and(|word| {
            english_ordinal(&word.lower) && whitespace_between(text, &tokens[last], word)
        })
    {
        return None;
    }
    Some((last + 1, digits))
}

/// Whether a word is not glued to a number or another word by a hyphen or a letter, so
/// "twenty-two" and "Cybrex2" are left alone rather than half rewritten.
fn stands_alone(text: &str, word: &Word) -> bool {
    let glued = |character: Option<char>| {
        character.is_some_and(|character| character.is_alphanumeric() || character == '-')
    };
    !glued(text[..word.start].chars().next_back()) && !glued(text[word.end..].chars().next())
}

fn whitespace_between(text: &str, before: &Word, after: &Word) -> bool {
    text[before.end..after.start]
        .chars()
        .all(char::is_whitespace)
}

/// Whether the number phrase from `at` to `last` stays words: a lone English "one" outside a
/// "to" range, or a phrase the grammar keeps in either language ("the other two", "halb drei",
/// "zwei, drei Tage").
fn kept_in_context(
    tongue: Tongue,
    text: &str,
    tokens: &[Word],
    at: usize,
    last: usize,
    protected: &BTreeSet<String>,
) -> bool {
    let word = |index: Option<usize>| {
        index
            .and_then(|index| tokens.get(index))
            .map(|word| word.lower.as_str())
    };
    let previous = word(at.checked_sub(1));
    let before = word(at.checked_sub(2));
    let next = word(Some(at + 1));
    let after = word(Some(at + 2));
    let current = tokens.get(at).map(|word| word.lower.as_str());
    match tongue {
        Tongue::English => {
            // A lone "one" stays a word unless "to" joins it to a number without a sentence break,
            // or it precedes "am" or "pm". A bare "a" is an article, not the number one.
            let ends_number = |word: &str| {
                word != "a"
                    && (english_starts_number(word)
                        || word == "hundred"
                        || english_scale(word).is_some())
            };
            // Digits are a number only with no letter glued to them but "am" or "pm", so "2FA" is a
            // word and "2pm" a number.
            let digits_start = |rest: &str| {
                let after = rest.trim_start_matches(|character: char| character.is_ascii_digit());
                let digits = after.len() < rest.len();
                let after = match after.get(..2) {
                    Some(suffix)
                        if suffix.eq_ignore_ascii_case("am")
                            || suffix.eq_ignore_ascii_case("pm") =>
                    {
                        &after[2..]
                    }
                    _ => after,
                };
                digits && !after.starts_with(char::is_alphabetic)
            };
            let digits_end = |rest: &str| {
                let before = rest.trim_end_matches(|character: char| character.is_ascii_digit());
                before.len() < rest.len() && !before.ends_with(char::is_alphabetic)
            };
            let range_after = next == Some("to") && {
                let to = &tokens[at + 1];
                let following: Vec<&str> = tokens[at + 2..]
                    .iter()
                    .take(2)
                    .map(|word| word.lower.as_str())
                    .collect();
                whitespace_between(text, &tokens[at], to)
                    && (digits_start(text[to.end..].trim_start())
                        || (tokens
                            .get(at + 2)
                            .is_some_and(|word| whitespace_between(text, to, word))
                            && english_prefix(&following).is_some()))
            };
            let range_before = previous == Some("to") && {
                let to = &tokens[at - 1];
                whitespace_between(text, to, &tokens[at])
                    && (digits_end(text[..to.start].trim_end())
                        || at
                            .checked_sub(2)
                            .and_then(|index| tokens.get(index))
                            .is_some_and(|word| {
                                whitespace_between(text, word, to) && ends_number(&word.lower)
                            }))
            };
            (current == Some("one")
                && at == last
                && next.is_none_or(|next| !matches!(next, "am" | "pm"))
                && !range_after
                && !range_before)
                || matches!(previous, Some("other" | "no"))
                || (matches!(previous, Some("past" | "to"))
                    && matches!(before, Some("half" | "quarter")))
        }
        Tongue::German => {
            let ends_phrase = tokens
                .get(at + 1)
                .filter(|word| whitespace_between(text, &tokens[at], word))
                .is_none_or(|next| next.lower == "uhr");
            let minute_before = matches!(previous, Some("nach" | "vor"))
                && current.is_some_and(german_clock_word)
                && at
                    .checked_sub(2)
                    .and_then(|index| tokens.get(index))
                    .is_some_and(|minute| {
                        german_digits(&minute.lower).is_none()
                            && german_minute(&minute.lower).is_some()
                            && at
                                .checked_sub(3)
                                .and_then(|index| tokens.get(index))
                                .is_none_or(|longer| {
                                    !(whitespace_between(text, longer, minute)
                                        && german_continues(&longer.lower))
                                })
                            && whitespace_between(text, minute, &tokens[at - 1])
                            && whitespace_between(text, &tokens[at - 1], &tokens[at])
                    });
            ((at == last || (last == at + 1 && tokens[last].lower == "prozent"))
                && german_estimate(text, tokens, at, protected))
                || matches!(previous, Some("halb"))
                // The minute of a relative clock phrase: "fünf vor drei", "zehn nach acht".
                || (matches!(next, Some("vor" | "nach")) && after.is_some_and(german_clock_word))
                // The hour stays a word after a spoken minute ("fünf vor drei geht es los")
                // and at the end of its phrase or before "Uhr".
                || (matches!(previous, Some("nach" | "vor" | "gegen"))
                    && (minute_before || ends_phrase))
        }
        Tongue::Other => false,
    }
}

/// Whether `word` can begin a number phrase, so a token that cannot is not scanned at all.
fn starts_number(tongue: Tongue, word: &str) -> bool {
    match tongue {
        Tongue::English => english_starts_number(word),
        Tongue::German => {
            german_value(word).is_some()
                || german_hyphen_digits(word).is_some()
                || german_digits(word).is_some()
        }
        Tongue::Other => false,
    }
}

fn english_starts_number(word: &str) -> bool {
    if let Some((ten, unit)) = word.split_once('-') {
        return english_ten(ten).is_some() && english_unit(unit).is_some();
    }
    word == "a"
        || english_unit(word).is_some()
        || english_teen(word).is_some()
        || english_ten(word).is_some()
}

/// Whether a number phrase may go on with `word`: the number words themselves, the words that
/// make a decimal, a percentage or a spoken digit run, and in German digits and digit codes.
fn continues_number(tongue: Tongue, word: &str) -> bool {
    match tongue {
        Tongue::English => {
            matches!(word, "oh" | "percent" | "point")
                || english_number_word(Some(word))
                || english_starts_number(word)
        }
        Tongue::German => {
            german_continues(word)
                || german_digits(word).is_some()
                || german_hyphen_digits(word).is_some()
        }
        Tongue::Other => false,
    }
}

/// The English ordinal words: a cardinal before one of these is part of an ordinal phrase.
fn english_ordinal(word: &str) -> bool {
    matches!(
        word,
        "first"
            | "second"
            | "third"
            | "fourth"
            | "fifth"
            | "sixth"
            | "seventh"
            | "eighth"
            | "ninth"
            | "tenth"
            | "eleventh"
            | "twelfth"
            | "thirteenth"
            | "fourteenth"
            | "fifteenth"
            | "sixteenth"
            | "seventeenth"
            | "eighteenth"
            | "nineteenth"
            | "twentieth"
            | "thirtieth"
            | "fortieth"
            | "fiftieth"
            | "sixtieth"
            | "seventieth"
            | "eightieth"
            | "ninetieth"
            | "hundredth"
            | "thousandth"
            | "millionth"
            | "billionth"
    )
}

fn english_unit(word: &str) -> Option<u64> {
    ENGLISH_UNITS
        .iter()
        .find_map(|(known, value)| (*known == word).then_some(*value))
}

fn english_teen(word: &str) -> Option<u64> {
    ENGLISH_TEENS
        .iter()
        .find_map(|(known, value)| (*known == word).then_some(*value))
}

fn english_ten(word: &str) -> Option<u64> {
    ENGLISH_TENS
        .iter()
        .find_map(|(known, value)| (*known == word).then_some(*value))
}

fn english_scale(word: &str) -> Option<u64> {
    match word {
        "thousand" => Some(1_000),
        "million" => Some(1_000_000),
        "billion" => Some(1_000_000_000),
        _ => None,
    }
}

/// The value of the number words at the start of `words`, and how many words it used.
fn english_under_100(words: &[&str]) -> Option<(u64, usize)> {
    let first = *words.first()?;
    if let Some((ten, unit)) = first.split_once('-') {
        let ten = english_ten(ten)?;
        let unit = english_unit(unit).filter(|unit| (1..=9).contains(unit))?;
        return Some((ten + unit, 1));
    }
    if let Some(value) = english_teen(first) {
        return Some((value, 1));
    }
    if let Some(ten) = english_ten(first) {
        if let Some(unit) = words.get(1).and_then(|word| english_unit(word))
            && (1..=9).contains(&unit)
        {
            return Some((ten + unit, 2));
        }
        return Some((ten, 1));
    }
    english_unit(first).map(|unit| (unit, 1))
}

fn english_under_1000(words: &[&str]) -> Option<(u64, usize)> {
    let first = *words.first()?;
    let multiplier = if first == "a" {
        Some(1)
    } else {
        english_unit(first)
    };
    if let Some(multiplier) = multiplier
        && words.get(1) == Some(&"hundred")
    {
        let mut value = multiplier * 100;
        let mut at = 2;
        if words.get(at) == Some(&"and") {
            at += 1;
        }
        if at < words.len() {
            let (rest, used) = english_under_100(&words[at..])?;
            value += rest;
            at += used;
        }
        return Some((value, at));
    }
    english_under_100(words)
}

/// The value of the whole number phrase, or `None` when it is not one.
fn english_value(words: &[&str]) -> Option<u64> {
    let mut total = 0;
    let mut at = 0;
    let mut last_scale = None;
    while at < words.len() {
        let (value, used) = english_under_1000(&words[at..])?;
        at += used;
        match words.get(at).and_then(|word| english_scale(word)) {
            Some(scale) => {
                if last_scale.is_some_and(|last| scale >= last) || value > 999 {
                    return None;
                }
                total += value.checked_mul(scale)?;
                last_scale = Some(scale);
                at += 1;
            }
            None if at == words.len() => return total.checked_add(value),
            None => return None,
        }
    }
    (at > 0).then_some(total)
}

/// The longest number phrase the grammar reads. A longer run of single digits is still one number;
/// reading only this many words keeps a long digit run linear.
const GRAMMAR_WORDS: usize = 16;

/// The longest number phrase at the start of `words`.
fn english_prefix(words: &[&str]) -> Option<(u64, usize)> {
    let mut best = None;
    for end in 1..=words.len().min(GRAMMAR_WORDS) {
        if let Some(value) = english_value(&words[..end]) {
            best = Some((value, end));
        }
    }
    best
}

/// The minute of a clock time: a teen or a ten, optionally with a unit, or "oh" and a unit.
fn english_minute(words: &[&str]) -> Option<(u64, usize)> {
    if words.first() == Some(&"oh") {
        let unit = english_unit(words.get(1)?)?;
        return (unit < 10).then_some((unit, 2));
    }
    let first = *words.first()?;
    if english_unit(first).is_some() {
        return None;
    }
    let (value, used) = english_under_100(words)?;
    (value <= 59).then_some((value, used))
}

/// The two-digit value of a year's second part: 10 to 99, never a lone unit.
fn english_two_digit(words: &[&str]) -> Option<(u64, usize)> {
    let first = *words.first()?;
    if english_unit(first).is_some() {
        return None;
    }
    let (value, used) = english_under_100(words)?;
    (10..=99).contains(&value).then_some((value, used))
}

fn english_decade(word: &str) -> Option<u64> {
    let value = english_under_100(&[word])?.0;
    (10..=20).contains(&value).then_some(value)
}

fn english_time(words: &[&str]) -> Option<(usize, String)> {
    let hour = english_under_100(&[words.first()?])?.0;
    if !(1..=12).contains(&hour) {
        return None;
    }
    let (minute, used) = english_minute(&words[1..])?;
    Some((1 + used, format!("{hour}:{minute:02}")))
}

fn english_replacement(words: &[&str]) -> Option<(usize, String)> {
    let first = *words.first()?;
    if let Some(time) = english_time(words) {
        return Some(time);
    }
    if let Some((value, used)) = english_prefix(words) {
        if words.get(used) == Some(&"percent") {
            return Some((used + 1, format!("{}%", grouped(value, ','))));
        }
        if words.get(used) == Some(&"point") {
            let fraction = digit_run(&words[used + 1..], english_unit)?;
            return Some((
                used + 1 + fraction.1,
                format!("{}.{}", grouped(value, ','), fraction.0),
            ));
        }
        if let Some(decade) = english_decade(first)
            && let Some((second, rest)) = english_two_digit(&words[1..])
            && !english_number_word(words.get(1 + rest).copied())
        {
            return Some((1 + rest, (decade * 100 + second).to_string()));
        }
        if let Some((digits, used)) = digit_run(words, english_unit)
            && used >= 2
        {
            return Some((used, digits));
        }
        return Some((used, grouped(value, ',')));
    }
    None
}

/// Whether a word continues an English number phrase.
fn english_number_word(word: Option<&str>) -> bool {
    word.is_some_and(|word| {
        english_unit(word).is_some()
            || english_teen(word).is_some()
            || english_ten(word).is_some()
            || english_scale(word).is_some()
            || matches!(word, "hundred" | "and" | "a" | "point")
    })
}

/// A run of single digits said as words: the digits, and how many words they used.
fn digit_run(words: &[&str], value_of: impl Fn(&str) -> Option<u64>) -> Option<(String, usize)> {
    let mut digits = String::new();
    for word in words {
        let Some(value) = value_of(word).filter(|value| *value < 10) else {
            break;
        };
        digits.push(char::from_digit(u32::try_from(value).ok()?, 10)?);
    }
    let used = digits.len();
    (!digits.is_empty()).then_some((digits, used))
}

/// `value` with thousands separators once it has five digits.
fn grouped(value: u64, separator: char) -> String {
    let digits = value.to_string();
    if value < 10_000 {
        return digits;
    }
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(separator);
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn language(code: &str) -> Option<Language> {
        Language::parse(code).unwrap()
    }

    fn in_language(text: &str, code: &str) -> String {
        format(text, language(code), &[]).text
    }

    fn english(text: &str) -> String {
        in_language(text, "en")
    }

    fn german(text: &str) -> String {
        in_language(text, "de")
    }

    /// The English rule table: (said, delivered). Cases that do not change say what stays.
    fn english_cases() -> Vec<(&'static str, &'static str)> {
        vec![
            ("I have fifteen open issues.", "I have 15 open issues."),
            ("buy two terabyte drives", "buy 2 terabyte drives"),
            ("meet at three thirty", "meet at 3:30"),
            ("meet at three thirty five", "meet at 3:35"),
            ("meet at three oh five", "meet at 3:05"),
            ("version two point five", "version 2.5"),
            ("twenty twenty six", "2026"),
            ("nineteen ninety", "1990"),
            ("twenty twenty", "2020"),
            ("twenty six", "26"),
            ("a hundred and five", "105"),
            ("one hundred", "100"),
            ("one thousand two hundred", "1200"),
            ("twelve thousand five hundred", "12,500"),
            ("one two three four", "1234"),
            ("fifteen percent", "15%"),
            ("fifteen percent, then stop", "15%, then stop"),
            ("five pm", "5 pm"),
            ("zero", "0"),
            ("two drives", "2 drives"),
            ("one drive", "one drive"),
            ("text (two) and [three].", "text (2) and [3]."),
            // Kept as words: pronouns, idioms and ordinals.
            ("the other one", "the other one"),
            ("one of them", "one of them"),
            ("no one", "no one"),
            ("someone", "someone"),
            ("one day", "one day"),
            ("I have one", "I have one"),
            ("the second one", "the second one"),
            ("at once", "at once"),
            ("a couple", "a couple"),
            ("first of all", "first of all"),
            ("the fifteenth", "the fifteenth"),
            ("half past three", "half past three"),
            ("quarter to three", "quarter to three"),
            // A hyphenated cardinal is one number; a hyphenated or multiword ordinal stays words.
            ("twenty-two drives", "22 drives"),
            ("twenty-three", "23"),
            ("twenty second", "twenty second"),
            ("twenty-second", "twenty-second"),
            ("the twenty second of May", "the twenty second of May"),
            ("twenty seconds", "20 seconds"),
            // A pronoun or determiner "one" stays a word, whatever follows it.
            ("the other one is enough", "the other one is enough"),
            ("no one knows", "no one knows"),
            ("a different one is fine", "a different one is fine"),
            (
                "the thinking one, then the fast one",
                "the thinking one, then the fast one",
            ),
            ("one thing I noticed", "one thing I noticed"),
            ("this one and that one", "this one and that one"),
            ("which one do you mean", "which one do you mean"),
            ("One thing first.", "One thing first."),
            ("I talked to one person", "I talked to one person"),
            ("give one to a friend", "give one to a friend"),
            ("Give one to 2FA support.", "Give one to 2FA support."),
            ("Office hours are one to 2pm.", "Office hours are 1 to 2pm."),
            ("Send Cybrex2 to one person.", "Send Cybrex2 to one person."),
            (
                "Use the larger one. To 2 places.",
                "Use the larger one. To 2 places.",
            ),
            ("Pick two. To one friend.", "Pick 2. To one friend."),
            (
                "Who did you give one to? Two people.",
                "Who did you give one to? 2 people.",
            ),
            (
                "What did you add two to? One of them.",
                "What did you add 2 to? One of them.",
            ),
            ("quarter to one", "quarter to one"),
            // "one" still takes digits in a longer number, a range or before a unit.
            ("version one point five", "version 1.5"),
            ("about one to three billion", "about 1 to 3,000,000,000"),
            ("meet at one thirty", "meet at 1:30"),
            ("one percent", "1%"),
            ("twenty one", "21"),
            ("one to two pages", "1 to 2 pages"),
            ("one pm", "1 pm"),
            ("three to one odds", "3 to 1 odds"),
            ("one or two", "one or 2"),
            ("one to a hundred pages", "1 to 100 pages"),
            ("one to 2 pages", "1 to 2 pages"),
            ("two hundred to one odds", "200 to 1 odds"),
            ("from 2 to one", "from 2 to 1"),
        ]
    }

    /// The German rule table: (said, delivered).
    fn german_cases() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "Ich habe fünfzehn offene Tickets.",
                "Ich habe 15 offene Tickets.",
            ),
            ("zwei Komma fünf", "2,5"),
            ("drei Uhr dreißig", "3:30 Uhr"),
            // DIN 5008 clock times: colon, two-digit minutes and "Uhr" after them.
            ("um drei Uhr dreißig", "um 3:30 Uhr"),
            ("um vierzehn Uhr dreißig", "um 14:30 Uhr"),
            ("neun Uhr fünf", "9:05 Uhr"),
            ("um ein Uhr dreißig", "um 1:30 Uhr"),
            ("null Uhr fünfzehn", "0:15 Uhr"),
            ("um vierzehn Uhr", "um 14 Uhr"),
            ("um ein Uhr", "um 1 Uhr"),
            ("um zwei Uhr einundzwanzig", "um 2:21 Uhr"),
            ("eine Uhr zwanzig Euro", "eine Uhr 20 Euro"),
            ("um drei Uhr eine Stunde", "um 3 Uhr eine Stunde"),
            ("drei Uhr eins", "3:01 Uhr"),
            // A recognizer may write some numbers of the phrase as digits.
            (
                "Wir treffen uns um 9 Uhr fünf.",
                "Wir treffen uns um 9:05 Uhr.",
            ),
            ("um neun Uhr 5", "um 9:05 Uhr"),
            ("um 14 Uhr 30", "um 14 Uhr 30"),
            ("um 9 Uhr", "um 9 Uhr"),
            ("um 9 Uhr 75", "um 9 Uhr 75"),
            (
                "Neue Version drei Punkt 10 Punkt eins.",
                "Neue Version 3.10.1.",
            ),
            ("Ubuntu vierundzwanzig Punkt 04", "Ubuntu 24.04"),
            ("Ubuntu 24 Punkt 04", "Ubuntu 24 Punkt 04"),
            ("Version 2.5 Punkt eins", "Version 2.5 Punkt eins"),
            ("Cybrex2 Punkt eins", "Cybrex2 Punkt eins"),
            ("5 Prozent", "5 Prozent"),
            ("um neun Uhr 5G bleibt", "um 9 Uhr 5G bleibt"),
            ("Version drei Punkt 10-12", "Version 3 Punkt 10-12"),
            ("Version eins Punkt neun-null", "Version 1.90"),
            ("um 9 Uhr fünf MEZ", "um 9:05 Uhr MEZ"),
            (
                "Version drei Punkt 10 Punkt eins Beta",
                "Version 3.10.1 Beta",
            ),
            // A number before "Prozent" is a percentage, not the minute.
            ("ab 9 Uhr fünf Prozent Rabatt", "ab 9 Uhr 5 % Rabatt"),
            ("ab neun Uhr fünf Prozent Rabatt", "ab 9 Uhr 5 % Rabatt"),
            // Versions are written with points.
            ("Version zwei Punkt vier", "Version 2.4"),
            ("Version drei Punkt zehn Punkt eins", "Version 3.10.1"),
            ("Version eins Punkt zwei", "Version 1.2"),
            (
                "Version neun Punkt einundzwanzig Punkt zwei",
                "Version 9.21.2",
            ),
            ("um drei Punkt.", "um 3 Punkt."),
            ("Punkt drei Uhr", "Punkt 3 Uhr"),
            // An estimate of two small numbers stays words; two digits are never joined.
            ("in zwei, drei Tagen", "in zwei, drei Tagen"),
            ("in zwei drei Tagen", "in zwei drei Tagen"),
            ("zwei oder drei Tage", "zwei oder drei Tage"),
            ("ein, zwei Tage", "ein, zwei Tage"),
            ("zehn, zwölf Leute", "zehn, zwölf Leute"),
            ("zwei, zwanzig Leute", "2, 20 Leute"),
            ("null oder zwei Treffer", "null oder zwei Treffer"),
            ("elf , zwölf Leute", "elf , zwölf Leute"),
            // Only two numbers that stand alone are an estimate.
            ("zwei oder drei Prozent", "zwei oder drei Prozent"),
            ("ein oder zwei Prozent", "ein oder zwei Prozent"),
            ("Seite zwei, drei und vier", "Seite 2, 3 und 4"),
            ("zwei, drei, vier Tage", "2, 3, 4 Tage"),
            ("vier sieben eins eins, zwei Tage", "4711, 2 Tage"),
            ("vier sieben eins eins", "4711"),
            ("sieben-fünf", "75"),
            ("zweitausendsechsundzwanzig", "2026"),
            ("fünfzehn Prozent", "15 %"),
            ("zwei Laufwerke", "2 Laufwerke"),
            ("dreihundertfünfzig", "350"),
            ("einundzwanzig", "21"),
            ("eintausend", "1000"),
            ("zwölftausendfünfhundert", "12.500"),
            ("eins zwei drei", "123"),
            // Kept as words: pronouns, articles, ordinals and fractions.
            ("ein Laufwerk", "ein Laufwerk"),
            ("einer von ihnen", "einer von ihnen"),
            ("eine Frage", "eine Frage"),
            ("erste", "erste"),
            ("fünfzehnte", "fünfzehnte"),
            ("zweieinhalb", "zweieinhalb"),
            ("halb drei", "halb drei"),
            ("Viertel nach drei", "Viertel nach drei"),
            ("gegen fünf Uhr", "gegen fünf Uhr"),
            ("vor fünf. 2026 geht es los", "vor fünf. 2026 geht es los"),
            ("fünf nach neun. 10:30 Uhr", "fünf nach neun. 10:30 Uhr"),
            ("fünf vor drei", "fünf vor drei"),
            ("zehn nach acht", "zehn nach acht"),
            ("fünf vor halb drei", "fünf vor halb drei"),
            ("fünf Minuten vor drei", "5 Minuten vor drei"),
            ("vor fünfzehn Minuten", "vor 15 Minuten"),
            ("nach fünf Stunden", "nach 5 Stunden"),
            ("nach drei Tagen", "nach 3 Tagen"),
            (
                "Es ist fünf vor drei geht es los.",
                "Es ist fünf vor drei geht es los.",
            ),
            (
                "Erst danach. Fünf vor drei geht es los.",
                "Erst danach. Fünf vor drei geht es los.",
            ),
            ("zehn nach acht fahren wir", "zehn nach acht fahren wir"),
            (
                "Wir spielen fünf gegen fünf auf dem Platz.",
                "Wir spielen 5 gegen 5 auf dem Platz.",
            ),
            ("zehn nach fünfzig Jahren", "10 nach 50 Jahren"),
            ("fünf vor hundert Leuten", "5 vor 100 Leuten"),
            ("Es waren 40 vor zwei Jahren.", "Es waren 40 vor 2 Jahren."),
            (
                "Er stieg auf zwei Komma fünf nach drei Stunden.",
                "Er stieg auf 2,5 nach 3 Stunden.",
            ),
        ]
    }

    #[test]
    fn english_and_german_number_words_become_digits_as_the_rules_say() {
        for (language, convert, cases) in [
            ("English", english as fn(&str) -> String, english_cases()),
            ("German", german, german_cases()),
        ] {
            for (said, expected) in cases {
                assert_eq!(convert(said), expected, "{language}: {said}");
            }
        }
    }

    #[test]
    fn text_in_another_language_is_left_alone_unless_unknown_text_is_plain_english() {
        let unchanged = [("dos tres", "es"), ("dos tres", "fr"), ("fünfzehn", "es")];
        for (said, code) in unchanged {
            assert_eq!(in_language(said, code), said, "{said} in {code}");
        }
        // No hint: ASCII only is English; anything else could be another language.
        assert_eq!(format("dos tres", None, &[]).text, "dos tres");
        assert_eq!(format("I have fifteen", None, &[]).text, "I have 15");
        assert_eq!(
            format("Año dos mil veintiséis", None, &[]).text,
            "Año dos mil veintiséis"
        );
    }

    #[test]
    fn a_word_list_token_is_never_changed() {
        let words = ["Cybrex2".to_owned(), "four terabyte".to_owned()];
        assert_eq!(
            format("Cybrex2 two drives", language("en"), &words).text,
            "Cybrex2 2 drives"
        );
        assert_eq!(
            format("four terabyte two", language("en"), &words).text,
            "four terabyte 2"
        );
        assert_eq!(format("three four", language("en"), &words).text, "3 four");
        let house = ["Haus Drei".to_owned()];
        assert_eq!(
            format("Haus Drei, vier Mieter", language("de"), &house).text,
            "Haus Drei, 4 Mieter"
        );
    }

    #[test]
    fn formatting_a_formatted_text_changes_nothing_and_counts_only_what_it_rewrites() {
        let counted = format("fifteen percent and two drives", language("en"), &[]);
        assert_eq!(counted.text, "15% and 2 drives");
        assert_eq!(counted.rewritten, 2);
        for (_, formatted) in english_cases() {
            let again = format(formatted, language("en"), &[]);
            assert_eq!(again.text, formatted, "{formatted}");
            assert_eq!(again.rewritten, 0, "{formatted}");
        }
        for (_, formatted) in german_cases() {
            let again = format(formatted, language("de"), &[]);
            assert_eq!(again.text, formatted, "{formatted}");
            assert_eq!(again.rewritten, 0, "{formatted}");
        }
    }

    #[test]
    fn a_long_digit_run_become_one_number_and_a_plain_paragraph_is_left_alone() {
        let digits = [
            "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
        ];
        let said: Vec<&str> = (0..40).map(|index| digits[index % 10]).collect();
        let expected: String = (0..40)
            .map(|index| char::from_digit(index % 10, 10).unwrap())
            .collect();
        assert_eq!(english(&said.join(" ")), expected);

        let paragraph = "the quick brown fox jumps over a lazy dog ".repeat(400);
        assert_eq!(english(&paragraph), paragraph);
    }
}
