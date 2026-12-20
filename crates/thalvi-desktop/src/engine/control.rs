//! Command-only captures, fixed play requests and revocation across blocking desktop calls.

use super::{CaptureError, FrameSource};
use crate::audio::AudioError;
use crate::frame::Order;
use crate::frame::Queued;
use crate::hold::{Cutoff, HoldInput, Presses};
use crate::vad::VadDetector;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    Spotify,
    YouTube,
}

impl Service {
    fn parse(name: &str) -> Option<Self> {
        match name
            .trim_end_matches([',', '.'])
            .to_ascii_lowercase()
            .as_str()
        {
            "spotify" => Some(Self::Spotify),
            "youtube" => Some(Self::YouTube),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Intent<'a> {
    Play { service: Service, query: &'a str },
}

fn verb(word: &str) -> Option<&'static str> {
    match word.to_ascii_lowercase().as_str() {
        "play" => Some("on"),
        "spiel" | "spiele" => Some("auf"),
        _ => None,
    }
}

fn split(text: &str) -> Option<(&str, &str)> {
    let (word, rest) = text.split_once(char::is_whitespace)?;
    Some((word, rest.trim_start()))
}

impl<'a> Intent<'a> {
    /// Match the whole settled utterance, preserving spelling and punctuation inside the query.
    #[must_use]
    pub fn parse(words: &'a str) -> Option<Self> {
        let words = words.trim().trim_end_matches(['.', '!', '?']).trim_end();
        let (first, rest) = split(words)?;
        let (service, query) = if let Some(prep) = verb(first) {
            let (before, name) = rest.rsplit_once(char::is_whitespace)?;
            let (query, on) = before.trim_end().rsplit_once(char::is_whitespace)?;
            if !on.eq_ignore_ascii_case(prep) {
                return None;
            }
            (
                Service::parse(name)?,
                query.trim_end().trim_end_matches(',').trim_end(),
            )
        } else {
            let (name, rest, prep) = if let Some(service) = Service::parse(first) {
                (service, rest, None)
            } else {
                let (name, rest) = split(rest)?;
                (Service::parse(name)?, rest, Some(first))
            };
            let (action, query) = split(rest)?;
            let expected = verb(action)?;
            if prep.is_some_and(|p| !p.eq_ignore_ascii_case(expected)) {
                return None;
            }
            (name, query)
        };
        query
            .chars()
            .any(char::is_alphanumeric)
            .then_some(Self::Play { service, query })
    }
}

/// A command cannot be passed to dictation delivery, even on failure or cancellation.
#[derive(Debug, PartialEq, Eq)]
pub enum CommandCapture {
    Settled(String),
    Cancelled(Option<String>),
    Failed(CaptureError, Option<String>),
}

/// Private key stream so a Dictate, Write or Stop row cannot end a command.
pub struct CommandInput {
    pub(crate) keys: Presses,
    pub(crate) end: Cutoff,
    pub(crate) since: Order,
    pub(crate) at: tokio::time::Instant,
}

/// Open a command audio interval. Releasing the private input flushes recognition.
#[must_use]
pub fn command_input() -> (HoldInput, CommandInput) {
    let at = tokio::time::Instant::now();
    let since = Order::next();
    let (input, state) = HoldInput::new();
    input.set(true);
    let end = state.borrow().release.clone();
    let mut keys = Presses::new(state);
    keys.skip();
    (
        input,
        CommandInput {
            keys,
            end,
            since,
            at,
        },
    )
}

/// Release after eight quiet 80 ms frames. Count audio, not time spent loading a model.
pub(super) struct Utterance<'a, F> {
    pub(super) frames: &'a mut F,
    pub(super) vad: VadDetector,
    pub(super) end: HoldInput,
    pub(super) quiet: u8,
}

impl<F: FrameSource> FrameSource for Utterance<'_, F> {
    async fn next(&mut self) -> Result<Queued, AudioError> {
        let queued = self.frames.next().await?;
        if self.vad.speech(&queued.frame, false) {
            self.quiet = 0;
        } else {
            self.quiet = self.quiet.saturating_add(1);
            if self.quiet == 8 {
                self.end.set(false);
            }
        }
        Ok(queued)
    }

    fn failure(&mut self) -> Option<AudioError> {
        self.frames.failure()
    }

    fn fed(&self) -> bool {
        self.frames.fed()
    }
}

#[derive(Clone, Default, Debug)]
pub struct StopEpoch(Arc<AtomicU64>);

