//! Turns settled English and German spoken commands into punctuation and layout.

use std::borrow::Cow;
use std::iter::Peekable;
use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

use crate::numbers::Grammar;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Options {
    pub(crate) formatting: bool,
    pub(crate) symbols: bool,
}

impl Options {
    pub(crate) fn enabled(self) -> bool {
        self.formatting || self.symbols
    }
}

struct Mark {
    text: Cow<'static, str>,
    space_before: bool,
    space_after: bool,
}

impl Mark {
    const fn prefix(text: &'static str) -> Self {
        Self {
            text: Cow::Borrowed(text),
            space_before: true,
            space_after: false,
        }
    }

    const fn suffix(text: &'static str) -> Self {
        Self {
            text: Cow::Borrowed(text),
            space_before: false,
            space_after: true,
        }
    }

    const fn joined(text: &'static str) -> Self {
        Self {
            text: Cow::Borrowed(text),
            space_before: false,
            space_after: false,
        }
    }
}

const OPEN_QUOTE: Mark = Mark::prefix("\"");
const CLOSE_QUOTE: Mark = Mark::suffix("\"");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quote {
    English,
    German,
}

enum Command {
    Insert(Mark),
    Open(Quote),
    Close(Quote),
}

struct Edit {
    range: Range<usize>,
    mark: Mark,
}

/// Rewrites commands, carrying opaque replacement ranges to their new byte offsets. A hashtag
/// directly before a number needs no option: together they are one reference, "#1195".
pub(crate) fn format(
    text: String,
    protected: Vec<Range<usize>>,
    options: Options,
    numbers: &Grammar,
) -> (String, Vec<Range<usize>>) {
    let edits = find_edits(&text, &protected, options, numbers);
    if edits.is_empty() {
        return (text, protected);
    }
    render(&text, protected, edits)
}

fn find_edits(
    text: &str,
    protected: &[Range<usize>],
    options: Options,
    numbers: &Grammar,
) -> Vec<Edit> {
    let mut edits = Vec::new();
    let mut words = text.unicode_word_indices().enumerate().peekable();
    let mut opening = None;
    while let Some((index, (start, word))) = words.next() {
        let end = start + word.len();
        let span_index = protected.partition_point(|span| span.end <= start);
        let ceiling = protected
            .get(span_index)
            .map_or(text.len(), |span| span.start);
        if end > ceiling {
            continue;
        }
        let word = lower(word);
        if let Some((length, digits)) = numbered_hashtag(&text[start..ceiling], &word, numbers) {
            let end = start + length;
            edits.push(Edit {
                range: start..end,
                mark: Mark {
                    text: Cow::Owned(format!("#{digits}")),
                    ..Mark::prefix("#")
                },
            });
            while words.next_if(|&(_, (at, _))| at < end).is_some() {}
            continue;
        }
        let pair = words.peek().and_then(|&(_, (at, following))| {
            let pair_end = at + following.len();
            if pair_end > ceiling {
                return None;
            }
            command_pair(&word, &lower(following), &text[end..at], options)
                .map(|command| (command, pair_end))
        });
        let (command, end) = if let Some(pair) = pair {
            words.next();
            pair
        } else if let Some(command) = command_single(&word, options) {
            (command, end)
        } else {
            continue;
        };
        let range = with_trivia(text, protected, span_index, start..end);
        match command {
            Command::Insert(mark) => edits.push(Edit { range, mark }),
            Command::Open(kind) => opening = Some((kind, index + 1, range)),
            Command::Close(kind) => {
                if opening.as_ref().is_some_and(|(known, _, _)| *known == kind)
                    && let Some((_, after_open, start)) = opening.take()
                    && after_open < index
                {
                    edits.push(Edit {
                        range: start,
                        mark: OPEN_QUOTE,
                    });
                    edits.push(Edit {
                        range,
                        mark: CLOSE_QUOTE,
                    });
                }
            }
        }
    }
    edits.sort_unstable_by_key(|edit| edit.range.start);
    edits
}

