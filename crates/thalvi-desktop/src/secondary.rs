//! Owns an OpenAI-compatible speech server's validated settings and the requests that transcribe a capture through it.

use std::{fmt, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};

use crate::{frame::Frame, keyring::ApiKey, openai_live::Previews, recognizer::Upsampler};

pub(crate) mod lines;

use lines::{LineTooLong, Lines, MAX_STREAMED};

/// What a request is given besides one second per second of audio.
const BASE_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest JSON answer read. A capture has at most an hour of speech, whose text is far smaller;
/// the rest is room for segments, timestamps and other fields a server adds.
const MAX_ANSWER_BYTES: usize = 4 << 20;
const SAMPLE_RATE: u32 = 24_000;
const BOUNDARY: &str = "thalvi-capture-boundary-7d1f0c2a9b3e";

/// What a request for a capture of `frames` frames is given: ten seconds and a second per second of audio.
pub(crate) fn request_timeout(frames: usize) -> Duration {
    BASE_TIMEOUT + crate::frame::audio_time(frames)
}

/// `url` as an endpoint's base address without a trailing slash, when it is an `http` or `https`
/// URL with a host and no credentials, query or fragment.
pub(crate) fn base_url(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    (matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none())
    .then(|| parsed.as_str().trim_end_matches('/').to_string())
}

/// Whether `to` is on the server that answered for `from`: the same host and port, or its `https`
/// side. [`reqwest::Url::port`] is `None` for a scheme's own port, so 80 to 443 counts as the same.
fn same_server(from: &reqwest::Url, to: &reqwest::Url) -> bool {
    from.host() == to.host()
        && from.port() == to.port()
        && (from.scheme() == to.scheme() || to.scheme() == "https")
}

/// The client that sends captures and words to the servers named in Settings. It follows a redirect
/// only on the same server; any other redirect is the answer, and fails by its status.
///
/// # Errors
/// The system's TLS or resolver setup could not be loaded.
pub fn provider_client() -> reqwest::Result<reqwest::Client> {
    let policy = Policy::custom(|attempt| {
        let stays = attempt
            .previous()
            .last()
            .is_some_and(|from| same_server(from, attempt.url()));
        if stays {
            Policy::default().redirect(attempt)
        } else {
            attempt.stop()
        }
    });
    reqwest::Client::builder().redirect(policy).build()
}

/// Why a speech server's settings were refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SecondarySttError {
    #[error(
        "The speech server address must be an http or https URL with a host, no credentials, query or fragment."
    )]
    Url,
    #[error("The speech server model must be nonempty text.")]
    Model,
}

/// Settings of an OpenAI-compatible speech server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecondaryStt {
    url: String,
    model: String,
    api_key: ApiKey,
}

impl SecondaryStt {
    /// # Errors
    /// Fails when `url` is not an `http` or `https` base URL without credentials, query or fragment,
    /// or `model` is blank.
    pub fn new(
        url: &str,
        model: &str,
        api_key: impl Into<ApiKey>,
    ) -> Result<Self, SecondarySttError> {
        let url = base_url(url).ok_or(SecondarySttError::Url)?;
        let model = model.trim();
        if model.is_empty() {
            return Err(SecondarySttError::Model);
        }
        Ok(Self {
            url,
            model: model.to_string(),
            api_key: api_key.into(),
        })
    }

    /// The endpoint's base address.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.url
    }

    #[must_use]
    pub fn api_key(&self) -> &ApiKey {
        &self.api_key
    }

    pub(crate) fn api_key_mut(&mut self) -> &mut ApiKey {
        &mut self.api_key
    }

    /// The model named in each request.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }
}

/// Every assigned ISO 639-1 code.
const ISO_639_1: &str = "aa ab ae af ak am an ar as av ay az ba be bg bi bm bn bo br bs ca ce ch co cr cs cu cv cy da de dv dz ee el en eo es et eu fa ff fi fj fo fr fy ga gd gl gn gu gv ha he hi ho hr ht hu hy hz ia id ie ig ii ik io is it iu ja jv ka kg ki kj kk kl km kn ko kr ks ku kv kw ky la lb lg li ln lo lt lu lv mg mh mi mk ml mn mr ms mt my na nb nd ne ng nl nn no nr nv ny oc oj om or os pa pi pl ps pt qu rm rn ro ru rw sa sc sd se sg si sk sl sm sn so sq sr ss st su sv sw ta te tg th ti tk tl tn to tr ts tt tw ty ug uk ur uz ve vi vo wa wo xh yi yo za zh zu";