impl StopEpoch {
    pub fn stop(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    #[must_use]
    pub fn request(&self) -> Permit {
        Permit {
            epoch: self.clone(),
            started: self.0.load(Ordering::SeqCst),
        }
    }
}

/// Created once at the first tap, never renewed by queued work.
#[derive(Clone, Debug)]
pub struct Permit {
    epoch: StopEpoch,
    started: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stopped {
    pub effect: Option<&'static str>,
}

impl Permit {
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.started != self.epoch.0.load(Ordering::SeqCst)
    }

    /// Check immediately before the primitive and name a possible effect if Stop raced it.
    pub fn step<T>(&self, effect: &'static str, call: impl FnOnce() -> T) -> Result<T, Stopped> {
        if self.stopped() {
            return Err(Stopped { effect: None });
        }
        let result = call();
        if self.stopped() {
            return Err(Stopped {
                effect: Some(effect),
            });
        }
        Ok(result)
    }
}

/// A settled play request, including the shortcut used to interrupt it.
pub struct PlayRequest {
    pub service: Service,
    pub query: String,
    pub shortcut: crate::hold::KeyName,
    pub metrics: crate::metrics::Metrics,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Playback {
    Unsupported,
    Unavailable,
    NotSent,
    Unconfirmed,
    NoMatch,
    LoggedOut,
    Remote,
    Ad,
    AlreadyPlaying,
    Refused(String),
    Playing { title: String, artist: String },
    Stopped(Stopped),
}

impl Playback {
    #[must_use]
    pub fn outcome(&self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Unavailable => "unavailable",
            Self::NotSent => "not_sent",
            Self::Unconfirmed => "unconfirmed",
            Self::NoMatch => "no_match",
            Self::LoggedOut => "logged_out",
            Self::Remote => "remote",
            Self::Ad => "ad",
            Self::AlreadyPlaying => "already_playing",
            Self::Refused(_) => "refused",
            Self::Playing { .. } => "playing",
            Self::Stopped(_) => "cancelled",
        }
    }

    #[must_use]
    pub fn notice(&self) -> String {
        match self {
            Self::Unsupported => "Playback is not supported yet.".into(),
            Self::Unavailable => {
                "Could not open Spotify. Check that the desktop app is installed.".into()
            }
            Self::NotSent => "Play was not sent. Could not check Spotify.".into(),
            Self::Unconfirmed => {
                "Could not confirm playback on this computer. Play may have started.".into()
            }
            Self::NoMatch => {
                "Could not find a clear song match. Try naming the artist and version.".into()
            }
            Self::LoggedOut => "Sign in to the Spotify desktop app first.".into(),
            Self::Remote => "Spotify is playing on another device.".into(),
            Self::Ad => "Spotify is playing an ad. Try again after it ends.".into(),
            Self::AlreadyPlaying => "That song is already playing.".into(),
            Self::Refused(reason) => reason.to_owned(),
            Self::Playing { title, artist } => format!("Playing {title} by {artist}."),
            Self::Stopped(Stopped { effect: None }) => "Stopped.".into(),
            Self::Stopped(Stopped {
                effect: Some("Playback"),
            }) => "Stopped. Playback may have started.".into(),
            Self::Stopped(Stopped {
                effect: Some(effect),
            }) => format!("Stopped. {effect} may have finished."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::fakes::FakeHost;
    use crate::host::Host;
    use std::sync::Barrier;

    #[test]
    fn stopped_work_cannot_resume_with_the_next_request() {
        let epoch = StopEpoch::default();
        let old = epoch.request();
        let stale = old.clone();
        let barrier = Arc::new(Barrier::new(2));
        let host = FakeHost::default().pause_restore(Arc::clone(&barrier));
        let worker = host.clone();
        let request = || PlayRequest {
            service: Service::Spotify,
            query: "One".into(),
            shortcut: crate::hold::KeyName::parse("F9").unwrap(),
            metrics: crate::metrics::Recorder::disabled().metrics(),
        };
        let task = std::thread::spawn(move || worker.play_service(&request(), &old));
        barrier.wait();
        epoch.stop();
        let fresh = epoch.request();
        barrier.wait();
        assert_eq!(
            task.join().unwrap(),
            Playback::Stopped(Stopped {
                effect: Some("Restore")
            })
        );
        assert_eq!(
            host.play_service(&request(), &stale),
            Playback::Stopped(Stopped { effect: None })
        );
        assert_eq!(host.calls(), ["restore"]);
        assert_eq!(fresh.step("foreground", || 42), Ok(42));
    }
}
