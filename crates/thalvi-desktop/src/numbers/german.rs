//! The German number grammar: number words, DIN 5008 clock times, versions and estimates.

use std::collections::BTreeSet;

use super::{Form, Word, digit_run, grouped, whitespace_between};

/// Whether the number word at `at` is half of an estimate such as "zwei, drei Tage" or "zwei oder
/// drei Prozent": two numbers up to twelve beside each other, which German writes as words. Both
/// stand alone: neither runs on into a clock time, decimal, version or digit run, is a word-list
/// token, or belongs to a list of three or more ("Seite zwei, drei und vier").
pub(super) fn german_estimate(
    text: &str,
    tokens: &[Word],
    at: usize,
    last: usize,
    protected: &BTreeSet<String>,
) -> bool {
    let suffix = |word: &str| word == "prozent" || german_scale(word).is_some();
    if last != at && !(last == at + 1 && suffix(&tokens[last].lower)) {
        return false;
    }
    let small = |index: usize| {
        tokens.get(index).is_some_and(|word| {
            !protected.contains(&word.lower)
                && german_value(&word.lower).is_some_and(|value| value <= 12)
        })
    };
    // Whether two small numbers are next to each other, or with one of `words` between them.
    let linked = |first: usize, second: usize, words: &[&str]| {
        small(first)
            && small(second)
            && match second.checked_sub(first) {
                Some(1) => matches!(
                    text[tokens[first].end..tokens[second].start].trim(),
                    "" | ","
                ),
                Some(2) => {
                    words.contains(&tokens[first + 1].lower.as_str())
                        && whitespace_between(text, &tokens[first], &tokens[first + 1])
                        && whitespace_between(text, &tokens[first + 1], &tokens[second])
                }
                _ => false,
            }
    };
    let runs_on = |from: usize, to: usize, word: &str| {
        german_continues(word) && whitespace_between(text, &tokens[from], &tokens[to])
    };
    let conjunctions = ["und", "oder"];
    let pair = |first: usize, second: usize| {
        linked(first, second, &["oder"])
            && first.checked_sub(1).is_none_or(|before| {
                !runs_on(before, first, &tokens[before].lower)
                    && !linked(before, first, &conjunctions)
                    && before
                        .checked_sub(1)
                        .is_none_or(|outer| !linked(outer, first, &conjunctions))
            })
            && tokens.get(second + 1).is_none_or(|after| {
                suffix(&after.lower) || !runs_on(second, second + 1, &after.lower)
            })
            && !linked(second, second + 1, &conjunctions)
            && !linked(second, second + 2, &conjunctions)
    };
    let earlier = |distance: usize| {
        at.checked_sub(distance)
            .is_some_and(|first| pair(first, at))
    };
    pair(at, at + 1) || pair(at, at + 2) || earlier(1) || earlier(2)
}

/// Whether a German number phrase may go on with `word`: a number word, or a word that makes a
/// clock time, decimal, percentage or version.
pub(super) fn german_continues(word: &str) -> bool {
    german_value(word).is_some() || matches!(word, "uhr" | "komma" | "prozent" | "punkt")
}

/// A clock hour, or `halb`, that a relative German clock phrase counts towards.
pub(super) fn german_clock_word(word: &str) -> bool {
    word == "halb" || german_value(word).is_some_and(|value| (1..=12).contains(&value))
}

/// Whether the clock hour at `at` follows a spoken minute and "nach" or "vor": "fünf vor drei".
pub(super) fn german_follows_minute(text: &str, tokens: &[Word], at: usize) -> bool {
    at.checked_sub(2).is_some_and(|index| {
        let (minute, relation, hour) = (&tokens[index], &tokens[index + 1], &tokens[at]);
        matches!(relation.lower.as_str(), "nach" | "vor")
            && german_clock_word(&hour.lower)
            && german_digits(&minute.lower).is_none()
            && german_minute(&minute.lower).is_some()
            && whitespace_between(text, minute, relation)
            && whitespace_between(text, relation, hour)
            // A minute that ends a longer number, as in "zwei Komma fünf", is no minute.
            && index.checked_sub(1).is_none_or(|before| {
                let longer = &tokens[before];
                // "Punkt fünf vor zwölf" means exactly; a version has a number before "Punkt".
                let exactly = longer.lower == "punkt"
                    && before.checked_sub(1).is_none_or(|outer| {
                        let number = &tokens[outer];
                        !(whitespace_between(text, number, longer)
                            && german_version_part(&number.lower).is_some())
                    });
                exactly
                    || !(whitespace_between(text, longer, minute)
                        && german_continues(&longer.lower))
            })
    })
}