/// The English names transcription APIs report for the languages they detect.
const LANGUAGE_NAMES: &[(&str, &str)] = &[
    ("afrikaans", "af"),
    ("albanian", "sq"),
    ("amharic", "am"),
    ("arabic", "ar"),
    ("armenian", "hy"),
    ("assamese", "as"),
    ("azerbaijani", "az"),
    ("bashkir", "ba"),
    ("basque", "eu"),
    ("belarusian", "be"),
    ("bengali", "bn"),
    ("bosnian", "bs"),
    ("breton", "br"),
    ("bulgarian", "bg"),
    ("burmese", "my"),
    ("catalan", "ca"),
    ("chinese", "zh"),
    ("croatian", "hr"),
    ("czech", "cs"),
    ("danish", "da"),
    ("dutch", "nl"),
    ("english", "en"),
    ("estonian", "et"),
    ("faroese", "fo"),
    ("finnish", "fi"),
    ("french", "fr"),
    ("galician", "gl"),
    ("georgian", "ka"),
    ("german", "de"),
    ("greek", "el"),
    ("gujarati", "gu"),
    ("haitian creole", "ht"),
    ("hausa", "ha"),
    ("hebrew", "he"),
    ("hindi", "hi"),
    ("hungarian", "hu"),
    ("icelandic", "is"),
    ("indonesian", "id"),
    ("italian", "it"),
    ("japanese", "ja"),
    ("javanese", "jv"),
    ("kannada", "kn"),
    ("kazakh", "kk"),
    ("khmer", "km"),
    ("korean", "ko"),
    ("lao", "lo"),
    ("latin", "la"),
    ("latvian", "lv"),
    ("lingala", "ln"),
    ("lithuanian", "lt"),
    ("luxembourgish", "lb"),
    ("macedonian", "mk"),
    ("malagasy", "mg"),
    ("malay", "ms"),
    ("malayalam", "ml"),
    ("maltese", "mt"),
    ("maori", "mi"),
    ("marathi", "mr"),
    ("mongolian", "mn"),
    ("nepali", "ne"),
    ("norwegian", "no"),
    ("nynorsk", "nn"),
    ("occitan", "oc"),
    ("pashto", "ps"),
    ("persian", "fa"),
    ("polish", "pl"),
    ("portuguese", "pt"),
    ("punjabi", "pa"),
    ("romanian", "ro"),
    ("russian", "ru"),
    ("sanskrit", "sa"),
    ("serbian", "sr"),
    ("shona", "sn"),
    ("sindhi", "sd"),
    ("sinhala", "si"),
    ("slovak", "sk"),
    ("slovenian", "sl"),
    ("somali", "so"),
    ("spanish", "es"),
    ("sundanese", "su"),
    ("swahili", "sw"),
    ("swedish", "sv"),
    ("tagalog", "tl"),
    ("tajik", "tg"),
    ("tamil", "ta"),
    ("tatar", "tt"),
    ("telugu", "te"),
    ("thai", "th"),
    ("tibetan", "bo"),
    ("turkish", "tr"),
    ("turkmen", "tk"),
    ("ukrainian", "uk"),
    ("urdu", "ur"),
    ("uzbek", "uz"),
    ("vietnamese", "vi"),
    ("welsh", "cy"),
    ("yiddish", "yi"),
    ("yoruba", "yo"),
];

/// An assigned two-letter ISO 639-1 language code, kept lower-case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Language(&'static str);

/// Why a language was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the language must be a two-letter ISO 639-1 code such as de, or empty.")]
pub struct LanguageError;

impl Language {
    /// The lower-case ISO 639-1 code.
    #[must_use]
    pub const fn code(self) -> &'static str {
        self.0
    }

    /// `text` as a language code, or none when it is blank.
    ///
    /// # Errors
    /// Fails unless `text` is blank or an assigned ISO 639-1 code, in any case.
    pub fn parse(text: &str) -> Result<Option<Self>, LanguageError> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        ISO_639_1
            .split(' ')
            .find(|code| code.eq_ignore_ascii_case(text))
            .map(|code| Some(Self(code)))
            .ok_or(LanguageError)
    }

    /// The language a transcription endpoint reported: an ISO 639-1 code or the English name
    /// its API writes, in any case; none when it is blank or unknown.
    #[must_use]
    pub fn detected(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if let Ok(code) = Self::parse(text) {
            return code;
        }
        LANGUAGE_NAMES
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(text))
            .map(|(_, code)| Self(code))
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// A transcription's text, the language the endpoint reported for it, and whether it was cut short.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transcript {
    pub text: String,
    pub language: Option<Language>,
    pub length_stop: bool,
}

