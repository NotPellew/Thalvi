//! One line of the open list of recent dictations, as the overlay shows it.

use thalvi_desktop::draft::Recent;

/// The most characters of a dictation the list keeps; the overlay cuts them to its own width.
const PICK_CHARS: usize = 120;

/// One line of the open list of recent dictations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickRow {
    /// The start of the text, on one line.
    pub text: String,
    /// How long ago it was dictated, such as `14m`.
    pub age: String,
}

impl PickRow {
    /// The line for `dictation`, seen at `now_ms`.
    #[must_use]
    pub fn new(dictation: &Recent, now_ms: u64) -> Self {
        let words: Vec<&str> = dictation.text.split_whitespace().take(PICK_CHARS).collect();
        let minutes = now_ms.saturating_sub(dictation.timestamp_ms) / 60_000;
        Self {
            text: words.join(" ").chars().take(PICK_CHARS).collect(),
            age: match minutes {
                0 => "now".to_owned(),
                1..60 => format!("{minutes}m"),
                60..1440 => format!("{}h", minutes / 60),
                _ => format!("{}d", minutes / 1440),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_of_the_list_is_the_start_of_the_text_and_its_age() {
        for (text, minutes, line, age) in [
            ("two\n\n lines\there ", 0, "two lines here", "now"),
            ("a", 1, "a", "1m"),
            ("a", 59, "a", "59m"),
            ("a", 60, "a", "1h"),
            ("a", 1_439, "a", "23h"),
            ("a", 1_440, "a", "1d"),
        ] {
            let dictated = Recent {
                text: text.to_owned(),
                timestamp_ms: 5_000,
            };
            let row = PickRow::new(&dictated, 5_000 + minutes * 60_000 + 59_999);
            assert_eq!((row.text.as_str(), row.age.as_str()), (line, age));
        }
        let long = Recent {
            text: "ä".repeat(500),
            timestamp_ms: 5_000,
        };
        assert_eq!(PickRow::new(&long, 0).text, "ä".repeat(PICK_CHARS));
    }
}
