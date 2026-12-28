//! Formats the number words of a delivered dictation as digits, without a model call.

use std::collections::BTreeSet;
use std::ops::Range;

use crate::secondary::Language;

mod german;

use german::{
    german_clock_word, german_continues, german_digits, german_estimate, german_follows_minute,
    german_fraction, german_hundreds, german_hyphen_digits, german_part, german_replacement,
    german_unit, german_value, german_version_part,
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

/// How a number phrase is read: as prose, or as the reference after a spoken `#`, which is never
/// a time, a year or grouped.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Prose,
    Reference,
}

/// `text` with the number words in `language` written as digits, leaving every token of `words`
/// (the word list) as it was said. `None` formats only plain English: ASCII text.
#[must_use]
pub fn format(text: &str, language: Option<Language>, words: &[String]) -> Formatted {
    Grammar::new(language, words, text.is_ascii()).format(text, &[])
}

/// The number rules for one dictation.
pub(crate) struct Grammar {
    tongue: Tongue,
    protected: BTreeSet<String>,
}

impl Grammar {
    /// `source_is_ascii` is whether the text was plain ASCII before any correction.
    pub(crate) fn new(language: Option<Language>, words: &[String], source_is_ascii: bool) -> Self {
        Self {
            tongue: match language.map(Language::code) {
                Some("en") => Tongue::English,
                Some("de") => Tongue::German,
                None if source_is_ascii => Tongue::English,
                Some(_) | None => Tongue::Other,
            },
            protected: protected_words(words),
        }
    }

    /// Formats the source spans between corrections. An inserted span is opaque to the grammar.
    pub(crate) fn format(&self, text: &str, spans: &[Range<usize>]) -> Formatted {
        if matches!(self.tongue, Tongue::Other) {
            return Formatted {
                text: text.to_owned(),
                rewritten: 0,
            };
        }
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        let mut rewritten = 0;
        for span in spans {
            rewritten += write_numbers(
                &text[copied..span.start],
                self.tongue,
                &self.protected,
                &mut out,
            );
            out.push_str(&text[span.start..span.end]);
            copied = span.end;
        }
        rewritten += write_numbers(&text[copied..], self.tongue, &self.protected, &mut out);
        Formatted {
            text: out,
            rewritten,
        }
    }

    /// The number `text` starts with as a reference such as an issue number, and where it ends.
    /// Digits the recognizer wrote count in every language.
    pub(crate) fn reference(&self, text: &str) -> Option<(usize, String)> {
        // The German tokens include runs of digits.
        let tokens = tokenize(text, Tongue::German);
        let first = tokens.first().filter(|word| word.start == 0)?;
        if let Some((end, digits)) = replacement(
            text,
            &tokens,
            0,
            self.tongue,
            &self.protected,
            Form::Reference,
        ) {
            return Some((tokens[end - 1].end, digits));
        }
        (first
            .lower
            .starts_with(|character: char| character.is_ascii_digit())
            && stands_alone(text, first))
        .then(|| (first.end, ungrouped(&first.lower)))
    }
}