const GERMAN_WORDS: [(&str, u64); 39] = [
    ("null", 0),
    ("eins", 1),
    ("ein", 1),
    ("eine", 1),
    ("einer", 1),
    ("eines", 1),
    ("einem", 1),
    ("zwei", 2),
    ("drei", 3),
    ("vier", 4),
    ("fünf", 5),
    ("sechs", 6),
    ("sieben", 7),
    ("acht", 8),
    ("neun", 9),
    ("zehn", 10),
    ("elf", 11),
    ("zwölf", 12),
    ("dreizehn", 13),
    ("vierzehn", 14),
    ("fünfzehn", 15),
    ("sechzehn", 16),
    ("siebzehn", 17),
    ("achtzehn", 18),
    ("neunzehn", 19),
    ("zwanzig", 20),
    ("dreißig", 30),
    ("vierzig", 40),
    ("fünfzig", 50),
    ("sechzig", 60),
    ("siebzig", 70),
    ("achtzig", 80),
    ("neunzig", 90),
    ("hundert", 100),
    ("tausend", 1000),
    ("million", 1_000_000),
    ("millionen", 1_000_000),
    ("milliarde", 1_000_000_000),
    ("milliarden", 1_000_000_000),
];

fn german_word(word: &str) -> Option<u64> {
    GERMAN_WORDS
        .iter()
        .find_map(|(known, value)| (*known == word).then_some(*value))
}

/// A scale word that stands as its own word after a number, as "Million" and "Milliarde" do,
/// unlike "hundert" and "tausend", which are parts of compound number words.
fn german_scale(word: &str) -> Option<u64> {
    german_word(word).filter(|value| *value >= 1_000_000)
}

fn german_below_100(word: &str) -> Option<u64> {
    if let Some(value) = german_word(word) {
        return Some(value);
    }
    let (unit, ten) = word.split_once("und")?;
    let unit = german_word(unit)?;
    let ten = german_word(ten)?;
    (unit < 10 && (20..=90).contains(&ten) && ten % 10 == 0).then_some(unit + ten)
}

fn german_below_1000(word: &str) -> Option<u64> {
    if let Some((hundreds, rest)) = word.split_once("hundert") {
        let hundreds = if hundreds.is_empty() {
            1
        } else {
            german_below_100(hundreds).filter(|value| *value < 10)?
        };
        let rest = if rest.is_empty() {
            0
        } else {
            german_below_100(rest)?
        };
        return hundreds.checked_mul(100)?.checked_add(rest);
    }
    german_below_100(word)
}

pub(super) fn german_value(word: &str) -> Option<u64> {
    if let Some(value) = german_word(word).filter(|value| *value >= 1000) {
        return Some(value);
    }
    if let Some((left, right)) = word.split_once("tausend") {
        let left = if left.is_empty() {
            1
        } else {
            german_below_1000(left)?
        };
        let right = if right.is_empty() {
            0
        } else {
            german_below_1000(right)?
        };
        return left.checked_mul(1000)?.checked_add(right);
    }
    german_below_1000(word)
}

fn german_minute(word: &str) -> Option<u64> {
    let value = german_part(word)?;
    (value <= 59).then_some(value)
}

/// One number of a clock time or version: digits, a number word, or "eins" but never an article.
pub(super) fn german_part(word: &str) -> Option<u64> {
    (word == "eins")
        .then_some(1)
        .or_else(|| german_cardinal(word))
}

