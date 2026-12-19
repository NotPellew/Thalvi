//! Spotify search URIs and explicit Play targets in the song results grid.

use crate::control::Playback;
use crate::host::uia::{Element, Handle, Pattern, State};

const BUTTON: i32 = 50_000;
const COMBO: i32 = 50_003;
const EDIT: i32 = 50_004;
const LINK: i32 = 50_005;
const GRID: i32 = 50_028;
const ITEM: i32 = 50_029;

pub(crate) struct SpotifySearchUri(String);

impl SpotifySearchUri {
    pub(crate) fn new(query: &str) -> Option<Self> {
        if query.chars().any(char::is_control) || query.trim().is_empty() {
            return None;
        }
        let words = search_terms(query);
        let mut uri = String::from("spotify:search:");
        for byte in words.bytes() {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                uri.push(char::from(byte));
            } else {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                uri.push('%');
                uri.push(char::from(HEX[usize::from(byte >> 4)]));
                uri.push(char::from(HEX[usize::from(byte & 15)]));
            }
        }
        Some(Self(uri))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

fn search_terms(query: &str) -> String {
    let mut words = query.trim().to_owned();
    let lower = words.to_ascii_lowercase();
    if let Some((i, len)) = [" by ", " von "]
        .into_iter()
        .filter_map(|prep| lower.rfind(prep).map(|i| (i, prep.len())))
        .max()
    {
        words.replace_range(i..i + len, " ");
    }
    words
}

pub(crate) struct Selected {
    pub title: String,
    pub artist: String,
    pub play: Handle,
}

fn words(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn recording(title: &str) -> &str {
    for sep in [" - ", " ("] {
        if let Some((base, suffix)) = title.rsplit_once(sep) {
            let suffix = words(suffix);
            if suffix
                .split_whitespace()
                .any(|s| matches!(s, "remaster" | "remastered"))
                && suffix
                    .split_whitespace()
                    .all(|s| matches!(s, "remaster" | "remastered") || s.parse::<u16>().is_ok())
            {
                return base;
            }
        }
    }
    title
}

struct Candidate<'a> {
    title: &'a str,
    artist: &'a str,
    play: &'a Handle,
    identity: (String, String),
    score: u8,
}

fn candidate<'a>(query: &str, row: &[&'a Element]) -> Option<Candidate<'a>> {
    let mut links = row.iter().filter(|e| e.role == LINK);
    let track = links.next()?;
    let performer = links.next()?;
    if track
        .value
        .as_deref()
        .is_some_and(|v| v.contains("/album/") || v.contains("/playlist/"))
    {
        return None;
    }
    let title = track.name.as_str();
    let artist = performer.name.as_str();
    let mut actions = row.iter().filter(|e| {
        e.role == BUTTON
            && e.states.contains(&State::Enabled)
            && e.patterns.contains(&Pattern::Invoke)
            && (e.name.strip_suffix(" wiedergeben") == Some(title)
                || e.name.strip_prefix("Play ") == Some(title))
    });
    let play = actions.next()?;
    if actions.next().is_some() {
        return None;
    }
    let requested = |word: &str| query.split_whitespace().any(|q| q == word);
    if row.iter().filter(|e| e.role == ITEM).any(|e| {
        words(&e.name).split_whitespace().any(|w| {
            matches!(
                w,
                "live"
                    | "remix"
                    | "cover"
                    | "karaoke"
                    | "instrumental"
                    | "acoustic"
                    | "akustik"
                    | "tribute"
                    | "sped"
                    | "slowed"
            ) && !requested(w)
        })
    }) {
        return None;
    }
    let name = words(recording(title));
    let by = words(artist);
    if name.is_empty() || by.is_empty() {
        return None;
    }
    let mut score = 0;
    for variant in [name.as_str(), words(title).as_str()] {
        if query == format!("{variant} by {by}") || query == format!("{variant} von {by}") {
            score = 100;
        } else if query == variant {
            score = score.max(90);
        }
    }
    Some(Candidate {
        title,
        artist,
        play: &play.handle,
        identity: (name, by),
        score,
    })
}