/// How a live OpenAI-compatible entry sends the capture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LiveRequest {
    /// A streaming multipart upload to `/audio/transcriptions`.
    #[default]
    Transcriptions,
    /// One JSON request to `/chat/completions` with the WAV as `input_audio`.
    Chat,
}

impl LiveRequest {
    /// The name the file and the metrics use.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Transcriptions => "transcriptions",
            Self::Chat => "chat",
        }
    }
}

/// A live OpenAI-compatible entry: where it listens, how it asks and in which language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenAiLive {
    pub settings: SecondaryStt,
    pub request: LiveRequest,
    pub language: Option<Language>,
}

/// Why a speech server's request produced no text.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SecondaryError {
    #[error("The transcription server's secure connection failed. {0}")]
    Certificate(crate::report::CertificateProblem),
    #[error("The transcription took too long.")]
    Timeout,
    #[error("The transcription server could not be reached.")]
    Unreachable,
    #[error("The transcription server failed with status {0}.")]
    Status(u16),
    #[error("The transcription server reported an error.")]
    ServerError,
    #[error("The transcription server returned an unexpected answer.")]
    BadResponse,
    #[error("The transcription server sent more text than a dictation can have.")]
    TooLong,
}

impl From<LineTooLong> for SecondaryError {
    fn from(_: LineTooLong) -> Self {
        Self::TooLong
    }
}

impl SecondaryError {
    fn connection(error: &reqwest::Error) -> Self {
        crate::report::CertificateProblem::from_error(error)
            .map_or(Self::Unreachable, Self::Certificate)
    }
}

/// 24 kHz mono 16-bit WAV of the captured frames, upsampled exactly as the live stream was.
fn wav(frames: &[Frame]) -> Vec<u8> {
    let mut upsampler = Upsampler::default();
    let pcm: Vec<u8> = frames
        .iter()
        .flat_map(|frame| upsampler.push(frame))
        .flat_map(i16::to_le_bytes)
        .collect();
    let length = u32::try_from(pcm.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&length.saturating_add(36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&length.to_le_bytes());
    out.extend_from_slice(&pcm);
    out
}

/// The language an answer names, as a code or as an API's English name.
fn detected_language(answer: &Value) -> Option<Language> {
    answer
        .get("language")
        .and_then(Value::as_str)
        .and_then(Language::detected)
}

/// Reads the optional `lengthStop` flag; another type is ignored and said once.
fn length_stop_flag(answer: &Value, warned: &mut bool) -> bool {
    match answer.get("lengthStop") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            if !*warned {
                *warned = true;
                tracing::warn!("ignored a lengthStop field that was not a boolean");
            }
            false
        }
    }
}

/// Sends the capture as the entry's request kind. A transcriptions request streams: it shows
/// the text so far as SSE arrives. A chat request shows nothing before its one answer.
///
/// # Errors
///
/// Returns an error when the endpoint is unreachable, rejects the request, times out, or returns
/// an unsupported response.
pub(crate) async fn request_audio(
    client: &reqwest::Client,
    entry: &OpenAiLive,
    frames: &[Frame],
    prompt: &str,
    previews: &mut Previews,
) -> Result<Transcript, SecondaryError> {
    match entry.request {
        LiveRequest::Transcriptions => {
            transcribe_stream(client, entry, frames, prompt, previews).await
        }
        LiveRequest::Chat => transcribe_chat(client, entry, frames, prompt).await,
    }
}

