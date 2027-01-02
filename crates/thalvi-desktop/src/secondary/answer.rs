//! Reads what a speech or writing server answers, without keeping more than the fields that are used.

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::value::RawValue;

use super::events::{Events, MAX_STREAMED};
use super::{Language, SecondaryError, Transcript};

/// The largest JSON answer read. A capture has at most an hour of speech, whose text is far smaller;
/// the rest is room for segments, timestamps and other fields a server adds.
const MAX_ANSWER_BYTES: usize = 4 << 20;

/// The whole body of `response`, or `None` once it breaks off or passes [`MAX_ANSWER_BYTES`].
#[expect(
    clippy::disallowed_methods,
    reason = "this is the reader with the limit"
)]
pub(crate) async fn read(mut response: reqwest::Response) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_ANSWER_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

/// The fields of `json` that `T` names, still unparsed, or none of them when it is no object. Parsing
/// it whole into a [`serde_json::Value`] can take a hundred times its size in memory.
pub(crate) fn fields<'a, T: Deserialize<'a> + Default>(json: &'a str) -> Option<T> {
    // Serde would also fill a struct from an array, by position.
    if json.trim_start().starts_with('{') {
        return serde_json::from_str(json).ok();
    }
    serde_json::from_str::<IgnoredAny>(json)
        .is_ok()
        .then(T::default)
}

/// The text of `field`, or none when it is missing or of another type.
pub(crate) fn string(field: Option<&RawValue>) -> Option<String> {
    serde_json::from_str(field?.get()).ok()
}

/// The first item of `list`. The others were checked as JSON with the whole answer.
pub(crate) fn first(list: Option<&RawValue>) -> Option<&RawValue> {
    let items = list?.get().strip_prefix('[')?;
    serde_json::Deserializer::from_str(items)
        .into_iter()
        .next()?
        .ok()
}

/// The fields of a transcription, or of one event of its stream.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Answer<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<&'a RawValue>,
    #[serde(borrow)]
    error: Option<&'a RawValue>,
    #[serde(borrow)]
    delta: Option<&'a RawValue>,
    #[serde(borrow)]
    pub(crate) text: Option<&'a RawValue>,
    #[serde(borrow)]
    choices: Option<&'a RawValue>,
    #[serde(borrow)]
    pub(crate) language: Option<&'a RawValue>,
    #[serde(borrow)]
    length_stop: Option<&'a RawValue>,
}

impl Answer<'_> {
    fn language(&self) -> Option<Language> {
        string(self.language).and_then(|name| Language::detected(&name))
    }

    /// Reads the optional `lengthStop` flag; another type is ignored and said once.
    fn length_stop(&self, warned: &mut bool) -> bool {
        match self.length_stop.map(RawValue::get) {
            None | Some("false") => false,
            Some("true") => true,
            Some(_) => {
                if !std::mem::replace(warned, true) {
                    tracing::warn!("ignored a lengthStop field that was not a boolean");
                }
                false
            }
        }
    }

    fn transcript(&self, text: Option<String>) -> Result<Transcript, SecondaryError> {
        Ok(Transcript {
            text: text.ok_or(SecondaryError::BadResponse)?,
            language: self.language(),
            length_stop: self.length_stop(&mut false),
        })
    }
}

/// `body` as a JSON answer.
pub(crate) fn parse(body: &[u8]) -> Option<Answer<'_>> {
    fields(std::str::from_utf8(body).ok()?)
}

/// The JSON answer of a transcription.
///
/// # Errors
/// [`SecondaryError::BadResponse`] when it is no JSON or has no text.
pub fn transcription(body: &[u8]) -> Result<Transcript, SecondaryError> {
    let answer = parse(body).ok_or(SecondaryError::BadResponse)?;
    answer.transcript(string(answer.text))
}

#[derive(Default, Deserialize)]
struct Choice<'a> {
    #[serde(borrow)]
    message: Option<&'a RawValue>,
}

#[derive(Default, Deserialize)]
struct Message<'a> {
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

