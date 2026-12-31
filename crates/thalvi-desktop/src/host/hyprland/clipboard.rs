//! The Hyprland selection: what the clipboard held before a paste, and Thalvi's own offer of it.

mod wayland;

#[cfg(test)]
pub(super) mod fake;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::host::CopyKind;

/// How long reading the whole selection may take, so a program that stops answering cannot hold up
/// the paste.
const READ_TIME: Duration = Duration::from_secs(1);

/// The most a snapshot copies; a format that does not fit is left out.
const READ_LIMIT: usize = 32 << 20;

/// The MIME type a dictation is offered as.
const TEXT: &str = "text/plain;charset=utf-8";

/// The MIME type that, holding `secret`, asks clipboard history managers not to store the offer.
const SENSITIVE_HINT: &str = "x-kde-passwordManagerHint";

/// One MIME type of a selection, and the bytes it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Format {
    mime: String,
    bytes: Vec<u8>,
}

impl Format {
    /// `mime` holding `bytes`.
    #[must_use]
    pub fn new(mime: impl Into<String>, bytes: Vec<u8>) -> Self {
        Self {
            mime: mime.into(),
            bytes,
        }
    }

    /// The dictation as the selection offers it.
    #[must_use]
    pub fn text(text: &str) -> Self {
        Self::new(TEXT, text.as_bytes().to_vec())
    }

    /// The MIME type.
    #[must_use]
    pub fn mime(&self) -> &str {
        &self.mime
    }

    /// The bytes it holds.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    fn size(&self) -> usize {
        self.bytes.len()
    }
}

/// What the selection held before a paste.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    formats: Vec<Format>,
    /// Formats left out because they did not fit or could not be read; their bytes are not counted.
    skipped: usize,
}

impl Snapshot {
    /// The formats that were read, in the order they are offered again.
    #[must_use]
    pub fn formats(&self) -> &[Format] {
        &self.formats
    }

    /// How many offered formats were left out.
    #[must_use]
    pub fn skipped(&self) -> usize {
        self.skipped
    }

    /// How many bytes the formats that were read hold.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.formats.iter().map(Format::size).sum()
    }
}

/// Why a selection could not be read or taken over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Why {
    /// This session has neither data-control protocol, so the clipboard is only written with a tool.
    #[error("no clipboard protocol is available")]
    NoProtocol,
    /// Another program was holding the clipboard while it was read or written.
    #[error("another program was holding the clipboard")]
    Busy,
    /// The selection was larger than a snapshot may copy.
    #[error("the selection was larger than 32 MiB")]
    TooLarge,
    /// A format was not offered, or a transfer failed.
    #[error("the selection could not be read")]
    Unreadable,
    /// The selection did not answer before the deadline.
    #[error("the selection did not answer in time")]
    TimedOut,
}

impl Why {
    /// The reason as a short tag for metrics; never any of the contents.
    #[must_use]
    pub fn tag(self) -> &'static str {
        match self {
            Self::NoProtocol => "no_protocol",
            Self::Busy => "busy",
            Self::TooLarge => "too_large",
            Self::Unreadable => "unreadable",
            Self::TimedOut => "timed_out",
        }
    }
}

/// Thalvi's offer of the selection. It stops being the selection as soon as anything else takes it,
/// even a copy holding the same bytes.
#[derive(Clone, Debug)]
pub struct Offer {
    taken: Arc<AtomicBool>,
}

impl Offer {
    fn new() -> Self {
        Self {
            taken: Arc::new(AtomicBool::new(false)),
        }
    }

    fn take(&self) {
        self.taken.store(true, Ordering::SeqCst);
    }

    fn is_current(&self) -> bool {
        !self.taken.load(Ordering::SeqCst)
    }
}

/// What offering a selection came to.
#[derive(Clone, Debug)]
pub enum Set {
    /// The selection now holds what was given: Thalvi's offer of it, if anything was offered.
    Offered(Option<Offer>),
    /// Something else took the selection first, so it was left alone.
    Newer,
}