async fn transcribe_stream(
    client: &reqwest::Client,
    entry: &OpenAiLive,
    frames: &[Frame],
    prompt: &str,
    previews: &mut Previews,
) -> Result<Transcript, SecondaryError> {
    let settings = &entry.settings;
    let language = entry.language.map_or_else(String::new, |language| {
        format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{language}\r\n")
    });
    let hint = if prompt.is_empty() {
        String::new()
    } else {
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\n{prompt}\r\n"
        )
    };
    let mut body = format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{}\r\n--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"stream\"\r\n\r\ntrue\r\n{language}{hint}--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"capture.wav\"\r\nContent-Type: audio/wav\r\n\r\n", settings.model).into_bytes();
    body.extend_from_slice(&wav(frames));
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    let mut request = client
        .post(format!("{}/audio/transcriptions", settings.url))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .header("Accept", "text/event-stream, application/json")
        .body(body);
    let key = settings.api_key.value();
    if !key.is_empty() {
        request = request.bearer_auth(key);
    }
    let upload = async {
        let response = request
            .send()
            .await
            .map_err(|error| SecondaryError::connection(&error))?;
        if !response.status().is_success() {
            return Err(SecondaryError::Status(response.status().as_u16()));
        }
        read_transcription(response, previews).await
    };
    tokio::time::timeout(request_timeout(frames.len()), upload)
        .await
        .map_err(|_| SecondaryError::Timeout)?
}

fn append(transcript: &mut String, text: &str) -> Result<(), SecondaryError> {
    if transcript.len() + text.len() > MAX_STREAMED {
        return Err(SecondaryError::TooLong);
    }
    transcript.push_str(text);
    Ok(())
}

/// The fields of a JSON answer that are used, still unparsed. Parsing a whole answer into a
/// [`Value`] can take a hundred times its size in memory.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Answer<'a> {
    #[serde(borrow)]
    text: Option<&'a RawValue>,
    #[serde(borrow)]
    choices: Option<&'a RawValue>,
    #[serde(borrow)]
    language: Option<&'a RawValue>,
    #[serde(borrow)]
    length_stop: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Choice<'a> {
    #[serde(borrow)]
    message: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

/// `json` as a `T` when it is an object. Serde would also fill a struct from an array, by position.
fn object<'a, T: Deserialize<'a>>(json: &'a str) -> Option<T> {
    if !json.trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str(json).ok()
}

/// The text of `field`, or none when it is missing or of another type.
fn string(field: Option<&RawValue>) -> Option<String> {
    serde_json::from_str(field?.get()).ok()
}

/// The text of a chat completion's first choice. The others were checked as JSON with the whole
/// answer, and are not decoded.
fn chat_text(answer: &Answer<'_>) -> Option<String> {
    let choices = answer.choices?.get().strip_prefix('[')?;
    let first: &RawValue = serde_json::Deserializer::from_str(choices)
        .into_iter()
        .next()?
        .ok()?;
    let choice: Choice<'_> = object(first.get())?;
    let message: Message<'_> = object(choice.message?.get())?;
    string(message.content)
}

/// Reads a JSON answer whose text `text` finds, and refuses it once it passes [`MAX_ANSWER_BYTES`].
async fn read_answer(
    mut response: reqwest::Response,
    text: impl FnOnce(&Answer<'_>) -> Option<String>,
) -> Result<Transcript, SecondaryError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| SecondaryError::BadResponse)?
    {
        if body.len() + chunk.len() > MAX_ANSWER_BYTES {
            return Err(SecondaryError::BadResponse);
        }
        body.extend_from_slice(&chunk);
    }
    let answer: Answer<'_> = std::str::from_utf8(&body)
        .ok()
        .and_then(object)
        .ok_or(SecondaryError::BadResponse)?;
    let text = text(&answer).ok_or(SecondaryError::BadResponse)?;
    let length_stop = match answer.length_stop.map(RawValue::get) {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => {
            tracing::warn!("ignored a lengthStop field that was not a boolean");
            false
        }
    };
    Ok(Transcript {
        text,
        language: string(answer.language).and_then(|name| Language::detected(&name)),
        length_stop,
    })
}

