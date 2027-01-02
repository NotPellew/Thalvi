//! Reads the streamed answer of a writing call: the chat-completions SSE chunks, piece by piece.

use std::pin::Pin;

use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{json, value::RawValue};

use super::Endpoint;
use crate::keyring::ApiKey;
use crate::report::UserError;
use crate::secondary::answer::{fields, first, string};
use crate::secondary::client::{HelperClient, ProviderClient};
use crate::secondary::events::{Events, LineTooLong, MAX_STREAMED};

/// Who writes, with the only client that may reach it.
#[derive(Debug)]
pub enum WritingServer<'a> {
    /// A server named in Settings.
    Provider(&'a Endpoint, ProviderClient),
    /// The one on this computer.
    Helper {
        model: &'static str,
        key: ApiKey,
        client: HelperClient,
    },
}

impl WritingServer<'_> {
    /// Streams writing under the selected prompt.
    ///
    /// # Errors
    /// The connection, status or response failure.
    pub async fn ask(&self, system: &str, user: &str) -> Result<Reply, WritingError> {
        let (model, key, request) = match self {
            Self::Provider(endpoint, client) => (
                endpoint.model.as_str(),
                &endpoint.key,
                client.post(&format!("{}/chat/completions", endpoint.url)),
            ),
            Self::Helper { model, key, client } => {
                (*model, key, client.post("/v1/chat/completions"))
            }
        };
        let body = json!({
            "model": model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
            "stream": true,
        });
        let mut request = request.header("Accept", "text/event-stream").json(&body);
        if !key.value().is_empty() {
            request = request.bearer_auth(key.value());
        }
        let response = request.send().await.map_err(|error| {
            crate::report::CertificateProblem::from_error(&error)
                .map_or(WritingError::Unreachable, WritingError::Certificate)
        })?;
        let status = response.status();
        if !status.is_success() {
            return Err(WritingError::Status(status.as_u16()));
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "Pieces stops at 1 MiB of text or in one line"
        )]
        let chunks = response.bytes_stream();
        Ok(Reply {
            chunks: Box::pin(chunks.map(|chunk| chunk.map(|bytes| bytes.to_vec()))),
            pieces: Pieces::default(),
        })
    }
}

/// Why writing produced no text. Messages are shown to the user as written, and the engine adds
/// that nothing was pasted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WritingError {
    #[error("The writing model's secure connection failed. {0}")]
    Certificate(crate::report::CertificateProblem),
    #[error("No writing model is set up. Add one under Settings → Providers.")]
    NotSetUp,
    #[error("The writing model took longer than 15 seconds.")]
    Timeout,
    /// The limit passed while the model had only reasoned.
    #[error(
        "The writing model was still thinking after 15 seconds. Turn off its thinking on the model server."
    )]
    StillThinking,
    #[error("The writing model could not be reached.")]
    Unreachable,
    #[error("The chat model is not installed. Download it under Settings → Providers.")]
    NotInstalled,
    #[error("The chat model could not start. Check its installation under Settings → Providers.")]
    StartFailed,
    #[error(
        "The chat model stopped again. Switch it off and on under Settings → Providers before trying again."
    )]
    Stopped,
    #[error("The writing model failed with status {0}.")]
    Status(u16),
    #[error("The writing model sent an answer Thalvi could not read.")]
    BadResponse,
    #[error("The writing model returned no text.")]
    Empty,
    #[error("The writing model cut the reply off at its length limit.")]
    CutOff,
    /// One line, or the text so far, passed 1 MiB.
    #[error("The writing model's reply was too long.")]
    TooLong,
}