/// Only direct grid children define rows. Nested `DataItem` controls are cells, not competing results.
pub(crate) fn select(query: &str, elements: &[Element]) -> Option<Selected> {
    let mut groups: Vec<Option<usize>> = Vec::with_capacity(elements.len());
    let mut rows: Vec<Vec<&Element>> = Vec::new();
    for element in elements {
        let group = element.parent.and_then(|parent| {
            if element.role == ITEM && elements[parent].role == GRID {
                rows.push(Vec::new());
                Some(rows.len() - 1)
            } else {
                groups[parent]
            }
        });
        groups.push(group);
        if let Some(i) = group {
            rows[i].push(element);
        }
    }
    let query = words(query);
    let mut candidates = rows
        .iter()
        .filter_map(|row| candidate(&query, row))
        .collect::<Vec<_>>();
    candidates.sort_by_key(|c| std::cmp::Reverse(c.score));
    let best = candidates.first()?;
    if best.score < 90
        || candidates
            .iter()
            .any(|c| c.identity != best.identity && best.score - c.score < 15)
    {
        return None;
    }
    Some(Selected {
        title: best.title.to_owned(),
        artist: best.artist.to_owned(),
        play: best.play.clone(),
    })
}

pub(crate) fn ready(query: &str, elements: &[Element]) -> Result<bool, Playback> {
    let needle = search_terms(query).to_lowercase();
    let encoded = needle.replace(' ', "+");
    let mut found = false;
    for element in elements {
        for label in [&element.name, &element.help] {
            let text = label.trim().to_lowercase();
            if matches!(text.as_str(), "anmeldung" | "anmelden" | "log in" | "login") {
                return Err(Playback::LoggedOut);
            }
            if super::ad_label(&text) || text == "anzeige" {
                return Err(Playback::Ad);
            }
            let local = [
                "this computer",
                "dieser computer",
                "diesem computer",
                "diesen computer",
            ]
            .iter()
            .any(|phrase| text.ends_with(phrase));
            if !local
                && ([
                    "wiedergabe über ",
                    "wiedergabe auf ",
                    "wird auf ",
                    "hören auf ",
                    "verbunden mit ",
                    "listening on ",
                    "playing on ",
                    "du hörst auf ",
                    "aktuelles gerät:",
                    "wiedergabe mit ",
                    "playing from device ",
                    "listening via ",
                    "du hörst gerade auf ",
                ]
                .iter()
                .any(|prefix| text.starts_with(prefix))
                    || (text.starts_with("auf ") && text.ends_with(" abspielen")))
            {
                return Err(Playback::Remote);
            }
        }
        if matches!(element.role, COMBO | EDIT)
            && let Some(value) = &element.value
        {
            // Spotify exposes URI spaces as plus signs in the search field.
            let value = value.trim().to_lowercase();
            found |= value == needle || value == encoded;
        }
        found |= matches!(element.role, BUTTON | EDIT | 50_030)
            && element.name.to_lowercase().contains(&needle);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_encodes_one_query_without_command_syntax() {
        for (input, encoded) in [
            ("Yellow by Coldplay", "Yellow%20Coldplay"),
            (
                "Männer von Herbert Grönemeyer",
                "M%C3%A4nner%20Herbert%20Gr%C3%B6nemeyer",
            ),
            (
                "Grüße & Köln: ÄÖÜ",
                "Gr%C3%BC%C3%9Fe%20%26%20K%C3%B6ln%3A%20%C3%84%C3%96%C3%9C",
            ),
            ("AC/DC + 50%?#", "AC%2FDC%20%2B%2050%25%3F%23"),
            ("a-b_c.d~", "a-b_c.d~"),
        ] {
            assert_eq!(
                SpotifySearchUri::new(input).unwrap().as_str(),
                format!("spotify:search:{encoded}")
            );
        }
        for invalid in ["", "  ", "a\0b", "a\nb", "a\u{85}"] {
            assert!(SpotifySearchUri::new(invalid).is_none());
        }
    }

    fn node(role: i32, parent: Option<usize>, name: &str) -> Element {
        Element {
            handle: Handle(std::sync::Arc::default()),
            role,
            parent,
            name: name.into(),
            help: String::new(),
            automation_id: String::new(),
            value: None,
            states: vec![State::Enabled],
            bounds: [0; 4],
            patterns: vec![],
        }
    }

    #[test]
    fn search_must_belong_to_request_and_device_warnings_win() {
        let mut controls = [
            node(50_030, None, "Yellow Coldplay – Spotify"),
            node(BUTTON, None, "Connect"),
        ];
        assert_eq!(ready("Yellow by Coldplay", &controls), Ok(true));
        assert_eq!(ready("Back in Black", &controls), Ok(false));
        controls[0] = node(50_003, None, "Suche");
        controls[0].value = Some("Yellow+Coldplay".into());
        assert_eq!(ready("Yellow by Coldplay", &controls), Ok(true));
        assert_eq!(ready("Yellow by Cold", &controls), Ok(false));
        for (warning, reason) in [
            ("Wiedergabe über Handy", Playback::Remote),
            ("Listening on TV", Playback::Remote),
            ("Werbespot", Playback::Ad),
            ("Log in", Playback::LoggedOut),
        ] {
            controls[1].help = warning.into();
            assert_eq!(ready("Yellow by Coldplay", &controls), Err(reason));
        }
    }

    fn grid(songs: &[(&str, &str)]) -> Vec<Element> {
        let mut elements = vec![node(GRID, None, "Songs")];
        for _ in songs {
            elements.push(node(ITEM, Some(0), ""));
        }
        for i in 1..=songs.len() {
            elements.push(node(ITEM, Some(i), ""));
        }
        for (i, (title, artist)) in songs.iter().enumerate() {
            let cell = Some(1 + songs.len() + i);
            for (kind, name) in [("track", title), ("artist", artist)] {
                let mut link = node(LINK, cell, name);
                link.value = Some(format!("https://open.spotify.com/{kind}/{i}"));
                elements.push(link);
            }
            let mut play = node(BUTTON, cell, &format!("{title} wiedergeben"));
            play.patterns.push(Pattern::Invoke);
            elements.push(play);
        }
        elements
    }

    #[test]
    fn song_identity_and_version_must_match_without_a_close_rival() {
        let yellow = ("Yellow", "Coldplay");
        let live = ("Yellow - Live", "Coldplay");
        let remix = ("Yellow (Remix)", "Coldplay");
        for (query, rows, expected) in [
            ("Yellow by Coldplay", vec![("Coldplay", "Yellow")], None),
            ("Yellow by Coldplay", vec![("Yellow", "Other")], None),
            ("Yellow", vec![yellow, ("Yellow", "Other")], None),
            (
                "Yellow",
                vec![
                    live,
                    remix,
                    ("Yellow - Cover", "Tribute"),
                    ("Yellow (Instrumental)", "Coldplay"),
                    ("Yellow - Karaoke", "Coldplay"),
                ],
                None,
            ),
            ("Yellow live by Coldplay", vec![yellow, live], Some(1)),
            ("Yellow remix", vec![remix, yellow], Some(0)),
            ("yellow VON coldplay", vec![live, yellow], Some(1)),
            ("Yellow", vec![yellow; 20], Some(0)),
            (
                "Yellow by Coldplay",
                vec![("Yellow - 2020 Remaster", "Coldplay"), yellow],
                Some(0),
            ),
        ] {
            let elements = grid(&rows);
            let actual = select(query, &elements);
            assert_eq!(
                actual.as_ref().map(|s| &s.play),
                expected.map(|i| &elements[3 + 2 * rows.len() + 3 * i].handle),
                "{query} {rows:?}"
            );
        }
    }

    #[test]
    fn play_stays_with_its_own_song_even_when_siblings_have_the_same_label() {
        let query = "Männer von Herbert Grönemeyer";
        let mut results = vec![("Other", "Someone"); 166];
        results.push(("Männer", "Herbert Grönemeyer"));
        let large = grid(&results);
        let scope = crate::host::uia::Scope::SearchResults(query.into());
        assert!(large.len() <= usize::from(scope.max_count()));
        assert_eq!(
            select(query, &large).unwrap().play,
            large.last().unwrap().handle
        );

        let mut elements = grid(&[("Yellow", "Coldplay"); 2]);
        elements[7].patterns.clear();
        elements[8].value = None;
        elements[9].value = None;
        elements[4].name = "Yellow - Live".into();
        assert!(select("Yellow", &elements).is_none());
        elements[4].name.clear();
        elements[10].name = "Play Yellow".into();
        let found = select("Yellow by Coldplay", &elements).unwrap();
        assert_eq!(found.play, elements[10].handle);
        assert_eq!(
            (found.title.as_str(), found.artist.as_str()),
            ("Yellow", "Coldplay")
        );
        elements[10].name = "Pause Yellow".into();
        assert!(select("Yellow", &elements).is_none());
        elements[10].name = "Yellow wiedergeben".into();
        elements[8].value = Some("https://open.spotify.com/album/2".into());
        assert!(select("Yellow", &elements).is_none());
        elements[8].value = Some("https://open.spotify.com/track/2".into());
        elements[9].parent = Some(3);
        assert!(select("Yellow", &elements).is_none());
    }
}
