//! Owns the realtime ASR client: the handshake, audio, and the events the recognizer sends back.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{self, Message};

/// Bounds the whole attempt: reaching the recognizer, the WebSocket upgrade and the session reply.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// A completed transcript and, when the server sent valid ones, one confidence per word.
#[derive(Debug, Clone, PartialEq)]
pub struct FinalTranscript {
    text: String,
    scores: Option<Box<[f64]>>,
}

impl FinalTranscript {
    /// A transcript with one confidence per whitespace-separated word of `text`, or `None`
    /// when the number of scores does not match the number of words.
    #[must_use]
    pub fn scored(text: impl Into<String>, scores: impl IntoIterator<Item = f64>) -> Option<Self> {
        let text = text.into();
        let scores: Box<[f64]> = scores.into_iter().collect();
        (scores.len() == text.split_whitespace().count()).then_some(Self {
            text,
            scores: Some(scores),
        })
    }

    /// The transcript text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// One confidence per word of the transcript, in order, when the server sent them.
    #[must_use]
    pub fn scores(&self) -> Option<&[f64]> {
        self.scores.as_deref()
    }
}

impl From<String> for FinalTranscript {
    fn from(text: String) -> Self {
        Self { text, scores: None }
    }
}

impl From<&str> for FinalTranscript {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// One event from the recognizer.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The user started speaking.
    SpeechStart,
    /// The user stopped speaking.
    SpeechEnd,
    /// A cumulative partial transcript; replaces the previous partial.
    Partial {
        /// The partial transcript text.
        text: String,
    },
    /// A completed user turn.
    SpeechComplete {
        /// The completed transcript text and its per-word confidences, when valid.
        transcript: FinalTranscript,
        /// Whether the server cut the transcript short at its length limit.
        length_stop: bool,
    },
    /// A recognizer-side failure; the connection stays usable.
    Error {
        /// Plain-words failure detail from the recognizer.
        message: String,
    },
}

