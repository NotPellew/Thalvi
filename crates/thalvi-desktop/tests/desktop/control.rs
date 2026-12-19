//! Settled command grammar and cancellation at desktop boundaries.
use thalvi_desktop::control::{
    Intent,
    Service::{Spotify, YouTube},
};

#[test]
fn play_requires_a_whole_request_and_preserves_the_query() {
    for (words, service, query) in [
        ("Play Back in Black on Spotify.", Spotify, "Back in Black"),
        ("YouTube, play A & B", YouTube, "A & B"),
        ("Spotify. Play One.", Spotify, "One"),
        ("play Thunderstruck, on Spotify", Spotify, "Thunderstruck"),
        ("on Spotify play One", Spotify, "One"),
        ("spiel Thunderstruck auf YouTube", YouTube, "Thunderstruck"),
        (
            "Spotify, spiele Über den Wolken",
            Spotify,
            "Über den Wolken",
        ),
        ("auf YouTube spiel One", YouTube, "One"),
        ("play One, no, Two on Spotify", Spotify, "One, no, Two"),
    ] {
        assert_eq!(
            Intent::parse(words),
            Some(Intent::Play { service, query }),
            "{words}"
        );
    }
    for words in [
        "book a flight",
        "play on Spotify",
        "play A on Apple",
        "Spotify play",
        "play A on Spotify actually cancel",
        "spiel A on Spotify",
    ] {
        assert_eq!(Intent::parse(words), None, "{words}");
    }
}