pub(super) fn german_replacement(words: &[&str], form: Form) -> Option<(usize, String)> {
    let first = *words.first()?;
    if form == Form::Reference {
        return german_version(words)
            .or_else(|| german_percentage(words))
            .or_else(|| german_joined(words));
    }
    // A scale word with no whole number before it stays a word: "Millionen von Menschen", and
    // after a decimal or digits the recognizer wrote ("1,5 Millionen", "2 Millionen").
    if german_scale(first).is_some() {
        return None;
    }
    if let Some(digits) = german_hyphen_digits(first) {
        return Some((1, digits));
    }
    // Two digit words are two numbers ("zwei drei Tage"); a longer run is one ("vier sieben eins").
    if let Some((digits, used)) = digit_run(words, german_unit)
        && used >= 3
    {
        return Some((used, digits));
    }
    // DIN 5008: "14:30 Uhr". "ein Uhr" is the hour; "eine Uhr" is a clock. Digits alone were
    // written by the recognizer and stay; a number before "Prozent" is a percentage, and one
    // before a scale word an amount.
    if let [hour_word, "uhr", minute_word, rest @ ..] = words
        && let Some(hour) = (*hour_word == "ein")
            .then_some(1)
            .or_else(|| german_cardinal(hour_word))
        && hour <= 23
        && let Some(minute) = german_minute(minute_word)
        && !(german_digits(hour_word).is_some() && german_digits(minute_word).is_some())
        && rest
            .first()
            .is_none_or(|next| *next != "prozent" && german_scale(next).is_none())
    {
        return Some((3, format!("{hour}:{minute:02} Uhr")));
    }
    if let ["ein", "uhr", ..] = words {
        return Some((1, "1".to_owned()));
    }
    if let Some(version) = german_version(words) {
        return Some(version);
    }
    // A decimal is one number and keeps a scale word after it as a word: "eins Komma fünf
    // Millionen" is "1,5 Millionen". An article is about the mark ("Füge ein Komma ein"), except
    // "ein" with a scale word after the decimal.
    if let [number, "komma", rest @ ..] = words
        && let Some(value) = german_value(number)
    {
        let (fraction, used) = german_fraction(rest)?;
        let scaled = rest
            .get(used)
            .is_some_and(|next| german_scale(next).is_some());
        if german_keeps_word(number) && *number != "eins" && !(*number == "ein" && scaled) {
            return None;
        }
        return Some((2 + used, format!("{},{}", grouped(value, '.'), fraction)));
    }
    if let Some(scaled) = german_scaled(words) {
        return Some(scaled);
    }
    if german_keeps_word(first) {
        return None;
    }
    if let Some(percentage) = german_percentage(words) {
        return Some(percentage);
    }
    german_value(first).map(|value| (1, grouped(value, '.')))
}

/// A run of digits preserves leading zeroes. A single number below a hundred can also give the
/// fraction ("Komma fünfundzwanzig").
pub(super) fn german_fraction(words: &[&str]) -> Option<(String, usize)> {
    digit_run(words, german_unit).or_else(|| {
        let first = words.first()?;
        if german_scale(first).is_some() {
            return None;
        }
        let fraction = german_version_part(first)?;
        if german_value(first).is_some_and(|value| value >= 100) {
            return None;
        }
        Some((fraction, 1))
    })
}

fn german_percentage(words: &[&str]) -> Option<(usize, String)> {
    let [number, "prozent", ..] = words else {
        return None;
    };
    let value = german_value(number)?;
    Some((2, format!("{} %", grouped(value, '.'))))
}

/// A whole number before a scale word as one number, with the smaller parts after the scale word
/// belonging to it: "zwei Millionen" is 2.000.000, "zwei Millionen dreihunderttausend" is
/// 2.300.000 and "drei Milliarden zwei Millionen" is 3.002.000.000. One part without a scale
/// word completes the number, and "tausend" after a part below 1000 still reads as thousands
/// when the recognizer split a compound ("dreihundert tausend"). An article after the scale word
/// starts a new phrase ("für zwei Millionen ein Haus"), unless a scale word follows and makes
/// it a number ("drei Milliarden eine Million"). So does a part below 1000 that is a percentage,
/// clock time, decimal or version; "dreihunderttausend Komma fünf" is still the amount. Digits
/// the recognizer wrote are no number word, so "2 Millionen" keeps the scale word as a word.
fn german_scaled(words: &[&str]) -> Option<(usize, String)> {
    let number = german_value(words.first()?)?;
    let scale = german_scale(words.get(1)?)?;
    let mut total = number.checked_mul(scale)?;
    let mut last_scale = scale;
    let mut used = 2;
    while let Some(&word) = words.get(used) {
        let Some(value) = german_value(word) else {
            break;
        };
        if value == 0 || (value < 1000 && german_starts_phrase(&words[used..])) {
            break;
        }
        let scale = words
            .get(used + 1)
            .and_then(|next| german_scale(next).or((*next == "tausend").then_some(1000)));
        if scale.is_none() && word != "eins" && german_keeps_word(word) {
            break;
        }
        let part = value.checked_mul(scale.unwrap_or(1))?;
        if part >= last_scale || (scale.is_some() && value > 999) {
            break;
        }
        total = total.checked_add(part)?;
        last_scale = scale.unwrap_or(1);
        used += if scale.is_some() { 2 } else { 1 };
    }
    Some((used, grouped(total, '.')))
}