impl WritingError {
    /// A short name for the metrics, without any text.
    #[must_use]
    pub fn kind(self) -> &'static str {
        match self {
            Self::NotSetUp => "not_set_up",
            Self::Timeout => "timeout",
            Self::StillThinking => "still_thinking",
            Self::Unreachable => "unreachable",
            Self::NotInstalled => "not_installed",
            Self::StartFailed => "start_failed",
            Self::Stopped => "stopped",
            Self::Certificate(_) => "certificate",
            Self::Status(_) => "status",
            Self::BadResponse => "bad_response",
            Self::Empty => "empty",
            Self::CutOff => "cut_off",
            Self::TooLong => "too_long",
        }
    }
}

impl From<LineTooLong> for WritingError {
    fn from(_: LineTooLong) -> Self {
        Self::TooLong
    }
}

impl UserError for WritingError {
    fn headline(&self) -> String {
        match self {
            Self::NotSetUp => "Writing not set up — Settings",
            Self::Timeout => "Writing took too long",
            Self::StillThinking => "Writing model still thinking",
            Self::Unreachable => "Writing model unreachable",
            Self::NotInstalled => "Chat model not installed",
            Self::StartFailed => "Chat model could not start",
            Self::Stopped => "Chat model stopped",
            Self::Certificate(_) => "Server certificate problem",
            Self::Status(_) => "Writing model failed",
            Self::BadResponse => "Writing reply unreadable",
            Self::Empty => "Writing returned no text",
            Self::CutOff => "Writing reply cut off",
            Self::TooLong => "Writing reply too long",
        }
        .to_owned()
    }
}

/// What one streamed piece of an answer holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    /// The model reasoned before writing; what it reasoned is dropped unread.
    Thinking,
    Text(String),
}

/// One streamed answer, read a piece at a time.
pub struct Reply {
    chunks: Pin<Box<dyn Stream<Item = reqwest::Result<Vec<u8>>> + Send>>,
    pieces: Pieces,
}

impl Reply {
    /// The next piece, or `None` once the answer is complete. Safe to drop and call again.
    ///
    /// # Errors
    /// [`WritingError::Unreachable`] when the connection breaks, or what [`Pieces::read`] fails with.
    pub async fn next(&mut self) -> Result<Option<Piece>, WritingError> {
        loop {
            let piece = self.pieces.read()?;
            if piece.is_some() || self.pieces.over() {
                return Ok(piece);
            }
            match self.chunks.next().await {
                Some(Ok(bytes)) => self.pieces.push(&bytes),
                Some(Err(_)) => return Err(WritingError::Unreachable),
                None => self.pieces.finish(),
            }
        }
    }
}

/// The pieces in the bytes of an answer that is streamed as server-sent events.
#[derive(Default)]
pub struct Pieces {
    events: Events,
    /// Bytes of text handed out so far.
    written: usize,
}

/// The fields of one event.
#[derive(Default, Deserialize)]
struct Chunk<'a> {
    #[serde(borrow)]
    error: Option<&'a RawValue>,
    #[serde(borrow)]
    choices: Option<&'a RawValue>,
}

#[derive(Default, Deserialize)]
struct Choice<'a> {
    #[serde(borrow)]
    finish_reason: Option<&'a RawValue>,
    #[serde(borrow)]
    delta: Option<&'a RawValue>,
}

/// llama.cpp names the reasoning `reasoning_content`; newer vLLM and others name it `reasoning`.
#[derive(Default, Deserialize)]
struct Delta<'a> {
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    #[serde(borrow)]
    reasoning_content: Option<&'a RawValue>,
    #[serde(borrow)]
    reasoning: Option<&'a RawValue>,
}

impl Pieces {
    pub fn push(&mut self, chunk: &[u8]) {
        self.events.push(chunk);
    }

    /// No more bytes come.
    pub fn finish(&mut self) {
        self.events.finish();
    }

    /// Whether the answer is complete once [`read`](Self::read) has nothing more.
    #[must_use]
    pub fn over(&self) -> bool {
        self.events.over()
    }