/// The JSON answer of a chat completion, whose first choice is the text.
///
/// # Errors
/// [`SecondaryError::BadResponse`] when it is no JSON or has no text.
pub fn chat(body: &[u8]) -> Result<Transcript, SecondaryError> {
    let answer = parse(body).ok_or(SecondaryError::BadResponse)?;
    let text = first(answer.choices)
        .and_then(|choice| fields::<Choice<'_>>(choice.get())?.message)
        .and_then(|message| fields::<Message<'_>>(message.get())?.content);
    answer.transcript(string(text))
}

/// A transcription that is streamed as server-sent events.
#[derive(Default)]
pub struct Transcription {
    events: Events,
    text: String,
    language: Option<Language>,
    length_stop: bool,
    length_stop_warned: bool,
}

impl Transcription {
    pub fn push(&mut self, chunk: &[u8]) {
        self.events.push(chunk);
    }

    /// No more bytes come.
    pub fn finish(&mut self) {
        self.events.finish();
    }

    /// Whether the text is complete once [`read`](Self::read) has nothing more.
    #[must_use]
    pub fn over(&self) -> bool {
        self.events.over()
    }

    #[must_use]
    pub fn into_transcript(self) -> Transcript {
        Transcript {
            text: self.text,
            language: self.language,
            length_stop: self.length_stop,
        }
    }

    /// The text the next event adds, or `None` until more bytes come or the text is complete.
    ///
    /// # Errors
    /// [`SecondaryError::BadResponse`] when an event is no JSON, [`SecondaryError::ServerError`] when
    /// it reports one, or [`SecondaryError::TooLong`] when a line or the whole text passes 1 MiB.
    pub fn read(&mut self) -> Result<Option<&str>, SecondaryError> {
        while let Some(data) = self.events.next()? {
            let data = String::from_utf8_lossy(data);
            let event: Answer<'_> = fields(&data).ok_or(SecondaryError::BadResponse)?;
            let kind = string(event.kind);
            if event.error.is_some() || kind.as_deref() == Some("error") {
                return Err(SecondaryError::ServerError);
            }
            self.language = event.language().or(self.language);
            self.length_stop |= event.length_stop(&mut self.length_stop_warned);
            let before = self.text.len();
            match kind.as_deref() {
                Some("transcript.text.delta") => {
                    if let Some(delta) = string(event.delta) {
                        append(&mut self.text, &delta)?;
                        return Ok(Some(&self.text[before..]));
                    }
                }
                Some("transcript.text.done") => {
                    if let Some(text) = string(event.text) {
                        self.text.clear();
                        append(&mut self.text, &text)?;
                        self.events.stop();
                    }
                }
                None => {
                    if let Some(text) = string(event.text) {
                        if !self.text.is_empty()
                            && !self.text.ends_with(char::is_whitespace)
                            && !text.starts_with(char::is_whitespace)
                        {
                            append(&mut self.text, " ")?;
                        }
                        append(&mut self.text, &text)?;
                        return Ok(Some(&self.text[before..]));
                    }
                }
                Some(_) => {}
            }
        }
        Ok(None)
    }
}

fn append(transcript: &mut String, text: &str) -> Result<(), SecondaryError> {
    if transcript.len() + text.len() > MAX_STREAMED {
        return Err(SecondaryError::TooLong);
    }
    transcript.push_str(text);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::delivery::fakes::WarnLog;
    use crate::sync::locked;

    #[test]
    fn a_stream_warns_once_of_length_stops_that_are_not_boolean() {
        let warned = Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(WarnLog(Arc::clone(&warned)), || {
            let mut transcription = Transcription::default();
            transcription.push(&b"data: {\"text\": \"Hi\", \"lengthStop\": \"yes\"}\n".repeat(3));
            while transcription.read().expect("text").is_some() {}
        });
        assert_eq!(
            *locked(&warned),
            ["ignored a lengthStop field that was not a boolean"]
        );
    }
}
