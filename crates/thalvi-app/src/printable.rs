//! Text as the terminal prints it: control characters in text from outside Thalvi cannot act there.

use std::fmt::{self, Write as _};

/// Shows every control character but a line break or tab in its escaped form, such as `\u{1b}`.
/// Further lines are indented, so none passes for a notice of its own.
pub(crate) struct Printable<'a>(pub(crate) &'a str);

impl fmt::Display for Printable<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for c in self.0.chars() {
            match c {
                '\n' => f.write_str("\n  ")?,
                '\t' => f.write_char(c)?,
                c if c.is_control() => write!(f, "{}", c.escape_default())?,
                c => f.write_char(c)?,
            }
        }
        Ok(())
    }
}