/// Written digits without thousands separators or the colon of a time. Other points and commas
/// stay: "2.5".
fn ungrouped(digits: &str) -> String {
    let mut groups = digits.split([',', '.']);
    if groups.next().is_some_and(|first| first.len() <= 3) && groups.all(|group| group.len() == 3) {
        digits.replace([',', '.', ':'], "")
    } else {
        digits.replace(':', "")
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
        match replacement(text, &tokens, at, tongue, protected, Form::Prose) {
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
    form: Form,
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
        Tongue::English => english_replacement(&lower, form)?,
        Tongue::German => german_replacement(&lower, form)?,
        Tongue::Other => return None,
    };
    let last = at + used.checked_sub(1)?;
    if form == Form::Prose && kept_in_context(tongue, text, tokens, at, last, protected) {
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
    // "twenty second" is an ordinal, so its first word stays; "twenty seconds" is a unit. After a
    // reference only a ten, hundred or scale joins an ordinal: "#5 first" is two things.
    let joins_ordinal = |word: &str| {
        form == Form::Prose
            || english_ten(word).is_some()
            || word == "hundred"
            || english_scale(word).is_some()
    };
    if matches!(tongue, Tongue::English)
        && joins_ordinal(&tokens[last].lower)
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
    if after_unreadable_decimal(tongue, text, tokens, at, last, before) {
        return true;
    }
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
            // An hour that runs on into a decimal or percentage is that number, not an hour.
            let minute_before = at == last && german_follows_minute(text, tokens, at);
            german_estimate(text, tokens, at, last, protected)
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

/// Whether the phrase starting at `at` follows a decimal word after a spoken number and cannot be
/// read as a fraction, so both sides of the decimal stay words.
fn after_unreadable_decimal(
    tongue: Tongue,
    text: &str,
    tokens: &[Word],
    at: usize,
    last: usize,
    before: Option<&str>,
) -> bool {
    if at < 2
        || !whitespace_between(text, &tokens[at - 2], &tokens[at - 1])
        || !whitespace_between(text, &tokens[at - 1], &tokens[at])
    {
        return false;
    }
    let unreadable = |readable: fn(&[&str]) -> Option<(String, usize)>| {
        let phrase: Vec<&str> = tokens[at..=last]
            .iter()
            .map(|word| word.lower.as_str())
            .collect();
        readable(&phrase).is_none()
    };
    match tongue {
        Tongue::English => {
            tokens[at - 1].lower == "point"
                && before.is_some_and(|word| {
                    word != "a"
                        && (english_starts_number(word)
                            || word == "hundred"
                            || english_scale(word).is_some())
                })
                && unreadable(english_fraction)
        }
        Tongue::German => {
            tokens[at - 1].lower == "komma"
                && before.is_some_and(|word| german_part(word).is_some())
                && unreadable(german_fraction)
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
                || german_hundreds(word).is_some()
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
        let hundreds = multiplier * 100;
        if words.len() == 2 {
            return Some((hundreds, 2));
        }
        // An "and" belongs to this number only when a number below 100 follows it.
        if words[2] == "and" {
            return match english_under_100(&words[3..]) {
                Some((value, used)) => Some((hundreds + value, 3 + used)),
                None => Some((hundreds, 2)),
            };
        }
        return match english_under_100(&words[2..]) {
            Some((value, used)) => Some((hundreds + value, 2 + used)),
            None => Some((hundreds, 2)),
        };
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
                if words.get(at) == Some(&"and") {
                    if at + 1 >= words.len() {
                        return None;
                    }
                    at += 1;
                }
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
            if words[..end].contains(&"and")
                && words
                    .get(end)
                    .is_some_and(|next| *next == "hundred" || english_scale(next).is_some())
            {
                continue;
            }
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

fn english_replacement(words: &[&str], form: Form) -> Option<(usize, String)> {
    let first = *words.first()?;
    if form == Form::Prose
        && let Some(time) = english_time(words)
    {
        return Some(time);
    }
    let (value, used) = english_prefix(words)?;
    let written = match form {
        Form::Prose => grouped(value, ','),
        Form::Reference => value.to_string(),
    };
    if words.get(used) == Some(&"percent") {
        return Some((used + 1, format!("{written}%")));
    }
    if words.get(used) == Some(&"point") {
        match english_fraction(&words[used + 1..]) {
            Some((fraction, digits)) => {
                return Some((used + 1 + digits, format!("{written}.{fraction}")));
            }
            None if form == Form::Prose => return None,
            // "hashtag five point out": the reference ends before "point".
            None => {}
        }
    }
    if form == Form::Reference {
        let one_value = words[..used]
            .iter()
            .any(|word| *word == "hundred" || english_scale(word).is_some());
        return if one_value {
            Some((used, written))
        } else {
            english_hundreds(words).or_else(|| english_joined(words))
        };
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
    Some((used, written))
}

/// The number at the start of `words` in digits, said in English or German or already written, and
/// how many words it used. "point" and "Punkt" are a decimal point, "oh five" is 05, "oh" and "o"
/// after the point are 0, and thousands separators are left out.
pub(crate) fn spoken_number(words: &[&str]) -> Option<(String, usize)> {
    let whole = |words: &[&str]| {
        let first = *words.first()?;
        if first.starts_with(|character: char| character.is_ascii_digit())
            && first
                .split(['.', ','])
                .all(|part| part.parse::<u64>().is_ok())
        {
            return Some((first.to_owned(), 1));
        }
        if first == "oh" {
            return Some((format!("0{}", english_unit(words.get(1)?)?), 2));
        }
        english_hundreds(words)
            .map(|(used, digits)| (digits, used))
            .or_else(|| {
                let (value, used) = english_prefix(words)?;
                Some((value.to_string(), used))
            })
            .or_else(|| Some((german_version_part(first)?, 1)))
            .or_else(|| Some((german_hundreds(first)?.to_string(), 1)))
    };
    let (mut number, mut used) = whole(words)?;
    while let ["point" | "punkt", rest @ ..] = &words[used..]
        && let Some((fraction, digits)) = digit_run(rest, |word| match word {
            "oh" | "o" => Some(0),
            _ => english_unit(word).or_else(|| german_unit(word)),
        })
        .or_else(|| whole(rest))
    {
        number.push('.');
        number.push_str(&fraction);
        used += 1 + digits;
    }
    Some((ungrouped(&number), used))
}

/// A number said in hundreds from ten up: "twelve hundred and five" is 1205.
fn english_hundreds(words: &[&str]) -> Option<(usize, String)> {
    let (hundreds, used) = english_two_digit(words)?;
    let rest = words[used..].strip_prefix(&["hundred"])?;
    let and = usize::from(rest.first() == Some(&"and"));
    let (value, used) = match english_under_100(&rest[and..]) {
        Some((value, more)) => (value, used + 1 + and + more),
        None => (0, used + 1),
    };
    Some((used, (hundreds * 100 + value).to_string()))
}

/// The digits of numbers under a hundred said in a row: "eleven ninety five" is 1195 and
/// "three oh five" is 305.
fn english_joined(words: &[&str]) -> Option<(usize, String)> {
    let mut digits = String::new();
    let mut at = 0;
    loop {
        let zeros = words[at..].iter().take_while(|word| **word == "oh").count();
        let Some((value, used)) = english_under_100(&words[at + zeros..]) else {
            break;
        };
        digits.push_str(&"0".repeat(zeros));
        digits.push_str(&value.to_string());
        at += zeros + used;
    }
    (at > 0).then_some((at, digits))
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

/// The digits after an English "point": single digits with "oh" as 0, or a number below 100
/// written as its digits.
fn english_fraction(words: &[&str]) -> Option<(String, usize)> {
    if let Some((digits, used)) = digit_run(words, |word| match word {
        "oh" => Some(0),
        _ => english_unit(word),
    }) {
        return Some((digits, used));
    }
    let (value, used) = english_under_100(words)?;
    Some((value.to_string(), used))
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
mod tests;