/// A recognizer connection failure.
#[derive(Debug)]
pub enum Error {
    /// The recognizer could not be reached.
    Connect(tungstenite::Error),
    /// The connection must not be retried (close code 1008).
    Fatal(String),
    /// The connection may be re-established.
    Retryable(String),
    /// The recognizer answered the handshake with an error of its own, in its words.
    Refused(String),
    /// The recognizer did not finish the handshake before the deadline.
    Timeout,
    /// The recognizer sent something that is not the protocol.
    Protocol(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect(error) => write!(f, "recognizer connect failed: {error}"),
            Self::Fatal(message)
            | Self::Retryable(message)
            | Self::Refused(message)
            | Self::Protocol(message) => f.write_str(message),
            Self::Timeout => f.write_str("recognizer handshake timed out"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    fn retryable(message: impl Into<String>) -> Self {
        Self::Retryable(message.into())
    }
}

/// What a recognizer is asked for, and what it was told to favour.
#[derive(Debug, Clone, Copy)]
pub struct Handshake<'a> {
    pub url: &'a str,
    pub model: &'a str,
    pub api_key: &'a str,
    /// Sent to recognizers that announce phrase boosting; others never see it.
    pub phrases: &'a [String],
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// An open realtime ASR connection, past its handshake.
pub struct Connection {
    socket: Socket,
    boosts_phrases: bool,
}

impl Connection {
    /// Connects, sends the session request and waits for the recognizer to accept it.
    ///
    /// # Errors
    /// Fails when the recognizer cannot be reached, refuses the session, answers the
    /// handshake with anything else, or takes longer than 10 seconds over all of it.
    pub async fn open(handshake: Handshake<'_>) -> Result<Self, Error> {
        tokio::time::timeout(OPEN_TIMEOUT, Self::shake_hands(handshake))
            .await
            .map_err(|_| Error::Timeout)?
    }

    async fn shake_hands(handshake: Handshake<'_>) -> Result<Self, Error> {
        let (mut socket, _response) = tokio_tungstenite::connect_async(handshake.url)
            .await
            .map_err(Error::Connect)?;
        let init = json!({
            "authorization": { "accessToken": format!("Bearer {}", handshake.api_key) },
            "audioEncoding": "PCM_24KHZ",
            "model": handshake.model,
            "mode": "ENDPOINTING",
        });
        socket
            .send(Message::Text(init.to_string().into()))
            .await
            .map_err(|error| Error::retryable(format!("recognizer handshake failed: {error}")))?;
        match socket.next().await {
            Some(Ok(Message::Text(text))) => {
                let value: Value = serde_json::from_str(&text).map_err(|error| {
                    Error::Protocol(format!("recognizer handshake was not JSON: {error}"))
                })?;
                if value.get("sessionId").is_some() {
                    let boosts_phrases =
                        value.get("phraseBoosting").and_then(Value::as_bool) == Some(true);
                    // Meta's recognizer doesn't announce boosting and never sees this message.
                    if boosts_phrases && !handshake.phrases.is_empty() {
                        let message = json!({"type": "phrases", "phrases": handshake.phrases});
                        socket
                            .send(Message::Text(message.to_string().into()))
                            .await
                            .map_err(|error| {
                                Error::retryable(format!("recognizer handshake failed: {error}"))
                            })?;
                    }
                    Ok(Self {
                        socket,
                        boosts_phrases,
                    })
                } else if value.get("type").and_then(Value::as_str) == Some("error") {
                    let message = value
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("recognizer rejected the session");
                    Err(Error::Refused(message.to_string()))
                } else {
                    Err(Error::Protocol(
                        "recognizer handshake did not contain a sessionId".to_string(),
                    ))
                }
            }
            Some(Ok(Message::Close(frame))) => Err(close_error(frame.as_ref())),
            Some(Ok(_)) => Err(Error::Protocol(
                "recognizer handshake had an unexpected frame".to_string(),
            )),
            Some(Err(error)) => Err(Error::retryable(format!(
                "recognizer handshake failed: {error}"
            ))),
            None => Err(Error::retryable("recognizer closed during handshake")),
        }
    }

    /// Whether the recognizer announced that it boosts a word list.
    #[must_use]
    pub fn boosts_phrases(&self) -> bool {
        self.boosts_phrases
    }

    /// Forwards one chunk of 24 kHz little-endian PCM.
    ///
    /// # Errors
    /// Fails when the connection can no longer be written to.
    pub async fn send_audio(&mut self, audio: Vec<u8>) -> Result<(), Error> {
        self.socket
            .send(Message::Binary(audio.into()))
            .await
            .map_err(|error| Error::retryable(format!("recognizer send failed: {error}")))
    }

    /// Waits for the next event; `None` never happens while the connection lives, because an
    /// ending connection is reported as an error.
    pub async fn next_event(&mut self) -> Option<Result<Event, Error>> {
        loop {
            match self.socket.next().await {
                Some(Ok(Message::Text(text))) => {
                    if let Some(event) = parse_event(&text) {
                        return Some(event);
                    }
                }
                Some(Ok(Message::Close(frame))) => return Some(Err(close_error(frame.as_ref()))),
                Some(Ok(_)) => {}
                Some(Err(error)) => {
                    return Some(Err(Error::retryable(format!(
                        "recognizer connection failed: {error}"
                    ))));
                }
                None => return Some(Err(Error::retryable("recognizer connection closed"))),
            }
        }
    }

    /// Ends the session and closes the connection; best effort.
    pub async fn close(&mut self) {
        let _ = self
            .socket
            .send(Message::Text(r#"{"type":"endStream"}"#.into()))
            .await;
        let _ = self.socket.close(None).await;
    }
}

fn close_error(frame: Option<&CloseFrame>) -> Error {
    let (code, reason) = frame.map_or((0_u16, String::new()), |frame| {
        (u16::from(frame.code), frame.reason.to_string())
    });
    let detail = if reason.is_empty() {
        format!("recognizer closed the connection (code {code})")
    } else {
        format!("recognizer closed the connection (code {code}): {reason}")
    };
    if code == u16::from(CloseCode::Policy) {
        Error::Fatal(detail)
    } else {
        Error::Retryable(detail)
    }
}

/// Parses one recognizer text frame; ignored frames return `None`.
#[must_use]
pub fn parse_event(text: &str) -> Option<Result<Event, Error>> {
    let value: Value = match serde_json::from_str(text)
        .or_else(|error| serde_json::from_str(&null_non_finite(text)).map_err(|_| error))
    {
        Ok(value) => value,
        Err(error) => {
            return Some(Err(Error::Protocol(format!(
                "recognizer sent invalid JSON: {error}"
            ))));
        }
    };
    let transcript = || {
        value
            .get("transcript")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    match value.get("type").and_then(Value::as_str) {
        Some("speechStart") => Some(Ok(Event::SpeechStart)),
        Some("speechEnd") => Some(Ok(Event::SpeechEnd)),
        Some("transcript") => Some(Ok(Event::Partial { text: transcript() })),
        Some("speechComplete") => {
            let text = transcript();
            let scores = word_scores(&value, &text).unwrap_or_else(|reason| {
                tracing::warn!("dropped word confidence scores: {reason}");
                None
            });
            if scores.is_some() {
                tracing::info!("accepted word confidence scores");
            }
            Some(Ok(Event::SpeechComplete {
                transcript: FinalTranscript { text, scores },
                length_stop: length_stop(&value),
            }))
        }
        Some("error") => Some(Ok(Event::Error {
            message: value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("speech recognition failed")
                .to_string(),
        })),
        _ => None,
    }
}

/// Replaces each number outside a string that is not finite with `null`: Python's `json.dumps`
/// writes `NaN` and `Infinity` bare, and `serde_json` refuses those and `1e400` with the whole frame.
fn null_non_finite(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let (mut quoted, mut escaped, mut bare_from) = (false, false, 0);
    for character in text.chars() {
        if !quoted && !character.is_ascii_alphanumeric() && !matches!(character, '+' | '-' | '.') {
            if kept[bare_from..]
                .parse::<f64>()
                .is_ok_and(|number| !number.is_finite())
            {
                kept.truncate(bare_from);
                kept.push_str("null");
            }
            bare_from = kept.len() + character.len_utf8();
        }
        kept.push(character);
        if character == '"' && !escaped {
            quoted = !quoted;
            bare_from = kept.len();
        }
        escaped = character == '\\' && !escaped;
    }
    kept
}

/// Reads the optional `words` list of a completed transcript; `Ok(None)` when absent, else the
/// reason the scores were dropped, naming neither the transcript text nor any score.
fn word_scores(value: &Value, text: &str) -> Result<Option<Box<[f64]>>, &'static str> {
    let Some(words) = value.get("words") else {
        return Ok(None);
    };
    let entries = words.as_array().ok_or("the words field was not a list")?;
    let mut transcript_words = text.split_whitespace();
    let mut scores = Vec::with_capacity(entries.len());
    for entry in entries {
        let entry = entry.as_object().ok_or("a word entry was not an object")?;
        let word = entry
            .get("word")
            .and_then(Value::as_str)
            .ok_or("a word was missing or not text")?;
        if transcript_words.next() != Some(word) {
            return Err("the words did not match the transcript");
        }
        let confidence = entry
            .get("confidence")
            .ok_or("a confidence was missing")?
            .as_f64()
            .ok_or("a confidence was not a number")?;
        if !(0.0..=1.0).contains(&confidence) {
            return Err("a confidence was outside 0 to 1");
        }
        scores.push(confidence);
    }
    if transcript_words.next().is_some() {
        return Err("the words did not match the transcript");
    }
    Ok(Some(scores.into_boxed_slice()))
}

/// Reads the optional `lengthStop` flag; a field of another type is ignored and said once.
fn length_stop(value: &Value) -> bool {
    match value.get("lengthStop") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            tracing::warn!("ignored a lengthStop field that was not a boolean");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, Event, FinalTranscript, parse_event};
    use serde_json::Value;

    #[test]
    fn parses_events_and_ignores_progress_frames() {
        let fixture: Value =
            serde_json::from_str(include_str!("../fixtures/wire-format.json")).unwrap();
        let server = &fixture["serverToClient"];
        let cases = [
            ("speechStart", Event::SpeechStart),
            ("speechEnd", Event::SpeechEnd),
            (
                "transcript",
                Event::Partial {
                    text: server["transcript"]["transcript"].as_str().unwrap().into(),
                },
            ),
            (
                "speechComplete",
                Event::SpeechComplete {
                    transcript: server["speechComplete"]["transcript"]
                        .as_str()
                        .unwrap()
                        .into(),
                    length_stop: false,
                },
            ),
            (
                "speechCompleteWords",
                Event::SpeechComplete {
                    transcript: FinalTranscript::scored("Hello there.", [0.92, 0.41]).unwrap(),
                    length_stop: false,
                },
            ),
            (
                "speechCompleteLengthStop",
                Event::SpeechComplete {
                    transcript: server["speechCompleteLengthStop"]["transcript"]
                        .as_str()
                        .unwrap()
                        .into(),
                    length_stop: true,
                },
            ),
            (
                "speechCompleteWrongType",
                Event::SpeechComplete {
                    transcript: server["speechCompleteWrongType"]["transcript"]
                        .as_str()
                        .unwrap()
                        .into(),
                    length_stop: false,
                },
            ),
            (
                "error",
                Event::Error {
                    message: server["error"]["message"].as_str().unwrap().into(),
                },
            ),
        ];
        for (name, expected) in cases {
            let frame = server.get(name).unwrap().to_string();
            assert_eq!(
                parse_event(&frame).map(Result::unwrap),
                Some(expected),
                "{name}"
            );
        }
        assert_eq!(
            parse_event(r#"{"type":"transcript","transcript":"hel","final":false}"#)
                .map(Result::unwrap),
            Some(Event::Partial { text: "hel".into() })
        );
        assert_eq!(
            parse_event(
                r#"{"type":"transcript","transcript":"hel","words":[{"word":"hel","confidence":0.5}]}"#
            )
            .map(Result::unwrap),
            Some(Event::Partial { text: "hel".into() }),
            "a words field on a partial is ignored"
        );
        assert_eq!(
            parse_event(r#"{"type":"audioProgress"}"#).map(Result::unwrap),
            None
        );
        assert!(
            matches!(parse_event("{oops"), Some(Err(Error::Protocol(_)))),
            "a frame that is not JSON is a protocol error, not an ignored frame"
        );
    }

    #[test]
    fn drops_invalid_word_scores_and_keeps_the_transcript() {
        let cases = [
            (
                "the field has the wrong shape",
                r#"{"type":"speechComplete","transcript":"Hello there.","words":{"Hello":0.9}}"#,
            ),
            (
                "an entry has the wrong shape",
                r#"{"type":"speechComplete","transcript":"Hello there.","words":[{"word":"Hello","confidence":0.9},"there."]}"#,
            ),
            (
                "the words differ from the transcript",
                r#"{"type":"speechComplete","transcript":"Hello there.","words":[{"word":"Hello","confidence":0.9},{"word":"here.","confidence":0.4}]}"#,
            ),
            (
                "the words list is short",
                r#"{"type":"speechComplete","transcript":"Hello there.","words":[{"word":"Hello","confidence":0.9}]}"#,
            ),
            (
                "a confidence is missing",
                r#"{"type":"speechComplete","transcript":"Hello there.","words":[{"word":"Hello","confidence":0.9},{"word":"there."}]}"#,
            ),
            (
                "a confidence is not a number",
                r#"{"type":"speechComplete","transcript":"Hello there.","words":[{"word":"Hello","confidence":"0.9"},{"word":"there.","confidence":0.4}]}"#,
            ),
            (
                "a confidence is outside 0 to 1",
                r#"{"type":"speechComplete","transcript":"Hello there.","words":[{"word":"Hello","confidence":0.9},{"word":"there.","confidence":1.4}]}"#,
            ),
            (
                "a confidence overflows",
                r#"{"type":"speechComplete","transcript":"Hello there.","words":[{"word":"Hello","confidence":-1e400},{"word":"there.","confidence":0.4}]}"#,
            ),
            (
                "a confidence is a bare NaN",
                r#"{"type":"speechComplete","transcript":"Hello there.","words":[{"word":"Hello","confidence":0.9},{"word":"there.","confidence":NaN}]}"#,
            ),
            (
                "a confidence is a bare -Infinity",
                r#"{"type":"speechComplete","transcript":"Hello there.","words":[{"word":"Hello","confidence": -Infinity },{"word":"there.","confidence":0.4}]}"#,
            ),
            (
                "a confidence is negative",
                r#"{"type":"speechComplete","transcript":"Hello there.","words":[{"word":"Hello","confidence":-0.1},{"word":"there.","confidence":0.4}]}"#,
            ),
        ];
        for (case, frame) in cases {
            assert_eq!(
                parse_event(frame).map(Result::unwrap),
                Some(Event::SpeechComplete {
                    transcript: "Hello there.".into(),
                    length_stop: false,
                }),
                "{case}"
            );
        }
        assert_eq!(
            parse_event(
                r#"{"type":"speechComplete","transcript":"Say \"NaN, 1e400\" \\","words":[{"word":"Say","confidence":NaN}]}"#
            )
            .map(Result::unwrap),
            Some(Event::SpeechComplete {
                transcript: r#"Say "NaN, 1e400" \"#.into(),
                length_stop: false,
            }),
            "a number spelled inside the transcript stays"
        );
    }
}
