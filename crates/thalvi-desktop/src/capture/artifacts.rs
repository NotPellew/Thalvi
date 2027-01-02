//! Tells words from the noise a recognizer writes: punctuation, `[noise]` marks and filler sounds.

/// The most characters between the delimiters of an artifact such as `[noise]`.
const ARTIFACT_BODY_MAX: usize = 32;

pub(super) fn is_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '.' | '!' | '?' | ',' | ';' | ':')
}

/// Whether `transcript` holds words, not only punctuation or one or two artifacts such as
/// `[noise]` or `uh`.
#[must_use]
pub fn has_words(transcript: &str) -> bool {
    let chars: Vec<char> = transcript.chars().collect();
    !chars.iter().all(|c| is_separator(*c)) && !artifacts_to_end(&chars, 1, 2)
}

/// Whether `chars` is only separators and `min..=max` artifacts, each followed by separators.
pub(super) fn artifacts_to_end(chars: &[char], min: usize, max: usize) -> bool {
    let skipped = chars.iter().take_while(|c| is_separator(**c)).count();
    let rest = &chars[skipped..];
    if rest.is_empty() {
        return min == 0;
    }
    max > 0
        && artifact_lengths(rest)
            .into_iter()
            .any(|len| artifacts_to_end(&rest[len..], min.saturating_sub(1), max - 1))
}

/// The lengths, as far as they can matter to what follows, of the artifacts that `rest` starts
/// with: `[noise]`, `(breathing)`, `<|nospeech|>`, and the filler sounds uh, um, hm, mh, ah and erm.
fn artifact_lengths(rest: &[char]) -> Vec<usize> {
    let mut lengths = Vec::new();
    delimited(rest, "[", "]", ['[', ']'], &mut lengths);
    delimited(rest, "(", ")", ['(', ')'], &mut lengths);
    delimited(rest, "<|", "|>", ['<', '>'], &mut lengths);
    for filler in ["uh", "um", "hm", "mh", "ah", "erm"] {
        filler_runs(rest, filler, &mut lengths);
    }
    lengths
}

fn starts_with(chars: &[char], pattern: &str) -> bool {
    chars.len() >= pattern.len() && chars.iter().zip(pattern.chars()).all(|(a, b)| *a == b)
}

fn delimited(rest: &[char], open: &str, close: &str, banned: [char; 2], out: &mut Vec<usize>) {
    if !starts_with(rest, open) {
        return;
    }
    let body = &rest[open.len()..];
    for count in 1..=ARTIFACT_BODY_MAX {
        match body.get(count - 1) {
            Some(c) if !banned.contains(c) && !matches!(c, '\r' | '\n') => {}
            _ => return,
        }
        if starts_with(&body[count..], close) {
            out.push(open.len() + count + close.len());
        }
    }
}

/// Lengths of `rest`'s prefixes made of one or more repeats of each letter of `letters` in turn.
///
/// The last letter's run counts once and whole, not at every length between: what a shorter cut
/// leaves starts with the same letter, and a filler takes any number of it. Trying them all would
/// take time with the square of the run.
fn filler_runs(rest: &[char], letters: &str, out: &mut Vec<usize>) {
    let mut used = 0;
    let mut run = 0;
    for letter in letters.chars() {
        run = rest[used..]
            .iter()
            .take_while(|c| c.eq_ignore_ascii_case(&letter))
            .count();
        if run == 0 {
            return;
        }
        used += run;
    }
    out.push(used);
    if run > 1 {
        out.push(used - run + 1);
    }
}
