//! Finishing a dictation once its recognizer is released: formatting, cleanup, styling and writing,
//! none of which needs the engine.

use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::sync::Arc;

use serde_json::json;
use tokio::sync::watch;
use tokio::time::Instant;

use super::start::CaptureFlow;
use super::write::Writer;
use super::{CaptureOutcome, CuePlayer, FinalTextRules};
#[cfg(doc)]
use super::{Engine, EngineHandle};
use crate::capture::{CaptureRequest, CaptureRoute};
use crate::host::WindowApp;
use crate::metrics::{Event, Metrics};
use crate::replacements;
use crate::secondary::Language;
use crate::style::{self, Style};

/// What the dictation cleanup of a capture came to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cleanup {
    /// What it told the user when it fell back to the raw words: the delivery that follows would
    /// otherwise replace the notice on the overlay.
    pub note: Option<String>,
    /// How it ended (`cleaned` or `raw: <reason>`), and the words before cleanup when it changed them.
    pub record: Option<(String, Option<String>)>,
}

/// A capture that is over, with nothing left to do but deliver it.
#[derive(Debug, PartialEq, Eq)]
pub struct Settled {
    pub outcome: CaptureOutcome,
    pub cleanup: Cleanup,
}

/// What [`Engine::capture`] leaves to its caller.
pub enum Captured<C> {
    Settled(Settled),
    /// The recognizer is released; the words are still to be formatted, cleaned or written.
    Finishing(Box<Finishing<C>>),
}

/// Cancels one [`Finishing`], as [`EngineHandle::cancel`] does a capture.
#[derive(Clone)]
pub struct FinishCancel(Arc<watch::Sender<u64>>);

impl FinishCancel {
    pub(super) fn new() -> (Self, watch::Receiver<u64>) {
        let (cancel, cancelled) = watch::channel(0);
        (Self(Arc::new(cancel)), cancelled)
    }

    /// Nothing will be pasted; does nothing once the words are finished.
    pub fn cancel(&self) {
        self.0.send_modify(|count| *count = count.wrapping_add(1));
    }
}

/// An accepted Paste or Write on its way to the text that is delivered. It holds what it needs from
/// the engine, which is free meanwhile.
pub struct Finishing<C> {
    pub(super) request: CaptureRequest,
    /// The dictation final, where a cleanup's limit starts.
    pub(super) decided: Instant,
    pub(super) rules: Rc<FinalTextRules>,
    pub(super) language: Option<Language>,
    pub(super) writer: Writer<C>,
    pub(super) cancel: FinishCancel,
    pub(super) flow: CaptureFlow,
}

impl<C: CuePlayer + 'static> Finishing<C> {
    #[must_use]
    pub fn canceller(&self) -> FinishCancel {
        self.cancel.clone()
    }

    /// Turns the words into the text to deliver. A screen `locked` meanwhile stops this as a cancel
    /// does, and keeps the words. `over` runs when they are finished, before the metrics say so: it
    /// is [`Engine::end_capture`], unless the engine went on without them.
    pub async fn finish(self, locked: impl Future<Output = ()>, over: impl FnOnce()) -> Settled {
        let Self {
            request,
            decided,
            rules,
            language,
            mut writer,
            cancel,
            flow,
        } = self;
        let outcome = {
            let mut words = pin!(async {
                let outcome = finish_words(request, decided, &rules, language, &mut writer).await;
                writer.metrics.text(&flow.dictation, outcome.summary());
                outcome
            });
            tokio::select! {
                biased;
                outcome = &mut words => outcome,
                () = locked => {
                    cancel.cancel();
                    words.await.stopped_by_lock()
                }
            }
        };
        over();
        flow.end(&writer.metrics, &outcome);
        Settled {
            outcome,
            cleanup: writer.cleanup,
        }
    }
}

async fn finish_words<C: CuePlayer + 'static>(
    mut request: CaptureRequest,
    decided: Instant,
    rules: &FinalTextRules,
    language: Option<Language>,
    writer: &mut Writer<C>,
) -> CaptureOutcome {
    request.text = rules.format(
        request.text,
        writer.window.as_ref(),
        language,
        &writer.metrics,
    );
    if request.route == CaptureRoute::Write {
        return writer.write(request.text).await;
    }
    let outcome = if writer.cleans(&request.text) {
        writer.clean(request, decided).await
    } else {
        CaptureOutcome::Accepted(request)
    };
    match outcome {
        CaptureOutcome::Accepted(mut request) => {
            request.text = rules.style(request.text, language);
            CaptureOutcome::Accepted(request)
        }
        other => other,
    }
}

impl FinalTextRules {
    /// Applies local rules before cleanup, writing or a submit's confirmation.
    pub(super) fn format(
        &self,
        text: String,
        window: Option<&WindowApp>,
        language: Option<Language>,
        metrics: &Metrics,
    ) -> String {
        let context = replacements::AppContext {
            window,
            apps: &self.apps,
        };
        let formatted = replacements::format_final(
            text,
            &self.replacements,
            self.numbers_as_digits,
            self.spoken,
            language,
            &self.words,
            &context,
        );
        if formatted.rewritten > 0 {
            metrics.metric(
                Event::Numbers,
                "ok",
                None,
                json!({"count": formatted.rewritten}),
            );
        }
        formatted.text
    }

    pub(super) fn style(&self, text: String, language: Option<Language>) -> String {
        if self.style == Style::AsSaid {
            text
        } else {
            style::apply(&text, self.style, language)
        }
    }
}