/// The clipboard as the desktop gives it: the seam the real protocols and the tests implement.
pub trait Raw: Send + Sync {
    /// Learns the selection as the desktop holds it now, which `offered` and `read` then answer
    /// from: a device kept since earlier is not told when the owner of a selection exits.
    fn look(&self) -> Result<(), Why>;
    /// Every MIME type the selection offered when it was last looked at.
    fn offered(&self) -> Result<Vec<String>, Why>;
    /// Reads one offered format, giving up at `deadline`, and giving up past `limit` bytes.
    fn read(&self, mime: &str, limit: usize, deadline: Instant) -> Result<Vec<u8>, Why>;
    /// Offers `formats` as the selection, unless `gate` was given and the desktop has reported it
    /// is no longer the selection; a copy not yet reported is replaced.
    fn set(&self, gate: Option<&Offer>, formats: Vec<Format>) -> Result<Set, Why>;
    /// Whether `offer` is the selection still, asked of the desktop after a barrier.
    fn current(&self, offer: &Offer) -> bool;
}

/// The clipboard the Hyprland host reads before a paste and offers its dictation on.
pub struct Selection {
    raw: Box<dyn Raw>,
}

impl Selection {
    /// The selection of the Wayland session Thalvi runs in.
    #[must_use]
    pub fn wayland() -> Self {
        Self::of(wayland::Wayland::new())
    }

    /// A selection over `raw`, as the tests use.
    #[must_use]
    pub fn of(raw: impl Raw + 'static) -> Self {
        Self { raw: Box::new(raw) }
    }

    /// Reads every format the selection offers, within one second and 32 MiB.
    ///
    /// # Errors
    /// [`Why::NoProtocol`] when this session has no data-control protocol; the reason a format
    /// that could not be read gives when none could be.
    pub fn snapshot(&self) -> Result<Snapshot, Why> {
        self.snapshot_with(&mut Instant::now)
    }

    /// Offers `text` as the selection, replacing what it held; a dictation is marked sensitive.
    ///
    /// # Errors
    /// Why the desktop did not take the offer.
    pub fn take(&self, text: &str, kind: CopyKind) -> Result<Offer, Why> {
        let mut formats = vec![Format::text(text)];
        match kind {
            CopyKind::Dictation => {
                formats.push(Format::new(SENSITIVE_HINT, b"secret".to_vec()));
            }
            CopyKind::Requested => {}
        }
        self.take_formats(formats)
    }

    pub(super) fn take_formats(&self, formats: Vec<Format>) -> Result<Offer, Why> {
        match self.raw.set(None, formats)? {
            Set::Offered(Some(offer)) => Ok(offer),
            Set::Offered(None) | Set::Newer => Err(Why::Unreadable),
        }
    }

    /// Whether `offer` is the selection still.
    #[must_use]
    pub fn current(&self, offer: &Offer) -> bool {
        self.raw.current(offer)
    }

    /// Puts `snapshot` back, unless the desktop has reported that something newer took the
    /// selection from `offer`; the protocols cannot replace only if unchanged, so a copy made
    /// between that check and the replacement is lost.
    ///
    /// # Errors
    /// Why the desktop did not take it back.
    pub fn restore(&self, offer: &Offer, snapshot: &Snapshot) -> Result<bool, Why> {
        match self.raw.set(Some(offer), snapshot.formats.clone())? {
            Set::Offered(_) => Ok(true),
            Set::Newer => Ok(false),
        }
    }