async fn read_transcription(
    response: reqwest::Response,
    previews: &mut Previews,
) -> Result<Transcript, SecondaryError> {
    if !response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/event-stream"))
    {
        return read_answer(response, |answer| string(answer.text)).await;
    }
    let mut stream = response.bytes_stream();
    let mut lines = Lines::default();
    let mut transcript = String::new();
    let mut language = None;
    let mut length_stop = false;
    let mut length_stop_warned = false;
    'reply: while let Some(chunk) = stream.next().await {
        lines.push(&chunk.map_err(|error| SecondaryError::connection(&error))?);
        while let Some(line) = lines.take()? {
            let line = String::from_utf8_lossy(line);
            if let Some(data) = line.trim().strip_prefix("data:").map(str::trim_start)
                && !data.is_empty()
            {
                if data == "[DONE]" {
                    break 'reply;
                }
                let value: Value =
                    serde_json::from_str(data).map_err(|_| SecondaryError::BadResponse)?;
                if value.get("error").is_some()
                    || value.get("type").and_then(Value::as_str) == Some("error")
                {
                    return Err(SecondaryError::ServerError);
                }
                if let Some(detected) = detected_language(&value) {
                    language = Some(detected);
                }
                length_stop |= length_stop_flag(&value, &mut length_stop_warned);
                match value.get("type").and_then(Value::as_str) {
                    Some("transcript.text.delta") => {
                        if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                            append(&mut transcript, delta)?;
                            previews.add(delta);
                        }
                    }
                    Some("transcript.text.done") => {
                        if let Some(text) = value.get("text").and_then(Value::as_str) {
                            transcript.clear();
                            append(&mut transcript, text)?;
                            return Ok(Transcript {
                                text: transcript,
                                language,
                                length_stop,
                            });
                        }
                    }
                    None => {
                        if let Some(text) = value.get("text").and_then(Value::as_str) {
                            let before = transcript.len();
                            if !transcript.is_empty()
                                && !transcript.chars().last().is_some_and(char::is_whitespace)
                                && !text.chars().next().is_some_and(char::is_whitespace)
                            {
                                append(&mut transcript, " ")?;
                            }
                            append(&mut transcript, text)?;
                            previews.add(&transcript[before..]);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(Transcript {
        text: transcript,
        language,
        length_stop,
    })
}

/// One non-streaming chat completion that carries the WAV as `input_audio`.
async fn transcribe_chat(
    client: &reqwest::Client,
    entry: &OpenAiLive,
    frames: &[Frame],
    prompt: &str,
) -> Result<Transcript, SecondaryError> {
    let settings = &entry.settings;
    let mut messages = Vec::new();
    if !prompt.is_empty() {
        messages.push(json!({"role": "system", "content": prompt}));
    }
    messages.push(json!({"role": "user", "content": [{
        "type": "input_audio",
        "input_audio": {"data": STANDARD.encode(wav(frames)), "format": "wav"},
    }]}));
    let mut body = json!({"model": settings.model, "messages": messages});
    if let (Some(language), Some(object)) = (entry.language, body.as_object_mut()) {
        object.insert("language".to_owned(), json!(language.to_string()));
    }
    let mut request = client
        .post(format!("{}/chat/completions", settings.url))
        .header("Accept", "application/json")
        .json(&body);
    let key = settings.api_key.value();
    if !key.is_empty() {
        request = request.bearer_auth(key);
    }
    let exchange = async {
        let response = request
            .send()
            .await
            .map_err(|error| SecondaryError::connection(&error))?;
        let status = response.status();
        if !status.is_success() {
            return Err(SecondaryError::Status(status.as_u16()));
        }
        read_answer(response, chat_text).await
    };
    tokio::time::timeout(request_timeout(frames.len()), exchange)
        .await
        .map_err(|_| SecondaryError::Timeout)?
}

#[cfg(test)]
mod tests {
    use super::same_server;

    #[test]
    fn a_redirect_stays_only_on_the_same_host_and_port_and_never_leaves_https() {
        let rows = [
            ("http://nas:8000/v1/a", "http://nas:8000/b", true),
            ("https://nas/v1/a", "https://NAS:443/v1/a/", true),
            ("http://nas/v1/a", "https://nas/v1/a", true),
            ("http://nas:8000/v1/a", "https://nas:8000/v1/a", true),
            ("https://nas/v1/a", "http://nas/v1/a", false),
            ("https://nas:8000/v1/a", "http://nas:8000/v1/a", false),
            ("http://nas:8000/v1/a", "http://nas:9000/v1/a", false),
            ("http://nas:8000/v1/a", "https://nas/v1/a", false),
            ("https://api.example/v1/a", "https://example/v1/a", false),
            ("https://api.example/v1/a", "https://127.0.0.1/v1/a", false),
            ("http://localhost:8000/a", "http://127.0.0.1:8000/a", false),
        ];
        for (from, to, stays) in rows {
            let url = |text| reqwest::Url::parse(text).expect("a URL");
            assert_eq!(same_server(&url(from), &url(to)), stays, "{from} to {to}");
        }
    }
}