/// Whether the number word that starts `words` is a percentage, clock time, decimal or version of
/// its own, not the end of the amount before it: "eine Million fünf Prozent". A "Komma" or
/// "Punkt" with no number after it is only punctuation.
fn german_starts_phrase(words: &[&str]) -> bool {
    match words {
        [_, "prozent" | "uhr", ..] => true,
        [_, "komma", rest @ ..] => {
            german_fraction(rest).is_some()
                || rest.first().is_some_and(|word| german_part(word).is_some())
        }
        _ => german_version(words).is_some(),
    }
}

/// The digits of a reference: one value, or numbers under a hundred said in a row, so
/// "elf fünfundneunzig" is 1195.
fn german_joined(words: &[&str]) -> Option<(usize, String)> {
    let mut digits = String::new();
    let mut used = 0;
    for word in words {
        if let Some(code) = german_hyphen_digits(word) {
            digits.push_str(&code);
        } else if *word != "eins" && german_keeps_word(word) {
            break;
        } else if let Some(value) = german_value(word).or_else(|| german_hundreds(word))
            && (used == 0 || value < 100)
        {
            digits.push_str(&value.to_string());
            if value >= 100 {
                return Some((1, digits));
            }
        } else {
            break;
        }
        used += 1;
    }
    (used > 0).then_some((used, digits))
}

/// A number said in hundreds from ten up, as in "elfhundertfünfundneunzig". Prose keeps it as
/// words.
pub(super) fn german_hundreds(word: &str) -> Option<u64> {
    let (hundreds, rest) = word.split_once("hundert")?;
    let hundreds = german_below_100(hundreds).filter(|value| (10..100).contains(value))?;
    let rest = if rest.is_empty() {
        0
    } else {
        german_below_100(rest).filter(|value| *value < 100)?
    };
    Some(hundreds * 100 + rest)
}

/// A version said with "Punkt" between its numbers: "drei Punkt zehn Punkt eins" is "3.10.1".
/// A version of digits alone was written by the recognizer and stays.
fn german_version(words: &[&str]) -> Option<(usize, String)> {
    let first = words.first()?;
    let mut version = german_version_part(first)?;
    let mut spoken = german_digits(first).is_none();
    let mut used = 1;
    while let ["punkt", next, ..] = &words[used..]
        && let Some(part) = german_version_part(next)
    {
        version.push('.');
        version.push_str(&part);
        spoken |= german_digits(next).is_none();
        used += 2;
    }
    (used > 1 && spoken).then_some((used, version))
}

/// One number of a version, with digits kept as written so "24 Punkt 04" is "24.04", or a spoken
/// digit code such as "neun-null".
pub(super) fn german_version_part(word: &str) -> Option<String> {
    if let Some(digits) = german_hyphen_digits(word) {
        return Some(digits);
    }
    let value = german_part(word)?;
    Some(if german_digits(word).is_some() {
        word.to_owned()
    } else {
        value.to_string()
    })
}

/// The value of a number word that is not kept as a word, or of digits.
fn german_cardinal(word: &str) -> Option<u64> {
    if german_keeps_word(word) {
        return None;
    }
    german_value(word).or_else(|| german_digits(word))
}

/// The value of a token of digits the recognizer wrote in place of a number word. A token with a
/// point, comma or colon in it is a number already written out, so it has none.
pub(super) fn german_digits(word: &str) -> Option<u64> {
    word.parse().ok()
}

/// Single digit words joined by hyphens, as a recognizer writes a spoken code: "sieben-fünf".
pub(super) fn german_hyphen_digits(word: &str) -> Option<String> {
    let mut digits = String::new();
    for part in word.split('-') {
        digits.push(char::from_digit(
            u32::try_from(german_unit(part)?).ok()?,
            10,
        )?);
    }
    (digits.len() >= 2).then_some(digits)
}

/// The standalone German words kept as words: articles, pronouns, ordinals and fractions,
/// whose spellings are not number compounds this rule knows.
fn german_keeps_word(word: &str) -> bool {
    matches!(word, "ein" | "eine" | "einer" | "eines" | "einem" | "eins")
}

pub(super) fn german_unit(word: &str) -> Option<u64> {
    if word != "eins" && german_keeps_word(word) {
        return None;
    }
    german_word(word).filter(|value| *value < 10)
}