    fn snapshot_with(&self, now: &mut dyn FnMut() -> Instant) -> Result<Snapshot, Why> {
        let deadline = now() + READ_TIME;
        self.raw.look()?;
        let mut offered = self.raw.offered()?;
        offered.retain(|mime| !is_meta_target(mime));
        offered.sort_by_key(|mime| rank(mime));
        let mut formats = Vec::new();
        let mut skipped = 0;
        let mut left = READ_LIMIT;
        let mut failure = None;
        for mime in offered {
            if now() >= deadline {
                skipped += 1;
                continue;
            }
            match self.raw.read(&mime, left, deadline) {
                Ok(bytes) if bytes.len() <= left => {
                    left -= bytes.len();
                    formats.push(Format::new(mime, bytes));
                }
                Ok(_) => {
                    skipped += 1;
                    failure.get_or_insert(Why::TooLarge);
                }
                Err(why) => {
                    skipped += 1;
                    failure.get_or_insert(why);
                }
            }
        }
        if formats.is_empty() && skipped > 0 {
            return Err(failure.unwrap_or(Why::TooLarge));
        }
        Ok(Snapshot { formats, skipped })
    }
}

/// X11 targets that describe the selection or ask its owner to act, carrying no content (ICCCM
/// 2.6.2 and 2.6.3, and `SAVE_TARGETS` of the clipboard-manager protocol): a GTK owner never answers
/// `SAVE_TARGETS`, which would hold up the whole read, and `DELETE` asks it to delete the selection.
fn is_meta_target(mime: &str) -> bool {
    matches!(
        mime,
        "SAVE_TARGETS"
            | "TARGETS"
            | "MULTIPLE"
            | "TIMESTAMP"
            | "DELETE"
            | "INSERT_SELECTION"
            | "INSERT_PROPERTY"
    )
}

