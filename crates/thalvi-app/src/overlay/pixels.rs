//! Turns points into pixel indices and back for tests that read a frame drawn at scale 1.

/// The pixel `point` lies in.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "tests read points inside the 460 by 200 frame"
)]
pub(super) const fn pixel(point: f32) -> usize {
    point as usize
}

/// Where `pixel` starts, in points.
pub(super) fn point(pixel: usize) -> f32 {
    f32::from(u16::try_from(pixel).unwrap())
}
