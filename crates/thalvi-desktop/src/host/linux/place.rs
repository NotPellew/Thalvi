//! Whether a layer surface may be drawn on: the compositor's latest configure, the surface still
//! being placed, and how long that wait has run.

use std::time::Duration;

/// How long a new layer surface may wait for the compositor's first configure.
pub(super) const CONFIGURE_WITHIN: Duration = Duration::from_secs(1);

/// What the compositor said about the layer surface last made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Configure {
    Ready,
    Closed,
}

/// What one show or present does with the surface, before any pixels are attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// Attach the frame.
    Attach,
    /// The compositor never configured the surface within the wait. The surface stays.
    GaveUp,
    /// The compositor has not placed the surface yet.
    NotYet,
    /// The compositor closed the surface.
    Closed,
}

/// Decides the next step for a surface that has `waited` to be placed, or for a placed one.
///
/// The latest configure is the one in force, so a `Ready` queued ahead of a `Closed` cannot hide
/// the closure.
pub(super) fn step(waited: Option<Duration>, queued: impl IntoIterator<Item = Configure>) -> Step {
    match (queued.into_iter().last(), waited) {
        (Some(Configure::Closed), _) => Step::Closed,
        (Some(Configure::Ready), _) | (None, None) => Step::Attach,
        (None, Some(waited)) if waited >= CONFIGURE_WITHIN => Step::GaveUp,
        (None, Some(_)) => Step::NotYet,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_follows_the_latest_configure_and_how_long_the_surface_has_waited() {
        let within = Some(Duration::from_millis(50));
        let past = Some(CONFIGURE_WITHIN);
        let cases = [
            (
                "nothing queued yet leaves the surface unplaced",
                within,
                vec![],
                Step::NotYet,
            ),
            (
                "ready while still inside the wait attaches the frame",
                within,
                vec![Configure::Ready],
                Step::Attach,
            ),
            (
                "ready after the wait attaches without counting it as a failure",
                past,
                vec![Configure::Ready],
                Step::Attach,
            ),
            (
                "a close drops the surface",
                within,
                vec![Configure::Closed],
                Step::Closed,
            ),
            (
                "a close of a placed surface drops it",
                None,
                vec![Configure::Closed],
                Step::Closed,
            ),
            (
                "no configure within the wait keeps the surface and reports the failure",
                past,
                vec![],
                Step::GaveUp,
            ),
            (
                "a placed surface is drawn on again",
                None,
                vec![],
                Step::Attach,
            ),
            (
                "a later close replaces an earlier ready",
                within,
                vec![Configure::Ready, Configure::Closed],
                Step::Closed,
            ),
            (
                "a later ready replaces an earlier close",
                within,
                vec![Configure::Closed, Configure::Ready],
                Step::Attach,
            ),
        ];
        for (label, waited, queued, outcome) in cases {
            assert_eq!(step(waited, queued), outcome, "{label}");
        }
    }
}
