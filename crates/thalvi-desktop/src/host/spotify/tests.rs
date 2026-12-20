//! Playback evidence and cancellation at the desktop boundary.

use super::*;
use crate::control::StopEpoch;
use std::collections::VecDeque;
use std::sync::Arc;

struct Fake {
    epoch: StopEpoch,
    interrupt: Option<usize>,
    calls: usize,
    played: bool,
    refuse: Option<usize>,
    transient: Option<usize>,
    state: Result<(), Playback>,
    samples: VecDeque<Option<Sample>>,
}

impl Fake {
    fn new(samples: impl IntoIterator<Item = Sample>) -> Self {
        Self {
            epoch: StopEpoch::default(),
            interrupt: None,
            calls: 0,
            played: false,
            refuse: None,
            transient: None,
            state: Ok(()),
            samples: samples.into_iter().map(Some).collect(),
        }
    }
    fn run(&mut self) -> Playback {
        let permit = self.epoch.request();
        play(self, "Yellow by Coldplay", &permit)
    }
}

impl Player for Fake {
    fn gate(&mut self) -> Result<(), Playback> {
        if self.refuse == Some(self.calls) {
            return Err(Playback::Refused("Paused.".into()));
        }
        if self.interrupt == Some(self.calls) {
            self.epoch.stop();
        }
        Ok(())
    }
    fn search(&mut self, _: &SpotifySearchUri) -> Result<(), Playback> {
        self.calls += 1;
        Ok(())
    }
    fn results(&mut self, _: &str) -> Result<Option<Selected>, Playback> {
        self.calls += 1;
        self.state.clone()?;
        Ok(Some(Selected {
            title: "Yellow".into(),
            artist: "Coldplay".into(),
            play: Handle(Arc::default()),
        }))
    }
    fn sample(&mut self) -> Result<Option<Sample>, Playback> {
        self.calls += 1;
        if self.transient == Some(self.calls) {
            return Err(Playback::Unconfirmed);
        }
        self.samples.pop_front().ok_or(Playback::Unconfirmed)
    }
    fn invoke(&mut self, _: Handle) -> Result<(), Playback> {
        self.calls += 1;
        self.played = true;
        Ok(())
    }
    fn wait(&self) -> bool {
        !self.samples.is_empty()
    }
}

fn track(position: i64, peak: f32) -> Sample {
    Sample {
        title: "Yellow".into(),
        artist: "Coldplay".into(),
        playing: true,
        position: position * 10_000_000,
        peak,
    }
}

#[test]
fn confirmation_needs_fresh_local_audio_and_progress_on_the_requested_song() {
    let paused = || Sample {
        playing: false,
        ..track(94, 0.0)
    };
    for (after, confirmed) in [
        (vec![track(94, 0.55), track(99, 0.0)], false),
        (vec![track(0, 0.55), track(1, 0.0)], true),
        (vec![track(0, 0.0), track(1, 0.0)], false),
        (vec![track(0, 6e-10), track(1, 6e-10)], false),
        (vec![track(0, 0.0001), track(1, 0.0)], false),
        (vec![track(2, 0.55), track(0, 0.0), track(1, 0.0)], false),
        (vec![track(2, 0.0), track(0, 0.00037), track(1, 0.0)], true),
        (vec![track(0, 0.55), track(0, 0.55)], false),
        (vec![track(94, 0.0), track(99, 0.0)], false),
        (vec![track(94, 0.55), track(94, 0.55)], false),
        (
            vec![
                track(94, 0.55),
                Sample {
                    artist: "Tribute".into(),
                    ..track(99, 0.55)
                },
            ],
            false,
        ),
        (vec![track(94, 0.55), paused(), track(99, 0.0)], false),
        (vec![paused(), track(1, 0.0), track(2, 0.55)], false),
        (vec![track(1, 0.0), track(2, 0.55), track(3, 0.0)], true),
    ] {
        let mut host = Fake::new(std::iter::once(paused()).chain(after));
        assert_eq!(matches!(host.run(), Playback::Playing { .. }), confirmed);
        assert!(host.played);
    }
    let mut switched = Fake::new([
        Sample {
            title: "Another song".into(),
            ..paused()
        },
        track(94, 0.55),
        track(99, 0.0),
    ]);
    assert!(matches!(switched.run(), Playback::Playing { .. }));
    let mut retry = Fake::new([paused(), track(0, 0.5), track(1, 0.5)]);
    retry.transient = Some(5);
    assert!(matches!(retry.run(), Playback::Playing { .. }));
    let mut already = Fake::new([track(94, 0.55)]);
    assert_eq!(already.run(), Playback::AlreadyPlaying);
    assert!(!already.played);
}

#[test]
fn revocation_and_refusals_prevent_dispatch() {
    for stop in 0..6 {
        let mut host = Fake::new([
            Sample {
                playing: false,
                ..track(0, 0.0)
            },
            track(1, 0.5),
            track(2, 0.5),
        ]);
        host.interrupt = Some(stop);
        let stopped = host.run();
        assert!(matches!(stopped, Playback::Stopped(_)));
        if stop > 3 {
            assert_eq!(
                stopped,
                Playback::Stopped(Stopped {
                    effect: Some("Playback")
                })
            );
        }
        assert_eq!(host.calls, stop);
        assert_eq!(host.played, stop > 3);
    }
    for index in [3, 4] {
        let mut host = Fake::new([Sample {
            playing: false,
            ..track(0, 0.0)
        }]);
        host.refuse = Some(index);
        let notice = host.run().notice();
        assert_eq!(host.played, index == 4);
        assert_eq!(notice.contains("Play was sent"), host.played);
    }
    let mut failed = Fake::new([]);
    assert!(failed.run().notice().contains("Play was not sent"));
    assert!(!failed.played);
    for reason in [
        Playback::Remote,
        Playback::LoggedOut,
        Playback::Ad,
        Playback::NoMatch,
        Playback::Unavailable,
    ] {
        let mut host = Fake::new([]);
        host.state = Err(reason.clone());
        assert_eq!(host.run(), reason);
        assert!(!host.played);
    }
}