/// The length and digits of a hashtag and the number directly after it, at the start of `text`,
/// whose first word is `word`. A comma or colon between them is the recognizer's; the end of a
/// sentence separates them.
fn numbered_hashtag(text: &str, word: &str, numbers: &Grammar) -> Option<(usize, String)> {
    let after = match word {
        "hashtag" => &text[word.len()..],
        "hash" => {
            let sign = text[word.len()..].trim_start_matches(char::is_whitespace);
            let (_, second) = sign
                .unicode_word_indices()
                .next()
                .filter(|(at, _)| *at == 0)?;
            (lower(second) == "sign").then(|| &sign[second.len()..])?
        }
        _ => return None,
    };
    let number = after.trim_start_matches(|character: char| {
        character.is_whitespace() || matches!(character, ',' | ':' | ';')
    });
    let (end, digits) = numbers.reference(number)?;
    Some((text.len() - number.len() + end, digits))
}

fn lower(word: &str) -> Cow<'_, str> {
    if word.chars().any(char::is_uppercase) {
        Cow::Owned(word.to_lowercase())
    } else {
        Cow::Borrowed(word)
    }
}

fn command_pair(first: &str, second: &str, gap: &str, options: Options) -> Option<Command> {
    if options.symbols && (first, second, gap) == ("at", "zeichen", "-") {
        return Some(Command::Insert(Mark::prefix("@")));
    }
    if !gap.chars().all(char::is_whitespace) {
        return None;
    }
    let mark = match (first, second) {
        ("new", "line") | ("line", "break") | ("neue", "zeile") if options.formatting => {
            Mark::joined("\n")
        }
        ("new", "paragraph") | ("neuer", "absatz") if options.formatting => Mark::joined("\n\n"),
        ("open", "quote") | ("anführungszeichen", "auf") if options.formatting => OPEN_QUOTE,
        ("close", "quote") | ("anführungszeichen", "zu") if options.formatting => CLOSE_QUOTE,
        ("zitat", "ende") if options.formatting => return Some(Command::Close(Quote::German)),
        ("hash", "sign") if options.symbols => Mark::prefix("#"),
        ("at", "sign") if options.symbols => Mark::prefix("@"),
        _ => return None,
    };
    Some(Command::Insert(mark))
}

fn command_single(word: &str, options: Options) -> Option<Command> {
    let mark = match word {
        "zeilenumbruch" if options.formatting => Mark::joined("\n"),
        "quote" if options.formatting => return Some(Command::Open(Quote::English)),
        "unquote" if options.formatting => return Some(Command::Close(Quote::English)),
        "zitat" if options.formatting => return Some(Command::Open(Quote::German)),
        "comma" | "komma" if options.symbols => Mark::suffix(","),
        "colon" | "doppelpunkt" if options.symbols => Mark::suffix(":"),
        "semicolon" | "semikolon" if options.symbols => Mark::suffix(";"),
        "hashtag" if options.symbols => Mark::prefix("#"),
        "underscore" | "unterstrich" if options.symbols => Mark::joined("_"),
        "hyphen" | "bindestrich" if options.symbols => Mark::joined("-"),
        "slash" | "schrägstrich" if options.symbols => Mark::joined("/"),
        _ => return None,
    };
    Some(Command::Insert(mark))
}