/// The order formats are read in: plain text, then the rest of the text, then `image/png`, then
/// everything else, so the formats a paste most needs come first under a tight budget.
fn rank(mime: &str) -> u8 {
    match mime {
        TEXT | "text/plain" | "UTF8_STRING" | "STRING" | "TEXT" => 0,
        mime if mime.starts_with("text/") => 1,
        "image/png" => 2,
        _ => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeClipboard;
    use super::*;

    fn sorted(mut formats: Vec<Format>) -> Vec<Format> {
        formats.sort_by(|a, b| a.mime().cmp(b.mime()));
        formats
    }

    fn selection(formats: Vec<Format>) -> (Selection, FakeClipboard) {
        let fake = FakeClipboard::holding(formats);
        (Selection::of(fake.clone()), fake)
    }

    #[test]
    fn every_format_comes_back_byte_for_byte_with_text_and_png_first() {
        let mine = vec![
            Format::new("application/x-other", vec![9, 8, 7]),
            Format::new("image/png", vec![0x89, b'P', b'N', b'G', 0]),
            Format::text("before ✓\nsecond line"),
        ];
        let (selection, fake) = selection(mine.clone());
        let snapshot = selection.snapshot().unwrap();
        assert_eq!(
            snapshot.formats(),
            &[
                Format::text("before ✓\nsecond line"),
                Format::new("image/png", vec![0x89, b'P', b'N', b'G', 0]),
                Format::new("application/x-other", vec![9, 8, 7]),
            ],
            "plain text first, then the PNG, then the rest"
        );
        assert_eq!(snapshot.skipped(), 0);
        let offer = selection.take("hi", CopyKind::Requested).unwrap();
        assert!(selection.current(&offer));
        assert_eq!(selection.restore(&offer, &snapshot), Ok(true));
        assert_eq!(sorted(fake.formats()), sorted(mine));
        assert_eq!(
            fake.writes().last().map(Vec::len),
            Some(3),
            "every format is offered again"
        );
    }

    #[test]
    fn an_empty_selection_snapshot_is_empty_and_restores_empty() {
        let quit_owner = FakeClipboard::holding(vec![Format::text("copied")]);
        quit_owner.owner_exited();
        for (case, fake) in [
            (
                "nothing was ever copied",
                FakeClipboard::holding(Vec::new()),
            ),
            ("the owner of the copy exited", quit_owner),
        ] {
            let selection = Selection::of(fake.clone());
            let snapshot = selection.snapshot().unwrap();
            assert_eq!(snapshot.formats().len(), 0, "{case}");
            assert_eq!(snapshot.bytes(), 0, "{case}");
            let offer = selection.take("hi", CopyKind::Requested).unwrap();
            assert_eq!(selection.restore(&offer, &snapshot), Ok(true), "{case}");
            assert_eq!(fake.formats().len(), 0, "{case}");
        }
    }

    #[test]
    fn a_format_too_large_for_the_budget_is_left_out_without_losing_the_others() {
        let big = vec![7; READ_LIMIT + 1];
        let (selection, fake) =
            selection(vec![Format::new("image/png", big), Format::text("small")]);
        let snapshot = selection.snapshot().unwrap();
        assert_eq!(snapshot.formats(), &[Format::text("small")]);
        assert_eq!(snapshot.skipped(), 1);
        let offer = selection.take("hi", CopyKind::Requested).unwrap();
        assert_eq!(selection.restore(&offer, &snapshot), Ok(true));
        assert_eq!(fake.formats(), vec![Format::text("small")]);
    }

    #[test]
    fn a_format_that_cannot_be_read_is_skipped_and_the_rest_still_come_back() {
        let fake = FakeClipboard::holding(vec![
            Format::text("a"),
            Format::new("image/png", vec![1]),
            Format::new("SAVE_TARGETS", Vec::new()),
            Format::new("TARGETS", Vec::new()),
            Format::new("MULTIPLE", Vec::new()),
            Format::new("TIMESTAMP", Vec::new()),
            Format::new("DELETE", Vec::new()),
            Format::new("INSERT_SELECTION", Vec::new()),
            Format::new("INSERT_PROPERTY", Vec::new()),
        ])
        .unreadable("image/png")
        .unreadable("SAVE_TARGETS")
        .unreadable("TARGETS")
        .unreadable("MULTIPLE")
        .unreadable("TIMESTAMP")
        .unreadable("DELETE")
        .unreadable("INSERT_SELECTION")
        .unreadable("INSERT_PROPERTY");
        let selection = Selection::of(fake.clone());
        let snapshot = selection.snapshot().unwrap();
        assert_eq!(snapshot.formats(), &[Format::text("a")]);
        assert_eq!(snapshot.skipped(), 1);
        let offer = selection.take("hi", CopyKind::Requested).unwrap();
        assert_eq!(selection.restore(&offer, &snapshot), Ok(true));
        assert_eq!(fake.formats(), vec![Format::text("a")]);
    }

    #[test]
    fn nothing_read_before_the_one_deadline_is_returned_as_the_reason() {
        let (selection, _) = selection(vec![Format::text("a"), Format::new("image/png", vec![1])]);
        let mut elapsed = 0;
        let mut now = move || {
            let at = Instant::now() + Duration::from_millis(elapsed);
            elapsed += 600;
            at
        };
        let snapshot = selection.snapshot_with(&mut now).unwrap();
        assert_eq!(snapshot.formats(), &[Format::text("a")]);
        assert_eq!(
            snapshot.skipped(),
            1,
            "a format reached after the one deadline is left out"
        );
    }

    #[test]
    fn a_session_without_a_protocol_has_no_snapshot() {
        let selection = Selection::of(FakeClipboard::absent());
        assert_eq!(selection.snapshot(), Err(Why::NoProtocol));
        assert_eq!(
            selection.take("hi", CopyKind::Requested).err(),
            Some(Why::NoProtocol)
        );
    }

    #[test]
    fn an_offer_stops_being_the_selection_as_soon_as_anything_else_takes_it() {
        let (selection, fake) = selection(vec![Format::text("mine")]);
        let offer = selection.take("hi", CopyKind::Requested).unwrap();
        assert!(selection.current(&offer));
        fake.copied(vec![Format::text("hi")]);
        assert!(!selection.current(&offer));
        let snapshot = Snapshot::default();
        assert_eq!(
            selection.restore(&offer, &snapshot),
            Ok(false),
            "even a copy with the dictation's own bytes is newer"
        );
        assert_eq!(fake.formats(), vec![Format::text("hi")]);
    }
}