    /// The next piece, or `None` until more bytes come or the answer is complete.
    ///
    /// # Errors
    /// [`WritingError::BadResponse`] when an event is not the chat completions format,
    /// [`WritingError::CutOff`] when the model reached its length limit, or
    /// [`WritingError::TooLong`] when a line or the whole text passes 1 MiB.
    pub fn read(&mut self) -> Result<Option<Piece>, WritingError> {
        while let Some(data) = self.events.next()? {
            let Some(piece) = read_event(data)? else {
                continue;
            };
            if let Piece::Text(text) = &piece {
                self.written += text.len();
                if self.written > MAX_STREAMED {
                    return Err(WritingError::TooLong);
                }
            }
            return Ok(Some(piece));
        }
        Ok(None)
    }
}

fn read_event(data: &[u8]) -> Result<Option<Piece>, WritingError> {
    let chunk: Chunk<'_> = std::str::from_utf8(data)
        .ok()
        .and_then(fields)
        .ok_or(WritingError::BadResponse)?;
    if chunk.error.is_some() {
        return Err(WritingError::BadResponse);
    }
    let choice: Choice<'_> = first(chunk.choices)
        .and_then(|choice| fields(choice.get()))
        .unwrap_or_default();
    if string(choice.finish_reason).as_deref() == Some("length") {
        return Err(WritingError::CutOff);
    }
    let delta: Delta<'_> = choice
        .delta
        .and_then(|delta| fields(delta.get()))
        .unwrap_or_default();
    let said = |field| string(field).filter(|text| !text.is_empty());
    if let Some(text) = said(delta.content) {
        return Ok(Some(Piece::Text(text)));
    }
    Ok(said(delta.reasoning_content)
        .or_else(|| said(delta.reasoning))
        .map(|_| Piece::Thinking))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply_of(parts: &[&[u8]]) -> Reply {
        reply_from(parts.iter().map(|part| Ok(part.to_vec())).collect())
    }

    fn reply_from(parts: Vec<reqwest::Result<Vec<u8>>>) -> Reply {
        Reply {
            chunks: Box::pin(futures_util::stream::iter(parts)),
            pieces: Pieces::default(),
        }
    }

    async fn pieces(mut reply: Reply) -> (Vec<Piece>, Result<(), WritingError>) {
        let mut out = Vec::new();
        loop {
            match reply.next().await {
                Ok(Some(piece)) => out.push(piece),
                Ok(None) => return (out, Ok(())),
                Err(error) => return (out, Err(error)),
            }
        }
    }

    #[tokio::test]
    async fn a_streamed_answer_is_read_across_chunk_boundaries_and_stops_at_done() {
        let hello = "data: {\"choices\":[{\"delta\":{\"content\":\"Héllo\"}}]}\n\n";
        let split = hello.find('é').unwrap() + 1;
        let (before, after) = hello.as_bytes().split_at(split);
        let reply = reply_of(&[
            b": keep-alive\n\ndata: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\r\n\r\n",
            before,
            after,
            b"data: {\"choices\":[{\"delta\":{\"content\":\" there\"}}]}\n\n",
            b"data: {\"choices\":[],\"usage\":{\"total_tokens\":5}}\n\ndata: [DONE]\n\n",
            b"data: {\"choices\":[{\"delta\":{\"content\":\"after done\"}}]}\n\n",
        ]);
        assert_eq!(
            pieces(reply).await,
            (vec![text("Héllo"), text(" there")], Ok(()))
        );

        #[expect(clippy::disallowed_methods, reason = "it only makes an error")]
        let cut = reqwest::Client::new()
            .get("no url")
            .build()
            .expect_err("a request without a URL cannot be built");
        let broken = reply_from(vec![
            Ok(b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n".to_vec()),
            Err(cut),
        ]);
        assert_eq!(
            pieces(broken).await,
            (vec![text("Hi")], Err(WritingError::Unreachable)),
            "a connection that breaks mid-answer keeps what came before it"
        );
    }

    #[tokio::test]
    async fn an_answer_that_ends_without_done_or_a_final_newline_still_ends() {
        let reply = reply_of(&[b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}"]);
        assert_eq!(pieces(reply).await, (vec![text("Hi")], Ok(())));
    }

    fn text(piece: &str) -> Piece {
        Piece::Text(piece.to_owned())
    }

    #[tokio::test]
    async fn reasoning_is_read_as_thinking_and_never_as_text() {
        // (the delta, what it reads as)
        let cases = [
            (
                r#"{"reasoning_content":"Anna is late"}"#,
                Some(Piece::Thinking),
            ),
            (r#"{"reasoning":"Anna is late"}"#, Some(Piece::Thinking)),
            (r#"{"reasoning_content":"","content":null}"#, None),
            (r#"{"content":"Hi"}"#, Some(text("Hi"))),
            (
                r#"{"reasoning_content":"Anna is late","content":"Hi"}"#,
                Some(text("Hi")),
            ),
        ];
        for (delta, expected) in cases {
            let line = format!("data: {{\"choices\":[{{\"delta\":{delta}}}]}}\n");
            let (read, result) = pieces(reply_of(&[line.as_bytes()])).await;
            assert_eq!(
                (read, result),
                (expected.into_iter().collect(), Ok(())),
                "{delta}"
            );
        }
    }

    #[tokio::test]
    async fn an_answer_that_is_not_chat_completions_is_unreadable() {
        for body in [
            &b"data: not json\n"[..],
            b"data: {\"error\":{\"message\":\"overloaded\"}}\n",
            b"data: \xff\n",
        ] {
            let (_, result) = pieces(reply_of(&[body])).await;
            assert_eq!(result, Err(WritingError::BadResponse), "{body:?}");
        }
    }

    #[tokio::test]
    async fn a_reply_that_never_stops_growing_fails_while_dropped_reasoning_passes() {
        let quarter = "x".repeat(MAX_STREAMED / 4);
        let delta = |field: &str| {
            format!("data: {{\"choices\":[{{\"delta\":{{\"{field}\":\"{quarter}\"}}}}]}}\n")
        };
        let (content, reasoning) = (delta("content"), delta("reasoning"));
        let long_line = format!("{}\n", quarter.repeat(5));
        // (name, one chunk, how often it is sent, the pieces read, the result)
        let cases = [
            ("text at the limit", &content, 4, 4, Ok(())),
            (
                "text past the limit",
                &content,
                5,
                4,
                Err(WritingError::TooLong),
            ),
            (
                "a line that never ends",
                &quarter,
                5,
                0,
                Err(WritingError::TooLong),
            ),
            (
                "a line past the limit in one chunk",
                &long_line,
                1,
                0,
                Err(WritingError::TooLong),
            ),
            ("reasoning past the limit", &reasoning, 5, 5, Ok(())),
        ];
        for (name, chunk, times, expected_pieces, expected_result) in cases {
            let (read, result) = pieces(reply_of(&vec![chunk.as_bytes(); times])).await;
            assert_eq!(
                (read.len(), result),
                (expected_pieces, expected_result),
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn a_reply_cut_off_at_the_length_limit_fails_while_stop_passes() {
        // (the stream, the pieces read, the result)
        type Case = (
            &'static [&'static [u8]],
            Vec<Piece>,
            Result<(), WritingError>,
        );
        let cases: &[Case] = &[
            (
                &[
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n",
                    b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
                ],
                vec![text("Hi")],
                Err(WritingError::CutOff),
            ),
            (
                &[
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"},\"finish_reason\":\"length\"}]}\n\n",
                ],
                vec![],
                Err(WritingError::CutOff),
            ),
            (
                &[
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n",
                    b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    b"data: [DONE]\n\n",
                ],
                vec![text("Hi")],
                Ok(()),
            ),
        ];
        for (stream, expected_pieces, expected_result) in cases {
            let (read, result) = pieces(reply_of(stream)).await;
            assert_eq!(
                (read, result),
                (expected_pieces.clone(), *expected_result),
                "{stream:?}"
            );
        }
    }
}