fn with_trivia(
    text: &str,
    protected: &[Range<usize>],
    span_index: usize,
    range: Range<usize>,
) -> Range<usize> {
    const PUNCTUATION: [char; 6] = ['.', ',', ':', ';', '!', '?'];
    let floor = protected[..span_index].last().map_or(0, |span| span.end);
    let ceiling = protected
        .get(span_index)
        .map_or(text.len(), |span| span.start);
    // A sentence ending before the command belongs to what came before it.
    let before = text[floor..range.start]
        .trim_end_matches(char::is_whitespace)
        .trim_end_matches([',', ':', ';'])
        .trim_end_matches(char::is_whitespace);
    let mut after = text[range.end..ceiling]
        .trim_start_matches(PUNCTUATION)
        .trim_start_matches(char::is_whitespace);
    // A separated mark is noise only if it is not attached to the next token.
    while !after.is_empty() {
        let next = after.trim_start_matches(PUNCTUATION);
        if !(next.is_empty() || next.starts_with(char::is_whitespace)) {
            break;
        }
        after = next.trim_start_matches(char::is_whitespace);
    }
    (floor + before.len())..(ceiling - after.len())
}

struct Output<'a> {
    text: String,
    protected: Vec<Range<usize>>,
    source: &'a str,
    spans: Peekable<std::vec::IntoIter<Range<usize>>>,
}

impl Output<'_> {
    fn copy(&mut self, range: Range<usize>, space: bool) {
        let Range { start, end } = range;
        let chunk = &self.source[start..end];
        if space && !chunk.is_empty() && !chunk.starts_with(right_attached) {
            self.text.push(' ');
        }
        let offset = self.text.len();
        while let Some(span) = self.spans.next_if(|span| span.start < end) {
            self.protected
                .push(offset + (span.start - start)..offset + (span.end - start));
        }
        self.text.push_str(chunk);
    }
}

fn right_attached(character: char) -> bool {
    character.is_whitespace()
        || matches!(
            character,
            ')' | ']' | '}' | '”' | '’' | '"' | ',' | ':' | ';' | '.' | '!' | '?'
        )
}

fn left_attached(character: char) -> bool {
    character.is_whitespace() || matches!(character, '(' | '[' | '{' | '“' | '‘')
}

