//! Owns an OpenAI-compatible speech server's validated settings and the requests that transcribe a capture through it.

use std::{fmt, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{frame::Frame, keyring::ApiKey, openai_live::Previews, recognizer::Upsampler};

pub mod answer;
pub(crate) mod events;

use answer::Transcription;
use events::LineTooLong;

/// What a request is given besides one second per second of audio.
const BASE_TIMEOUT: Duration = Duration::from_secs(10);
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
    let pcm: Vec<i16> = frames
        .iter()
        .flat_map(|frame| upsampler.push(frame))
        .collect();
    crate::metrics::wav(SAMPLE_RATE, &pcm)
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
        return answer::transcription(&read_answer(response).await?);
    }
    let mut stream = response.bytes_stream();
    let mut transcription = Transcription::default();
    loop {
        while let Some(piece) = transcription.read()? {
            previews.add(piece);
        }
        if transcription.over() {
            return Ok(transcription.into_transcript());
        }
        match stream.next().await {
            Some(chunk) => {
                transcription.push(&chunk.map_err(|error| SecondaryError::connection(&error))?);
            }
            None => transcription.finish(),
        }
    }
}

async fn read_answer(response: reqwest::Response) -> Result<Vec<u8>, SecondaryError> {
    answer::read(response)
        .await
        .ok_or(SecondaryError::BadResponse)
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
        answer::chat(&read_answer(response).await?)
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
