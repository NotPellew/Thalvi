//! Settled command grammar and cancellation at desktop boundaries.
use thalvi_desktop::control::{Intent, Service::{Spotify, YouTube}, StopEpoch};

#[test]
fn play_requires_a_whole_request_and_preserves_the_query() {
    for (words, service, query) in [
        ("Play Back in Black on Spotify.", Spotify, "Back in Black"),
        ("YouTube, play A & B", YouTube, "A & B"),
        ("on Spotify play One", Spotify, "One"),
        ("spiel Thunderstruck auf YouTube", YouTube, "Thunderstruck"),
        ("Spotify, spiele Über den Wolken", Spotify, "Über den Wolken"),
        ("auf YouTube spiel One", YouTube, "One"),
        ("play One, no, Two on Spotify", Spotify, "One, no, Two"),
    ] {
        assert_eq!(Intent::parse(words), Some(Intent::Play { service, query }), "{words}");
    }
    for words in ["book a flight", "play on Spotify", "play A on Apple", "Spotify play", "play A on Spotify actually cancel", "spiel A on Spotify"] {
        assert_eq!(Intent::parse(words), None, "{words}");
    }
}

#[test]
fn stopped_work_cannot_resume_with_the_next_request() {
    use std::sync::{Arc, Barrier};
    let epoch = StopEpoch::default();
    let old = epoch.request();
    let barrier = Arc::new(Barrier::new(2));
    let rendezvous = Arc::clone(&barrier);
    let worker = std::thread::spawn(move || {
        let mut effects = Vec::new();
        let result = old.step("restore", || {
            effects.push("restore");
            rendezvous.wait();
            rendezvous.wait();
        }).and_then(|()| old.step("foreground", || effects.push("foreground")));
        (result,effects)
    });
    barrier.wait();
    epoch.stop();
    let fresh = epoch.request();
    barrier.wait();
    let (result,effects) = worker.join().unwrap();
    assert_eq!(effects, ["restore"]);
    assert_eq!(result.unwrap_err().effect, Some("restore"));
    assert_eq!(fresh.step("foreground", || 42), Ok(42));
}
