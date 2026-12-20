//! One search, one bound song action, and independent local playback evidence.

pub(super) mod rows;
#[cfg(test)]
mod tests;

use super::uia::Handle;
use crate::control::{Permit, Playback, Stopped};
use rows::{Selected, SpotifySearchUri};
use std::time::{Duration, Instant};

// Spotify's render meter can report a nonzero floor even while paused.
const SILENCE_PEAK: f32 = 0.0001;

pub(super) struct Sample {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub position: i64,
    pub peak: f32,
}

fn ad_label(text: &str) -> bool {
    matches!(
        text,
        "advertisement" | "werbung" | "spotify ad" | "werbespot" | "ad break"
    )
}

impl Sample {
    fn matches(&self, song: &Selected) -> bool {
        self.title.trim().to_lowercase() == song.title.trim().to_lowercase()
            && self.artist.trim().to_lowercase() == song.artist.trim().to_lowercase()
    }

    fn ad(&self) -> bool {
        self.playing && ad_label(&self.title.trim().to_lowercase())
    }
}

pub(super) trait Player {
    fn gate(&mut self) -> Result<(), Playback>;
    fn search(&mut self, uri: &SpotifySearchUri) -> Result<(), Playback>;
    fn results(&mut self, query: &str) -> Result<Option<Selected>, Playback>;
    fn sample(&mut self) -> Result<Option<Sample>, Playback>;
    fn invoke(&mut self, target: Handle) -> Result<(), Playback>;
    fn wait(&self) -> bool;
}

fn step<P: Player, T>(
    player: &mut P,
    permit: &Permit,
    effect: &'static str,
    call: impl FnOnce(&mut P) -> Result<T, Playback>,
) -> Result<T, Playback> {
    if permit.stopped() {
        return Err(Playback::Stopped(Stopped { effect: None }));
    }
    player.gate()?;
    permit
        .step(effect, || call(player))
        .map_err(Playback::Stopped)?
}

pub(super) fn play(player: &mut impl Player, query: &str, permit: &Permit) -> Playback {
    match execute(player, query, permit) {
        Err(Playback::Unconfirmed) => Playback::NotSent,
        Ok(outcome) | Err(outcome) => outcome,
    }
}

fn execute<P: Player>(player: &mut P, query: &str, permit: &Permit) -> Result<Playback, Playback> {
    let uri = SpotifySearchUri::new(query).ok_or(Playback::NoMatch)?;
    step(player, permit, "Spotify search", |p| p.search(&uri))?;
    let until = Instant::now() + Duration::from_secs(15);
    let (song, mut restart) = loop {
        let result = step(player, permit, "Spotify search", |p| p.results(query));
        let waiting = match result {
            Ok(Some(song)) => {
                let before = step(player, permit, "Spotify search", Player::sample)?;
                let current = before.as_ref().filter(|s| s.matches(&song));
                if current.is_some_and(|s| s.playing) {
                    return Err(Playback::AlreadyPlaying);
                }
                if before.as_ref().is_some_and(Sample::ad) {
                    Playback::Ad
                } else {
                    break (song, current.map(|s| s.position));
                }
            }
            Ok(None) => Playback::NoMatch,
            Err(Playback::Ad) => Playback::Ad,
            Err(reason) => return Err(reason),
        };
        if Instant::now() >= until || !player.wait() {
            return Err(waiting);
        }
    };
    if Instant::now() >= until {
        return Err(Playback::NotSent);
    }
    step(player, permit, "Playback", |p| p.invoke(song.play.clone()))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut audible_at = None;
    let mut reason = Playback::Unconfirmed;
    loop {
        let observed = match step(player, permit, "Playback", Player::sample) {
            Ok(sample) => sample,
            Err(Playback::Unconfirmed) => None,
            Err(Playback::Stopped(_)) => {
                return Err(Playback::Stopped(Stopped {
                    effect: Some("Playback"),
                }));
            }
            Err(other) => {
                return Err(Playback::Refused(format!(
                    "Play was sent. {}",
                    other.notice()
                )));
            }
        };
        if Instant::now() >= deadline {
            return Ok(reason);
        }
        if let Some(sample) = observed.as_ref().filter(|s| s.playing && s.matches(&song)) {
            // SMTC uses 100 ns units. A paused track resuming mid-song is not a new start.
            if restart.is_some_and(|pos| {
                (0..=30_000_000).contains(&sample.position) && (pos == 0 || sample.position < pos)
            }) {
                restart = None;
            }
            reason = Playback::Unconfirmed;
            if restart.is_none() && audible_at.is_some_and(|pos| sample.position > pos) {
                return Ok(Playback::Playing {
                    title: song.title,
                    artist: song.artist,
                });
            }
            if sample.peak > SILENCE_PEAK {
                audible_at = Some(sample.position);
            } else if audible_at.is_some_and(|pos| sample.position < pos) {
                audible_at = None;
            }
        } else {
            if observed.as_ref().is_some_and(|s| {
                s.playing
                    && !s.ad()
                    && !s.title.is_empty()
                    && !s.artist.is_empty()
                    && !s.matches(&song)
            }) {
                restart = None;
            }
            reason = if observed.as_ref().is_some_and(Sample::ad) {
                Playback::Refused("Play was sent. Spotify is playing an ad.".into())
            } else {
                Playback::Unconfirmed
            };
            audible_at = None;
        }
        if !player.wait() {
            return Ok(reason);
        }
    }
}