fn render(
    text: &str,
    protected: Vec<Range<usize>>,
    edits: Vec<Edit>,
) -> (String, Vec<Range<usize>>) {
    let mut out = Output {
        text: String::with_capacity(text.len()),
        protected: Vec::with_capacity(protected.len() + edits.len()),
        source: text,
        spans: protected.into_iter().peekable(),
    };
    let mut copied = 0;
    let mut space_after = false;
    for Edit { range, mark } in edits {
        let has_source = copied < range.start;
        if has_source {
            out.copy(copied..range.start, space_after);
        }
        if mark.space_before
            && if has_source {
                !out.text.ends_with(left_attached)
            } else {
                space_after
            }
        {
            out.text.push(' ');
        }
        let start = out.text.len();
        out.text.push_str(&mark.text);
        out.protected.push(start..out.text.len());
        space_after = mark.space_after;
        copied = copied.max(range.end);
    }
    out.copy(copied..text.len(), space_after);
    (out.text, out.protected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoken_commands_use_whole_phrases_and_their_written_spacing() {
        let numbers = Grammar::new(None, &[], true);
        let both = Options {
            formatting: true,
            symbols: true,
        };
        let cases = [
            ("first new line second", "first\nsecond"),
            ("Hello. LINE BREAK. Next", "Hello.\nNext"),
            ("Hi, Neue Zeile, next", "Hi\nnext"),
            ("hi ZEILENUMBRUCH next", "hi\nnext"),
            ("one new paragraph two", "one\n\ntwo"),
            ("eins NEUER ABSATZ zwei", "eins\n\nzwei"),
            (
                "say open quote hello close quote today",
                "say \"hello\" today",
            ),
            (
                "Anführungszeichen AUF Danke ANFÜHRUNGSZEICHEN zu",
                "\"Danke\"",
            ),
            ("say quote hello world unquote", "say \"hello world\""),
            (
                "sag Zitat guten Tag ZITAT ENDE bitte",
                "sag \"guten Tag\" bitte",
            ),
            ("Zitat Ende hier", "Zitat Ende hier"),
            ("open quote word unquote", "\"word unquote"),
            ("quote word close quote", "quote word\""),
            (
                "quote unquote, Zitat Zitat Ende",
                "quote unquote, Zitat Zitat Ende",
            ),
            ("quote, unquote", "quote, unquote"),
            (
                "my quote, quotes, and quoted words",
                "my quote, quotes, and quoted words",
            ),
            ("say unquote then Zitat", "say unquote then Zitat"),
            ("thanks, COMMA, see you", "thanks, see you"),
            ("thanks comma , see you", "thanks, see you"),
            ("start new line . Next", "start\nNext"),
            ("danke KOMMA weiter", "danke, weiter"),
            ("note colon next", "note: next"),
            ("notiz Doppelpunkt weiter", "notiz: weiter"),
            ("left semicolon right", "left; right"),
            ("links SEMIKOLON rechts", "links; rechts"),
            ("see hashtag topic", "see #topic"),
            ("HASH SIGN topic", "#topic"),
            ("look at PR hashtag 1114 please", "look at PR #1114 please"),
            ("pull request hash sign 7.", "pull request #7."),
            ("write at sign Sam", "write @Sam"),
            ("schreib AT-ZEICHEN Sam", "schreib @Sam"),
            ("file underscore name", "file_name"),
            ("datei UNTERSTRICH name", "datei_name"),
            ("left hyphen right", "left-right"),
            ("links Bindestrich rechts", "links-rechts"),
            ("left slash right", "left/right"),
            ("web slash .well-known", "web/.well-known"),
            ("links SCHRÄGSTRICH rechts", "links/rechts"),
            (
                "first  comma. New line.  second comma third",
                "first,\nsecond, third",
            ),
            (
                "new paragraph open quote text close quote comma done",
                "\n\n\"text\", done",
            ),
            ("a underscore slash b", "a_/b"),
            (
                "no commas newline colonel hashtags or unterstriche",
                "no commas newline colonel hashtags or unterstriche",
            ),
            ("no comma’s or newline2", "no comma’s or newline2"),
            ("plain   text.\nNext?", "plain   text.\nNext?"),
        ];
        let mismatches: Vec<_> = cases
            .into_iter()
            .filter_map(|(said, expected)| {
                let (actual, _) = format(said.to_owned(), Vec::new(), both, &numbers);
                (actual != expected).then_some((said, expected, actual))
            })
            .collect();
        assert!(
            mismatches.is_empty(),
            "(said, expected, actual): {mismatches:#?}"
        );
    }

    #[test]
    fn spoken_toggles_are_independent_and_replacements_stay_verbatim() {
        let numbers = Grammar::new(None, &[], true);
        let said = "first new line protected comma next";
        let mismatches: Vec<_> = [
            (Options::default(), said, std::iter::once(15..24).collect()),
            (
                Options {
                    formatting: true,
                    symbols: false,
                },
                "first\nprotected comma next",
                vec![5..6, 6..15],
            ),
            (
                Options {
                    formatting: false,
                    symbols: true,
                },
                "first new line protected, next",
                vec![15..24, 24..25],
            ),
        ]
        .into_iter()
        .filter_map(|(options, expected, expected_span)| {
            let (actual, spans) = format(
                said.to_owned(),
                std::iter::once(15..24).collect(),
                options,
                &numbers,
            );
            (actual != expected || spans != expected_span).then_some((
                options,
                expected,
                expected_span,
                actual,
                spans,
            ))
        })
        .collect();
        assert!(mismatches.is_empty(), "{mismatches:#?}");

        let said = "quote comma  unquote";
        let protected = 6..13;
        let (actual, spans) = format(
            said.to_owned(),
            vec![protected],
            Options {
                formatting: true,
                symbols: true,
            },
            &numbers,
        );
        assert_eq!(actual, "\"comma  \"");
        assert_eq!(spans, [0..1, 1..8, 8..9]);
    }
}
