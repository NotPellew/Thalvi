//! Carries an accepted capture to the desktop: pastes it into the window bound at wake, runs the task, or keeps the text on the clipboard.

use std::fmt::Display;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;

use crate::capture::CaptureRoute;
use crate::config::{DesktopConfig, LiveWords};
use crate::engine::{CaptureOutcome, EngineState};
use crate::host::{
    Delivered, DraftState, FieldDraft, Host, HostError, PasteText, Restored, WindowApp,
};
use crate::learn::{FieldLimit, FieldProbe};
use crate::metrics::{Event, Metrics, Recorder};
use crate::report::{UserError, causes};
use crate::tasks::{self, Task};

#[cfg(test)]
pub(crate) mod fakes;

/// The window a capture started in, or why none could be bound, and the draft of live words
/// opened in its text field when the setting says so.
pub struct Bound<T> {
    result: Result<T, HostError>,
    draft: Option<Arc<dyn FieldDraft>>,
}

impl<T: Display> Bound<T> {
    /// The window's name for notices; `None` when nothing was bound.
    #[must_use]
    pub fn window(&self) -> Option<String> {
        self.result.as_ref().ok().map(ToString::to_string)
    }

    /// The draft opened for this capture, when live words go to the text field.
    #[must_use]
    pub fn draft(&self) -> Option<&Arc<dyn FieldDraft>> {
        self.draft.as_ref()
    }

    /// A bound window without a draft, as a desktop that cannot show words in the field binds.
    #[cfg(test)]
    pub(crate) fn without_draft(result: Result<T, HostError>) -> Self {
        Self {
            result,
            draft: None,
        }
    }
}

/// The confirmation shown while a submit ending is pending, naming the window that receives it.
#[must_use]
pub fn submit_notice(state: &EngineState, window: &str) -> Option<String> {
    match state {
        EngineState::PendingEnding {
            route: CaptureRoute::Submit,
            text,
            ..
        } => Some(format!(
            "Submit to {window}? This presses Enter. Stay quiet to confirm, or speak to continue.\n{text}"
        )),
        _ => None,
    }
}

/// Why unconfirmed lines were kept on the clipboard instead of pasted into a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "Thalvi did not paste these lines into the terminal, because a pasted line break can run a command."
)]
pub struct TerminalLines;

impl UserError for TerminalLines {
    fn headline(&self) -> String {
        "Copied — paste the lines yourself".to_owned()
    }
}

/// Why the dictation was held back instead of written into a field that lost focus mid-capture:
/// the field showed the words as preedit, and the protocol cannot say whether it kept them as
/// plain text, so nothing is inserted into it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("The field may already contain part of this dictation. Check it before pasting.")]
struct FieldMayHoldWords;

impl UserError for FieldMayHoldWords {
    fn headline(&self) -> String {
        "Copied — check the text field".to_owned()
    }
}

/// What delivering a capture came to.
pub struct Finished {
    /// The text reached its destination; otherwise it is kept on the clipboard when possible.
    pub delivered: bool,
    /// It is not known whether the paste reached the window, so the text may be in it; never with `delivered`.
    pub maybe_partial: bool,
    /// Says what happened and where the dictated text went.
    pub notice: String,
    /// `notice` as one short line for the overlay.
    pub headline: String,
    /// The technical causes behind a failure, outermost first.
    pub causes: Vec<String>,
    /// The selected task's destination (the address opened or the app focused), when delivery
    /// chose a task; `None` for other routes and when no task could be chosen. Never the
    /// window bound at wake.
    pub task_target: Option<String>,
    /// The probe armed before a pasted capture, or why none could be armed. Only on the paste
    /// route with learning on and a paste that reached a window. Resolving it belongs to the
    /// watch, never to delivery.
    pub field: Option<Result<Box<dyn FieldProbe>, FieldLimit>>,
}

impl Finished {
    fn delivered(notice: String) -> Self {
        Self {
            delivered: true,
            maybe_partial: false,
            notice,
            headline: "Delivered".to_owned(),
            causes: Vec::new(),
            task_target: None,
            field: None,
        }
    }

    fn kept(notice: String, headline: String) -> Self {
        Self {
            delivered: false,
            maybe_partial: false,
            notice,
            headline,
            causes: Vec::new(),
            task_target: None,
            field: None,
        }
    }
}

/// How long after the last key of a paste the clipboard gets back what it held.
const RESTORE_AFTER: Duration = Duration::from_millis(500);

/// How long after the last paste through an input session the session is closed, so the
/// desktop's remote-control indicator goes off.
const RELEASE_AFTER: Duration = Duration::from_secs(15);

/// The most text committed into the field through its input method, in bytes.
const MAX_COMMIT_BYTES: usize = 4_000;

/// Delivers accepted captures through one desktop host.
pub struct Delivery<H> {
    host: Arc<H>,
    clipboard: Arc<AsyncMutex<()>>,
    /// The clipboard restore waiting on the last paste that reached a window.
    restore: Mutex<Option<JoinHandle<()>>>,
    /// The input-session release waiting on the last paste that made input calls.
    release: Mutex<Option<JoinHandle<()>>>,
}

impl<H> Delivery<H>
where
    H: Host + 'static,
{
    #[must_use]
    pub fn new(host: H) -> Self {
        Self {
            host: Arc::new(host),
            clipboard: Arc::new(AsyncMutex::new(())),
            restore: Mutex::new(None),
            release: Mutex::new(None),
        }
    }

    /// The host this delivery pastes through; switches such as the paste keys are set on it, so
    /// the app never acts on a second instance that delivery does not see.
    #[must_use]
    pub fn host(&self) -> &Arc<H> {
        &self.host
    }

    /// Waits for the clipboard restore of the last paste; `false` when none was waiting.
    #[cfg(test)]
    pub(crate) async fn restored(&self) -> bool {
        let restore = self
            .restore
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match restore {
            Some(restore) => restore.await.is_ok(),
            None => false,
        }
    }

    /// Waits for the input-session release of the last portal paste; `false` when none was waiting.
    #[cfg(test)]
    pub(crate) async fn released(&self) -> bool {
        let release = self
            .release
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        match release {
            Some(release) => release.await.is_ok(),
            None => false,
        }
    }

    /// Whether the desktop can only put dictation on the clipboard, never paste it.
    #[must_use]
    pub fn copies_only(&self) -> bool {
        self.host.copies_only()
    }

    /// Binds the window that has focus now; call at the wake, before the capture starts. When
    /// `config` says live words go to the text field and a window was bound, the bound capture
    /// also carries the draft opened in its field.
    pub async fn bind(&self, config: &DesktopConfig, recorder: &Recorder) -> Bound<H::Target> {
        let result = self
            .call(recorder, "capture_target", H::capture_target)
            .await;
        let draft = match (&result, config.live_words) {
            (Ok(target), LiveWords::Field) => {
                let started = Instant::now();
                match self.host.field_draft(target) {
                    Ok(draft) => Some(draft),
                    Err(limit) => {
                        let crate::host::DraftLimit::Unsupported(reason) = limit;
                        tracing::warn!("No draft in the text field: {reason}");
                        recorder.metrics().metric(
                            Event::HostCall,
                            "unsupported",
                            Some(started.elapsed()),
                            json!({"call": "field_draft"}),
                        );
                        None
                    }
                }
            }
            _ => None,
        };
        Bound { result, draft }
    }

    /// The bound app and its title, when this desktop can name them.
    #[must_use]
    pub fn writing_target(&self, bound: &Bound<H::Target>) -> Option<WindowApp> {
        self.host.writing_target(bound.result.as_ref().ok()?).ok()
    }

    /// Acts on how a capture ended and says what came of it; `None` when the user cancelled and
    /// there is nothing to report.
    ///
    /// A paste that reached the window schedules a clipboard restore 500 ms after its last key.
    /// A later paste moves that restore to after its own last key.
    /// Text that cannot be delivered is put on the clipboard and stays there, and the notice says
    /// whether anything may have been pasted.
    pub async fn finish(
        &self,
        outcome: &CaptureOutcome,
        bound: &Bound<H::Target>,
        config: &DesktopConfig,
        recorder: &Recorder,
    ) -> Option<Finished> {
        match outcome {
            CaptureOutcome::Cancelled { .. } => None,
            CaptureOutcome::Failed {
                error,
                recoverable_text,
            } => {
                self.clear_draft(bound).await;
                Some(
                    self.keep(
                        recorder,
                        recoverable_text.as_deref().unwrap_or_default(),
                        error,
                    )
                    .await,
                )
            }
            CaptureOutcome::Accepted(request) => Some(match request.route {
                // The engine writes a Write request out and hands on a Paste; one that arrives
                // unwritten is pasted as recognized, never invented.
                CaptureRoute::Paste => {
                    self.paste_in(
                        recorder,
                        bound,
                        &request.text,
                        false,
                        config.stt.learn_from_corrections,
                    )
                    .await
                }
                CaptureRoute::Write => {
                    self.paste_in(recorder, bound, &request.text, false, false)
                        .await
                }
                CaptureRoute::Submit => {
                    self.paste_in(recorder, bound, &request.text, true, false)
                        .await
                }
                CaptureRoute::Task => {
                    self.clear_draft(bound).await;
                    self.run_task(recorder, config, &request.text).await
                }
            }),
        }
    }

    /// Clears the bound capture's draft, if any, off the capture loop.
    async fn clear_draft(&self, bound: &Bound<H::Target>) {
        if let Some(draft) = bound.draft() {
            let draft = Arc::clone(draft);
            match tokio::task::spawn_blocking(move || draft.clear()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!("The field draft was not cleared: {error}"),
                Err(_) => tracing::warn!("The field draft was not cleared: its task stopped."),
            }
        }
    }

    /// Whether the bound capture's showing draft can take `text` into the field: a paste or a
    /// write, not a submit, in a bound window that is not a terminal, one line of at most
    /// [`MAX_COMMIT_BYTES`] bytes. Only a preedit that really showed in the field counts.
    fn draft_fits(&self, bound: &Bound<H::Target>, text: &str, enter: bool) -> bool {
        match (bound.draft(), bound.result.as_ref()) {
            (Some(draft), Ok(target)) => {
                !enter
                    && draft.state() == DraftState::Showing
                    && !self.host.is_terminal(target)
                    && !text.contains('\n')
                    && text.len() <= MAX_COMMIT_BYTES
                    && PasteText::new(text).is_ok()
            }
            _ => false,
        }
    }

    /// Commits `text` into the field through the bound capture's draft, off the capture loop.
    /// `None` when the draft cannot take it or the commit failed, so the caller clears the draft
    /// and pastes instead; `armed` keeps the learning probe a failed commit already armed.
    async fn commit_in_field(
        &self,
        recorder: &Recorder,
        bound: &Bound<H::Target>,
        text: &str,
        enter: bool,
        learn: bool,
        armed: &mut Option<Result<Box<dyn FieldProbe>, FieldLimit>>,
    ) -> Option<Finished> {
        let draft = bound.draft()?;
        if !self.draft_fits(bound, text, enter) {
            return None;
        }
        let draft = Arc::clone(draft);
        let target = bound.result.as_ref().ok()?.clone();
        if learn {
            *armed = Some(self.host.watch_field(&target));
        }
        let owned = text.to_owned();
        let committed = tokio::task::spawn_blocking(move || draft.commit(&owned)).await;
        self.drain_input_calls(recorder);
        match committed {
            Ok(Ok(())) => Some(Finished {
                field: armed.take(),
                ..Finished::delivered("Delivered.".to_owned())
            }),
            Ok(Err(error)) => {
                tracing::warn!("The text was not committed into the field: {error}");
                None
            }
            Err(_) => {
                tracing::warn!("The text was not committed into the field: its task stopped.");
                None
            }
        }
    }

    async fn paste_in(
        &self,
        recorder: &Recorder,
        bound: &Bound<H::Target>,
        text: &str,
        enter: bool,
        learn: bool,
    ) -> Finished {
        if text.is_empty() && !enter {
            self.clear_draft(bound).await;
            return Finished::kept(
                "There was nothing to paste.".to_owned(),
                "Nothing to paste".to_owned(),
            );
        }
        let _clipboard = self.clipboard.lock().await;
        let mut armed = None;
        if let Some(draft) = bound.draft() {
            if let Some(finished) = self
                .commit_in_field(recorder, bound, text, enter, learn, &mut armed)
                .await
            {
                return finished;
            }
            self.clear_draft(bound).await;
            // The input-method worker can learn that focus was lost while clearing the preedit.
            if draft.state() == DraftState::MaybeInField {
                return self.keep(recorder, text, &FieldMayHoldWords).await;
            }
        }
        let result = match (&bound.result, PasteText::new(text)) {
            (Ok(target), Ok(pasted)) => {
                if !enter && pasted.as_str().contains('\n') && self.host.is_terminal(target) {
                    return self.keep(recorder, text, &TerminalLines).await;
                }
                let target = target.clone();
                if learn && armed.is_none() {
                    armed = Some(self.host.watch_field(&target));
                }
                let result = self
                    .call(recorder, "deliver", move |host| {
                        host.deliver(&target, &pasted, enter)
                    })
                    .await;
                self.drain_input_calls(recorder);
                result
            }
            (_, Err(error)) => Err(error),
            (Err(error), Ok(_)) => Err(HostError::NothingTyped(format!(
                "{error} Nothing was pasted."
            ))),
        };
        match result {
            Ok(delivered) => {
                if delivered.in_window() {
                    self.restore_later(recorder.metrics());
                }
                if let Delivered::CopiedFromShell(check) | Delivered::InWindowAfterShell(check) =
                    &delivered
                {
                    recorder.metric(
                        Event::HostCall,
                        if matches!(delivered, Delivered::CopiedFromShell(_)) {
                            "shell_copied"
                        } else {
                            "shell_recovered"
                        },
                        None,
                        json!({"call": "deliver", "class": &check.class}),
                    );
                }
                let notice = match &delivered {
                    Delivered::InWindow | Delivered::InWindowAfterShell(_) => "Delivered.",
                    Delivered::OnClipboard if enter => "Copied — press Ctrl+V then Enter",
                    Delivered::OnClipboard => "Copied — press Ctrl+V to paste",
                    Delivered::CopiedFromShell(_) => {
                        "Copied — the desktop was in front. Press Ctrl+V to paste."
                    }
                };
                let field = match (armed, delivered) {
                    (Some(Err(limit)), _) => Some(Err(limit)),
                    (Some(Ok(probe)), Delivered::InWindow | Delivered::InWindowAfterShell(_)) => {
                        Some(Ok(probe))
                    }
                    _ => None,
                };
                Finished {
                    field,
                    ..Finished::delivered(notice.to_owned())
                }
            }
            Err(error) => Finished {
                maybe_partial: matches!(error, HostError::MaybePartial(_)),
                ..self.keep(recorder, text, &error).await
            },
        }
    }

    /// Records the host's input calls drained after a `deliver` as host-call metrics, and asks
    /// for the session to be released `RELEASE_AFTER` after the last paste that made any.
    pub fn drain_input_calls(&self, recorder: &Recorder) {
        let calls = self.host.take_input_calls();
        let metrics = recorder.metrics();
        for call in &calls {
            metrics.metric(
                Event::HostCall,
                call.outcome,
                Some(call.latency),
                json!({"call": call.name}),
            );
        }
        if !calls.is_empty() {
            self.release_later(metrics);
        }
    }

    /// Asks the host to close its input session `RELEASE_AFTER` from now, instead of after an
    /// earlier paste that made input calls.
    fn release_later(&self, metrics: Metrics) {
        let host = Arc::clone(&self.host);
        let clipboard = Arc::clone(&self.clipboard);
        let due = tokio::time::Instant::now() + RELEASE_AFTER;
        let release = tokio::spawn(async move {
            tokio::time::sleep_until(due).await;
            // A new paste can abort this task while it waits here, before host work starts.
            let _clipboard = clipboard.lock().await;
            let result =
                call_host(Arc::clone(&host), &metrics, "release_keys", H::release_keys).await;
            if let Err(error) = result
                && !matches!(error, HostError::Unsupported(_))
            {
                tracing::warn!("The input session was not closed: {error}");
            }
            for call in host.take_input_calls() {
                metrics.metric(
                    Event::HostCall,
                    call.outcome,
                    Some(call.latency),
                    json!({"call": call.name}),
                );
            }
        });
        let earlier = self
            .release
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(release);
        if let Some(earlier) = earlier {
            earlier.abort();
        }
    }

    /// Asks the host to put the clipboard back [`RESTORE_AFTER`] from now, instead of after an
    /// earlier paste.
    fn restore_later(&self, metrics: Metrics) {
        let host = Arc::clone(&self.host);
        let clipboard = Arc::clone(&self.clipboard);
        let due = tokio::time::Instant::now() + RESTORE_AFTER;
        let restore = tokio::spawn(async move {
            tokio::time::sleep_until(due).await;
            // A new paste can abort this task while it waits here, before host work starts.
            let _clipboard = clipboard.lock().await;
            match call_host(host, &metrics, "restore_clipboard", H::restore_clipboard).await {
                Ok(restored) => record_restore(&metrics, restored),
                Err(HostError::Unsupported(_)) => {}
                Err(error) => {
                    tracing::warn!("The clipboard was not put back after a paste: {error}");
                }
            }
        });
        let earlier = self
            .restore
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(restore);
        if let Some(earlier) = earlier {
            earlier.abort();
        }
    }

    /// Puts `text` on the clipboard.
    ///
    /// # Errors
    /// Why the clipboard could not be set.
    pub async fn copy_text(&self, recorder: &Recorder, text: &str) -> Result<(), HostError> {
        let owned = text.to_owned();
        self.call(recorder, "copy", move |host| host.copy(&owned))
            .await
    }

    async fn run_task(&self, recorder: &Recorder, config: &DesktopConfig, text: &str) -> Finished {
        let task = match tasks::decide(text, &config.scripts) {
            Ok(task) => task,
            Err(error) => {
                return self.keep(recorder, text, &error).await;
            }
        };
        let target = match &task {
            Task::OpenUrl { url, .. } => url.as_str().to_owned(),
            Task::FocusApp { label, .. } => label.clone(),
        };
        let (call, keep) = match &task {
            Task::OpenUrl { .. } => ("open_url", text.to_owned()),
            Task::FocusApp { .. } => ("focus_app", text.to_owned()),
        };
        match self
            .call(recorder, call, move |host| tasks::execute(&task, host))
            .await
        {
            Ok(notice) => Finished {
                task_target: Some(target),
                ..Finished::delivered(notice)
            },
            Err(error) => Finished {
                task_target: Some(target),
                ..self.keep(recorder, &keep, &error).await
            },
        }
    }

    /// Puts `text` on the clipboard after `error`, and says so; if the clipboard fails too, the
    /// notice carries the text and the headline says to look for it.
    async fn keep(
        &self,
        recorder: &Recorder,
        text: &str,
        error: &(impl UserError + 'static),
    ) -> Finished {
        let what_happened = error.to_string();
        let (notice, headline) = if text.is_empty() {
            (what_happened, error.headline())
        } else {
            let owned = text.to_owned();
            match self
                .call(recorder, "copy", move |host| host.copy(&owned))
                .await
            {
                Ok(()) => (
                    error.kept_notice().unwrap_or_else(|| {
                        format!("{what_happened} Captured text is on the clipboard.")
                    }),
                    error.headline(),
                ),
                Err(copy_error) => (
                    format!(
                        "{what_happened} Clipboard recovery failed: {copy_error} Your text follows:\n{text}"
                    ),
                    "Clipboard failed — text in Settings".to_owned(),
                ),
            }
        };
        Finished {
            causes: causes(error),
            ..Finished::kept(notice, headline)
        }
    }

    /// Runs one host call off the async runtime and records its latency and outcome.
    async fn call<T: Send + 'static>(
        &self,
        recorder: &Recorder,
        name: &'static str,
        call: impl FnOnce(&H) -> Result<T, HostError> + Send + 'static,
    ) -> Result<T, HostError> {
        call_host(Arc::clone(&self.host), &recorder.metrics(), name, call).await
    }
}

/// Runs `call` on the host off the async threads and records its name, outcome and latency.
async fn call_host<H: Host + 'static, T: Send + 'static>(
    host: Arc<H>,
    metrics: &Metrics,
    name: &'static str,
    call: impl FnOnce(&H) -> Result<T, HostError> + Send + 'static,
) -> Result<T, HostError> {
    let started = Instant::now();
    let result = tokio::task::spawn_blocking(move || call(&host))
        .await
        .unwrap_or_else(|_| {
            Err(HostError::MaybePartial(
                "The desktop action stopped unexpectedly. Check the target before retrying."
                    .to_owned(),
            ))
        });
    metrics.metric(
        Event::HostCall,
        match &result {
            Ok(_) => "ok",
            Err(HostError::Unsupported(_)) => "unsupported",
            Err(HostError::NothingTyped(_)) => "nothing_typed",
            Err(HostError::MaybePartial(_)) => "maybe_partial",
        },
        Some(started.elapsed()),
        json!({"call": name}),
    );
    result
}

/// Records what a clipboard restore did, as counts and the snapshot's latency, never contents.
fn record_restore(metrics: &Metrics, restored: Restored) {
    let (outcome, snapshot, fields) = match restored {
        Restored::Back {
            formats,
            bytes,
            skipped_formats,
            snapshot,
        } => (
            "restored",
            Some(snapshot),
            json!({"formats": formats, "bytes": bytes, "skipped_formats": skipped_formats}),
        ),
        Restored::Newer => ("newer", None, json!({})),
        Restored::Kept { why, snapshot } => ("kept", Some(snapshot), json!({"why": why})),
        Restored::Nothing => ("nothing", None, json!({})),
    };
    metrics.metric(Event::ClipboardRestore, outcome, snapshot, fields);
}

#[cfg(test)]
mod tests {
    use super::fakes::{FakeDraft, FakeFieldSource, FakeHost, FakeProbe, FakeWindow};
    use super::*;
    use crate::audio::AudioError;
    use crate::capture::CaptureRequest;
    use crate::engine::CaptureError;
    use crate::host::FieldWords;
    use crate::learn::{Field, FieldEnd, FieldProbe, watch as learn_watch};
    use crate::metrics::RecordKinds;
    use crate::recognizer::{ConnectFailure, Detail, RecognizerError, SpeechSource};
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    /// A probe whose field resolution waits for the test to release it.
    struct BlockingProbe {
        entered: mpsc::Sender<()>,
        release: Arc<Mutex<mpsc::Receiver<()>>>,
        source: FakeFieldSource,
    }

    impl FieldProbe for BlockingProbe {
        fn field(self: Box<Self>, _pasted: &str) -> Result<Box<dyn Field>, FieldLimit> {
            let _ = self.entered.send(());
            let _ = self
                .release
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv();
            Ok(self.source.field())
        }
    }

    const CONFIG: &str = r#"{
        "apps": {"editor": {"classes": ["Code"]}},
        "scripts": [
            {"phrase": "open the project page", "action": "open_url",
             "destination": "https://github.com/NotPellew/Thalvi", "label": "the project page"},
            {"phrase": "switch to editor", "action": "focus_app", "destination": "editor",
             "label": "the editor"}
        ]
    }"#;

    fn accepted(route: CaptureRoute, text: &str) -> CaptureOutcome {
        CaptureOutcome::Accepted(CaptureRequest {
            route,
            text: text.to_owned(),
        })
    }

    async fn finish(host: FakeHost, outcome: CaptureOutcome) -> (Option<Finished>, Vec<String>) {
        let delivery = Delivery::new(host);
        let recorder = Recorder::disabled();
        let config = DesktopConfig::from_json_str(CONFIG).unwrap();
        let bound = delivery.bind(&config, &recorder).await;
        let finished = delivery.finish(&outcome, &bound, &config, &recorder).await;
        (finished, delivery.host.calls())
    }

    async fn run(host: FakeHost, outcome: CaptureOutcome) -> (Option<String>, Vec<String>) {
        let (finished, calls) = finish(host, outcome).await;
        (finished.map(|finished| finished.notice), calls)
    }

    #[tokio::test]
    async fn copying_text_puts_it_on_the_clipboard_and_says_why_it_could_not() {
        let locked = HostError::Unsupported("The clipboard is locked.".to_owned());
        for (host, expected) in [
            (FakeHost::default(), Ok(())),
            (
                FakeHost::default().failing("copy", locked.clone()),
                Err(locked),
            ),
        ] {
            let delivery = Delivery::new(host);
            let result = delivery.copy_text(&Recorder::disabled(), "fixed").await;
            assert_eq!(result, expected);
            assert_eq!(delivery.host.calls(), ["copy:\"fixed\""]);
        }
    }

    #[tokio::test]
    async fn only_text_that_reached_its_destination_counts_as_delivered_and_each_outcome_has_its_headline()
     {
        let deliver_fails = |message: &str| {
            FakeHost::default().failing("deliver", HostError::NothingTyped(message.to_owned()))
        };
        let no_clipboard = || {
            FakeHost::default().failing("copy", HostError::Unsupported("No clipboard.".to_owned()))
        };
        let failed = |error| CaptureOutcome::Failed {
            error,
            recoverable_text: Some("kept".to_owned()),
        };
        for (host, outcome, expected) in [
            (
                FakeHost::default(),
                accepted(CaptureRoute::Paste, "hi"),
                Some((true, "Delivered", &[][..])),
            ),
            (
                FakeHost::default(),
                accepted(CaptureRoute::Submit, "hi"),
                Some((true, "Delivered", &[])),
            ),
            (
                FakeHost::default(),
                accepted(CaptureRoute::Task, "switch to editor"),
                Some((true, "Delivered", &[])),
            ),
            (
                deliver_fails("No."),
                accepted(CaptureRoute::Paste, "hi"),
                Some((false, "Nothing was pasted — Settings", &[])),
            ),
            (
                deliver_fails("Nope."),
                accepted(CaptureRoute::Paste, "text"),
                Some((false, "Nothing was pasted — Settings", &[])),
            ),
            (
                FakeHost::default(),
                accepted(CaptureRoute::Paste, ""),
                Some((false, "Nothing to paste", &[])),
            ),
            (
                FakeHost::default(),
                accepted(CaptureRoute::Task, "unknown phrase"),
                Some((false, "That task isn't configured yet", &[])),
            ),
            (
                FakeHost::default(),
                accepted(CaptureRoute::Task, "do a backflip"),
                Some((false, "That task isn't configured yet", &[])),
            ),
            (
                FakeHost::default(),
                failed(CaptureError::MicStopped),
                Some((false, "Microphone stopped mid-capture", &[])),
            ),
            (
                FakeHost::default(),
                failed(CaptureError::Audio(AudioError::Busy)),
                Some((false, "Microphone is used by another app", &[])),
            ),
            (
                no_clipboard(),
                failed(CaptureError::Audio(AudioError::Busy)),
                Some((false, "Clipboard failed — text in Settings", &[])),
            ),
            (
                FakeHost::default(),
                CaptureOutcome::Failed {
                    error: CaptureError::Recognizer(RecognizerError::Unreachable {
                        speech: SpeechSource::direct("Office", "ws://127.0.0.1:8080".to_owned()),
                        reason: ConnectFailure::Refused,
                        detail: Detail("Connection refused (os error 111)".to_owned()),
                    }),
                    recoverable_text: None,
                },
                Some((
                    false,
                    "Can't reach speech server — Settings",
                    &["Connection refused (os error 111)"],
                )),
            ),
            (
                FakeHost::default(),
                CaptureOutcome::Cancelled { dictated: None },
                None,
            ),
        ] {
            let (finished, _) = finish(host, outcome.clone()).await;
            assert_eq!(
                finished.map(|finished| (finished.delivered, finished.headline, finished.causes)),
                expected.map(|(delivered, headline, causes)| (
                    delivered,
                    headline.to_owned(),
                    causes.iter().map(|cause| (*cause).to_owned()).collect()
                )),
                "{outcome:?}"
            );
        }
    }

    fn calls(calls: &[&str]) -> Vec<String> {
        calls.iter().map(|call| (*call).to_owned()).collect()
    }

    #[tokio::test]
    async fn only_a_paste_with_learning_on_arms_and_resolves_a_field_probe() {
        let source = FakeFieldSource::default();
        source.text("before cyber x2 after");
        let draft = FakeDraft::default();
        draft.set_state(DraftState::Showing);
        let cases = [
            (
                "paste with the switch on",
                accepted(CaptureRoute::Paste, "cyber x2"),
                FakeHost::default().watching(FakeProbe::new(source.clone())),
                r#"{"stt":{"learn_from_corrections":true}}"#,
                true,
            ),
            (
                "paste committed directly into the field",
                accepted(CaptureRoute::Paste, "cyber x2"),
                FakeHost::default()
                    .drafting(Arc::new(draft.clone()))
                    .watching(FakeProbe::new(source.clone())),
                r#"{"live_words":"field","stt":{"learn_from_corrections":true}}"#,
                true,
            ),
            (
                "paste with the switch off",
                accepted(CaptureRoute::Paste, "cyber x2"),
                FakeHost::default().watching(FakeProbe::new(source.clone())),
                "{}",
                false,
            ),
            (
                "submit",
                accepted(CaptureRoute::Submit, "cyber x2"),
                FakeHost::default().watching(FakeProbe::new(source.clone())),
                r#"{"stt":{"learn_from_corrections":true}}"#,
                false,
            ),
            (
                "a terminal hold-back",
                accepted(CaptureRoute::Paste, "line\nbreak"),
                FakeHost::default()
                    .terminal()
                    .watching(FakeProbe::new(source.clone())),
                r#"{"stt":{"learn_from_corrections":true}}"#,
                false,
            ),
        ];
        for (label, outcome, host, json, watches) in cases {
            let delivery = Delivery::new(host.clone());
            let config = DesktopConfig::from_json_str(json).unwrap();
            let bound = delivery.bind(&config, &Recorder::disabled()).await;
            let finished = delivery
                .finish(&outcome, &bound, &config, &Recorder::disabled())
                .await
                .expect("an accepted capture is settled");
            assert_eq!(
                host.calls().contains(&"watch_field".to_owned()),
                watches,
                "{label}"
            );
            assert_eq!(finished.field.is_some(), watches, "{label}");
        }

        assert_eq!(draft.commits(), ["cyber x2"]);

        let limit = FakeHost::default().watching(FakeProbe::unavailable(
            crate::learn::FieldLimit::NoAccessibility,
        ));
        let delivery = Delivery::new(limit.clone());
        let config =
            DesktopConfig::from_json_str(r#"{"stt":{"learn_from_corrections":true}}"#).unwrap();
        let bound = delivery
            .bind(
                &DesktopConfig::from_json_str("{}").unwrap(),
                &Recorder::disabled(),
            )
            .await;
        let finished = delivery
            .finish(
                &accepted(CaptureRoute::Paste, "cyber x2"),
                &bound,
                &config,
                &Recorder::disabled(),
            )
            .await
            .expect("an accepted capture is settled");
        assert!(
            matches!(
                finished.field,
                Some(Err(crate::learn::FieldLimit::NoAccessibility))
            ),
            "the reason reaches the runner"
        );
    }

    #[tokio::test]
    async fn a_blocking_probe_never_holds_back_delivery_and_the_watch_resumes_after_it() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let source = FakeFieldSource::default();
        source.text("before cyber x2 after");
        source.text("before Cybrex2 after");
        source.end(FieldEnd::FocusLeft);
        let host = FakeHost::default().watching_boxed(Box::new(BlockingProbe {
            entered: entered_tx,
            release: Arc::new(Mutex::new(release_rx)),
            source,
        }));
        let delivery = Delivery::new(host);
        let config =
            DesktopConfig::from_json_str(r#"{"stt":{"learn_from_corrections":true}}"#).unwrap();
        let bound = delivery
            .bind(
                &DesktopConfig::from_json_str("{}").unwrap(),
                &Recorder::disabled(),
            )
            .await;
        let finished = tokio::time::timeout(
            Duration::from_secs(2),
            delivery.finish(
                &accepted(CaptureRoute::Paste, "cyber x2"),
                &bound,
                &config,
                &Recorder::disabled(),
            ),
        )
        .await
        .expect("delivery did not wait for the field")
        .expect("an accepted capture is settled");
        assert!(finished.delivered, "the paste was admitted");
        let Some(Ok(probe)) = finished.field else {
            panic!("a probe was handed on");
        };
        assert!(
            entered_rx.try_recv().is_err(),
            "the paste path did not resolve the probe"
        );
        let task = tokio::spawn(async move {
            let field = tokio::task::spawn_blocking(move || probe.field("cyber x2"))
                .await
                .expect("the probe task");
            let (_enabled, enabled_rx) = tokio::sync::watch::channel(true);
            let (_cancel, cancel_rx) = tokio::sync::oneshot::channel();
            learn_watch(
                field,
                "cyber x2",
                &[],
                enabled_rx,
                cancel_rx,
                &Recorder::disabled().metrics(),
            )
            .await
        });
        let entered = tokio::task::spawn_blocking(move || entered_rx.recv())
            .await
            .expect("the entry task");
        assert!(entered.is_ok(), "the watch resolved the probe");
        release_tx.send(()).expect("the watch is still waiting");
        let learned = task.await.expect("the watch task");
        assert_eq!(learned.corrected.as_deref(), Some("Cybrex2"));
    }

    #[tokio::test]
    async fn paste_and_submit_hand_the_host_the_text_with_line_breaks_kept_and_normalized() {
        for (route, text, expected) in [
            (
                CaptureRoute::Paste,
                "café 👋 --help $(x)",
                "deliver:the editor:\"café 👋 --help $(x)\":enter=false",
            ),
            (
                CaptureRoute::Write,
                "Hi Anna,\r\n\r\n\tSorry\rBob",
                "deliver:the editor:\"Hi Anna,\\n\\n\\tSorry\\nBob\":enter=false",
            ),
            (
                CaptureRoute::Submit,
                "run it",
                "deliver:the editor:\"run it\":enter=true",
            ),
            (
                CaptureRoute::Submit,
                "",
                "deliver:the editor:\"\":enter=true",
            ),
        ] {
            let (finished, seen) = finish(FakeHost::default(), accepted(route, text)).await;
            let finished = finished.unwrap();
            assert!(finished.delivered, "{route:?} {text}");
            assert_eq!(finished.notice, "Delivered.", "{route:?} {text}");
            assert_eq!(
                seen,
                calls(&["capture_target", expected]),
                "{route:?} {text}"
            );
        }
    }

    #[tokio::test]
    async fn a_terminal_gets_only_single_lines_and_confirmed_submits() {
        let held_back = "Thalvi did not paste these lines into the terminal, because a pasted line break can run a command. Captured text is on the clipboard.";
        for (route, text, spoken_formatting, delivered, host_call, notice) in [
            (
                CaptureRoute::Paste,
                "first\nsecond",
                false,
                false,
                "copy:\"first\\nsecond\"",
                held_back,
            ),
            (
                CaptureRoute::Paste,
                "first new line second",
                true,
                false,
                "copy:\"first\\nsecond\"",
                held_back,
            ),
            (
                CaptureRoute::Write,
                "first\r\nsecond",
                false,
                false,
                "copy:\"first\\r\\nsecond\"",
                held_back,
            ),
            (
                CaptureRoute::Paste,
                "ls\t-la",
                false,
                true,
                "deliver:the editor:\"ls\\t-la\":enter=false",
                "Delivered.",
            ),
            (
                CaptureRoute::Submit,
                "first\nsecond",
                false,
                true,
                "deliver:the editor:\"first\\nsecond\":enter=true",
                "Delivered.",
            ),
        ] {
            let (text, _) = crate::spoken::format(
                text.to_owned(),
                Vec::new(),
                crate::spoken::Options {
                    formatting: spoken_formatting,
                    symbols: false,
                },
            );
            let (finished, seen) =
                finish(FakeHost::default().terminal(), accepted(route, &text)).await;
            let finished = finished.unwrap();
            assert_eq!(
                seen,
                calls(&["capture_target", host_call]),
                "{route:?} {text:?}"
            );
            assert_eq!(finished.delivered, delivered, "{route:?} {text:?}");
            assert_eq!(finished.notice, notice, "{route:?} {text:?}");
        }
    }

    #[tokio::test]
    async fn a_desktop_that_only_copies_or_hit_the_shell_says_so_and_does_not_copy_twice() {
        for (host, route, enter, notice) in [
            (
                FakeHost::default().clipboard_only(),
                CaptureRoute::Paste,
                false,
                "Copied — press Ctrl+V to paste",
            ),
            (
                FakeHost::default().clipboard_only(),
                CaptureRoute::Submit,
                true,
                "Copied — press Ctrl+V then Enter",
            ),
            (
                FakeHost::default().copied_from_shell(),
                CaptureRoute::Paste,
                false,
                "Copied — the desktop was in front. Press Ctrl+V to paste.",
            ),
        ] {
            let (finished, seen) = finish(host, accepted(route, "secret words")).await;
            let finished = finished.unwrap();
            assert!(finished.delivered, "{route:?}");
            assert_eq!(finished.notice, notice, "{route:?}");
            assert_eq!(
                seen,
                calls(&[
                    "capture_target",
                    &format!("deliver:the editor:\"secret words\":enter={enter}"),
                ]),
                "{route:?}: the host's delivery is the one copy"
            );
        }
    }

    #[tokio::test]
    async fn an_empty_paste_pastes_and_copies_nothing() {
        let (notice, seen) = run(FakeHost::default(), accepted(CaptureRoute::Paste, "")).await;
        assert_eq!(notice.as_deref(), Some("There was nothing to paste."));
        assert_eq!(seen, calls(&["capture_target"]));
    }

    #[tokio::test]
    async fn every_failure_says_what_happened_and_keeps_the_text_on_the_clipboard() {
        let deliver = |route: CaptureRoute, text: &str| {
            format!(
                "deliver:the editor:{text:?}:enter={}",
                route == CaptureRoute::Submit
            )
        };
        for (host, outcome, expected, seen) in [
            (
                FakeHost::default().failing(
                    "deliver",
                    HostError::Unsupported(
                        "Pasting needs wtype, which is not installed.".to_owned(),
                    ),
                ),
                accepted(CaptureRoute::Submit, "keep me"),
                "Pasting needs wtype, which is not installed. Captured text is on the clipboard.",
                calls(&[
                    "capture_target",
                    &deliver(CaptureRoute::Submit, "keep me"),
                    "copy:\"keep me\"",
                ]),
            ),
            (
                FakeHost::default().failing(
                    "deliver",
                    HostError::NothingTyped("The window closed. Nothing was pasted.".to_owned()),
                ),
                accepted(CaptureRoute::Submit, "keep me"),
                "The window closed. Nothing was pasted. Captured text is on the clipboard.",
                calls(&[
                    "capture_target",
                    &deliver(CaptureRoute::Submit, "keep me"),
                    "copy:\"keep me\"",
                ]),
            ),
            (
                FakeHost::default().failing(
                    "deliver",
                    HostError::MaybePartial(
                        "Thalvi may or may not have pasted the text.".to_owned(),
                    ),
                ),
                accepted(CaptureRoute::Submit, "keep me"),
                "Thalvi may or may not have pasted the text. Captured text is on the clipboard.",
                calls(&[
                    "capture_target",
                    &deliver(CaptureRoute::Submit, "keep me"),
                    "copy:\"keep me\"",
                ]),
            ),
            (
                FakeHost::default().failing(
                    "capture_target",
                    HostError::NothingTyped(
                        "The desktop did not identify the focused window.".to_owned(),
                    ),
                ),
                accepted(CaptureRoute::Paste, "keep me"),
                "The desktop did not identify the focused window. Nothing was pasted. Captured text is on the clipboard.",
                calls(&["capture_target", "copy:\"keep me\""]),
            ),
            (
                FakeHost::default().failing("deliver", HostError::NothingTyped("Gone.".to_owned())),
                accepted(CaptureRoute::Submit, ""),
                "Gone.",
                calls(&["capture_target", &deliver(CaptureRoute::Submit, "")]),
            ),
            (
                FakeHost::default().panicking("deliver"),
                accepted(CaptureRoute::Paste, "keep me"),
                "The desktop action stopped unexpectedly. Check the target before retrying. Captured text is on the clipboard.",
                calls(&[
                    "capture_target",
                    &deliver(CaptureRoute::Paste, "keep me"),
                    "copy:\"keep me\"",
                ]),
            ),
        ] {
            let (notice, seen_calls) = run(host, outcome.clone()).await;
            assert_eq!(notice.as_deref(), Some(expected), "{outcome:?}: {expected}");
            assert_eq!(seen_calls, seen, "{outcome:?}: {expected}");
        }
    }

    #[tokio::test]
    async fn text_with_control_characters_is_never_sent_to_the_host() {
        for text in ["esc\u{1b}[A", "bell\u{7}", "next\u{85}line"] {
            let (notice, seen) =
                run(FakeHost::default(), accepted(CaptureRoute::Paste, text)).await;
            assert!(
                notice.as_deref().is_some_and(|notice| notice.starts_with(
                    "The text contains control characters that could act in the window. Nothing was pasted."
                ) && notice
                    .ends_with("Captured text is on the clipboard.")),
                "{text:?}: {notice:?}"
            );
            assert_eq!(
                seen,
                calls(&["capture_target", &format!("copy:{text:?}")]),
                "{text:?}"
            );
        }
    }

    #[tokio::test]
    async fn when_the_clipboard_fails_too_the_notice_carries_the_text() {
        let (notice, _) = run(
            FakeHost::default()
                .failing("deliver", HostError::NothingTyped("Nope.".to_owned()))
                .failing("copy", HostError::Unsupported("No clipboard.".to_owned())),
            accepted(CaptureRoute::Paste, "keep me"),
        )
        .await;
        assert_eq!(
            notice.as_deref(),
            Some("Nope. Clipboard recovery failed: No clipboard. Your text follows:\nkeep me")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_paste_that_reached_the_window_restores_the_clipboard_once_after_the_last() {
        let failed = CaptureOutcome::Failed {
            error: CaptureError::NotReady {
                waited: Duration::from_secs(8),
                speech: SpeechSource::direct("Office", "ws://127.0.0.1:8080".to_owned()),
            },
            recoverable_text: Some("so far".to_owned()),
        };
        let refused = HostError::NothingTyped("The window changed.".to_owned());
        for (case, host, outcome, restores) in [
            (
                "paste",
                FakeHost::default(),
                accepted(CaptureRoute::Paste, "hi"),
                true,
            ),
            (
                "enter only",
                FakeHost::default(),
                accepted(CaptureRoute::Submit, ""),
                true,
            ),
            (
                "terminal hold-back",
                FakeHost::default().terminal(),
                accepted(CaptureRoute::Paste, "a\nb"),
                false,
            ),
            (
                "copies only",
                FakeHost::default().clipboard_only(),
                accepted(CaptureRoute::Paste, "hi"),
                false,
            ),
            (
                "refused paste",
                FakeHost::default().failing("deliver", refused),
                accepted(CaptureRoute::Paste, "hi"),
                false,
            ),
            ("failed capture", FakeHost::default(), failed.clone(), false),
        ] {
            let delivery = Delivery::new(host);
            let recorder = Recorder::disabled();
            let config = DesktopConfig::from_json_str(CONFIG).unwrap();
            let bound = delivery.bind(&config, &recorder).await;
            delivery.finish(&outcome, &bound, &config, &recorder).await;
            delivery.copy_text(&recorder, "draft").await.unwrap();
            let pasted = tokio::time::Instant::now();
            assert_eq!(delivery.restored().await, restores, "{case}");
            let restore_calls = delivery
                .host()
                .calls()
                .iter()
                .filter(|call| *call == "restore_clipboard")
                .count();
            assert_eq!(restore_calls, usize::from(restores), "{case}");
            if restores {
                assert_eq!(pasted.elapsed(), RESTORE_AFTER, "{case}");
            }
        }

        let delivery = Delivery::new(FakeHost::default());
        let recorder = Recorder::disabled();
        let config = DesktopConfig::from_json_str(CONFIG).unwrap();
        let bound = delivery.bind(&config, &recorder).await;
        let paste = accepted(CaptureRoute::Paste, "hi");
        delivery.finish(&paste, &bound, &config, &recorder).await;
        tokio::time::advance(Duration::from_millis(300)).await;
        delivery.finish(&paste, &bound, &config, &recorder).await;
        let second = tokio::time::Instant::now();
        assert!(delivery.restored().await);
        assert_eq!(second.elapsed(), RESTORE_AFTER);
        tokio::time::advance(Duration::from_secs(1)).await;
        let calls = delivery.host().calls();
        assert_eq!(
            calls
                .iter()
                .filter(|call| *call == "restore_clipboard")
                .count(),
            1,
            "the first paste's restore gave way to the second's: {calls:?}"
        );
    }

    #[tokio::test]
    async fn failed_and_cancelled_captures_keep_the_text_and_deliver_nothing() {
        let failed = |recoverable_text: Option<&str>| CaptureOutcome::Failed {
            error: CaptureError::NotReady {
                waited: Duration::from_secs(8),
                speech: SpeechSource::direct("Office", "ws://127.0.0.1:8080".to_owned()),
            },
            recoverable_text: recoverable_text.map(str::to_owned),
        };
        let (notice, seen) = run(FakeHost::default(), failed(Some("so far"))).await;
        assert_eq!(
            notice.as_deref(),
            Some(
                "The speech server \"Office\" at ws://127.0.0.1:8080 was not ready after 8 seconds. Nothing was delivered. Check that it is running, or fix its address under Settings → Recognition. Captured text is on the clipboard."
            )
        );
        assert_eq!(seen, calls(&["capture_target", "copy:\"so far\""]));

        let (notice, seen) = run(FakeHost::default(), failed(None)).await;
        assert_eq!(
            notice.as_deref(),
            Some(
                "The speech server \"Office\" at ws://127.0.0.1:8080 was not ready after 8 seconds. Nothing was delivered. Check that it is running, or fix its address under Settings → Recognition."
            )
        );
        assert_eq!(seen, calls(&["capture_target"]));

        let (notice, seen) = run(
            FakeHost::default(),
            CaptureOutcome::Cancelled { dictated: None },
        )
        .await;
        assert_eq!(notice, None);
        assert_eq!(seen, calls(&["capture_target"]));

        let writing_failed = CaptureOutcome::Failed {
            error: CaptureError::Writing(crate::writing::WritingError::Timeout),
            recoverable_text: Some("tell Anna I'm late".to_owned()),
        };
        let (finished, typed) = finish(FakeHost::default(), writing_failed).await;
        let finished = finished.unwrap();
        assert!(!finished.delivered);
        assert_eq!(
            finished.notice,
            "The writing model took longer than 15 seconds. Nothing was pasted. Captured text is on the clipboard."
        );
        assert_eq!(typed, ["capture_target", "copy:\"tell Anna I'm late\""]);
    }

    /// Binds with live words in the field, so the bound capture carries `draft`, and finishes
    /// `outcome`; returns what delivery said and what the host saw.
    async fn drafted(
        host: FakeHost,
        draft: &FakeDraft,
        outcome: CaptureOutcome,
    ) -> (Option<Finished>, Vec<String>) {
        let delivery = Delivery::new(host.drafting(Arc::new(draft.clone())));
        let recorder = Recorder::disabled();
        let config = DesktopConfig::from_json_str(r#"{"live_words": "field"}"#).unwrap();
        let bound = delivery.bind(&config, &recorder).await;
        assert!(
            bound.draft().is_some(),
            "live words in the field open a draft"
        );
        let finished = delivery.finish(&outcome, &bound, &config, &recorder).await;
        (finished, delivery.host.calls())
    }

    #[tokio::test]
    async fn a_one_line_paste_with_a_showing_draft_commits_into_the_field_and_never_touches_the_clipboard()
     {
        let draft = FakeDraft::default();
        draft.set_state(DraftState::Showing);
        let (finished, seen) = drafted(
            FakeHost::default(),
            &draft,
            accepted(CaptureRoute::Paste, "hello there"),
        )
        .await;
        let finished = finished.unwrap();
        assert!(finished.delivered);
        assert_eq!(finished.notice, "Delivered.");
        assert_eq!(draft.commits(), ["hello there"]);
        assert_eq!(draft.clears(), 0, "a committed draft is not cleared first");
        assert!(seen.contains(&"field_draft".to_owned()), "{seen:?}");
        assert!(
            !seen.iter().any(|call| call.starts_with("deliver")
                || call.starts_with("copy")
                || call.starts_with("restore_clipboard")),
            "a committed draft never pastes nor touches the clipboard: {seen:?}"
        );
    }

    #[tokio::test]
    async fn a_draft_that_cannot_take_the_text_is_cleared_and_the_paste_runs_as_today() {
        let cases = [
            (
                "multi-line",
                FakeHost::default(),
                CaptureRoute::Paste,
                "one\ntwo",
                DraftState::Showing,
                None,
                true,
            ),
            (
                "a terminal's multi-line",
                FakeHost::default().terminal(),
                CaptureRoute::Paste,
                "one\ntwo",
                DraftState::Showing,
                None,
                false,
            ),
            (
                "a submit",
                FakeHost::default(),
                CaptureRoute::Submit,
                "hi",
                DraftState::Showing,
                None,
                true,
            ),
            (
                "over 4,000 bytes",
                FakeHost::default(),
                CaptureRoute::Paste,
                &"x".repeat(4_001),
                DraftState::Showing,
                None,
                true,
            ),
            (
                "still opening",
                FakeHost::default(),
                CaptureRoute::Paste,
                "hi",
                DraftState::Opening,
                None,
                true,
            ),
            (
                "the field refused the words",
                FakeHost::default(),
                CaptureRoute::Paste,
                "hi",
                DraftState::Unavailable,
                None,
                true,
            ),
            (
                "a failing commit",
                FakeHost::default(),
                CaptureRoute::Paste,
                "hi",
                DraftState::Showing,
                Some(HostError::NothingTyped(
                    "The input method is not active.".to_owned(),
                )),
                true,
            ),
        ];
        for (label, host, route, text, state, commit_error, pasted) in cases {
            let draft = FakeDraft::default();
            draft.set_state(state);
            let failing = commit_error.is_some();
            if let Some(error) = commit_error {
                draft.failing_commit(error);
            }
            let (finished, seen) = drafted(host, &draft, accepted(route, text)).await;
            assert_eq!(draft.clears(), 1, "{label}: the draft is cleared once");
            let expected_commits: Vec<String> = if failing {
                vec![text.to_owned()]
            } else {
                Vec::new()
            };
            assert_eq!(draft.commits(), expected_commits, "{label}");
            assert_eq!(
                seen.iter().any(|call| call.starts_with("deliver")),
                pasted,
                "{label}: the host paste path runs as today: {seen:?}"
            );
            if !pasted {
                assert!(
                    seen.iter().any(|call| call.starts_with("copy")),
                    "{label}: the held-back text went to the clipboard: {seen:?}"
                );
            }
            assert!(
                finished.is_some_and(|finished| finished.delivered == pasted),
                "{label}: not delivered as expected"
            );
        }
    }

    #[tokio::test]
    async fn a_field_that_lost_focus_mid_capture_is_never_written_into_again() {
        // Focus left the field while the draft was showing in it and then came back (or the
        // capture ended while away): the field may already hold the shown words as plain
        // text, so delivery holds the final text instead of inserting it a second time.
        // High risk: #950
        let cases = [
            (
                "a paste after focus left and returned",
                CaptureRoute::Paste,
                "the whole dictation",
                false,
            ),
            (
                "a write after focus left and returned",
                CaptureRoute::Write,
                "the whole dictation",
                false,
            ),
            (
                "a submit after focus left and returned",
                CaptureRoute::Submit,
                "the whole dictation",
                false,
            ),
            (
                "multi-line text after focus left and returned",
                CaptureRoute::Paste,
                "one\ntwo",
                false,
            ),
            (
                "focus loss observed while clearing for Submit",
                CaptureRoute::Submit,
                "the whole dictation",
                true,
            ),
        ];
        for (label, route, text, during_clear) in cases {
            let draft = FakeDraft::default();
            if during_clear {
                draft.set_state(DraftState::Showing);
                draft.state_on_clear(DraftState::MaybeInField);
            } else {
                draft.set_state(DraftState::MaybeInField);
            }
            let (finished, seen) =
                drafted(FakeHost::default(), &draft, accepted(route, text)).await;
            let finished = finished.unwrap();
            assert_eq!(
                draft.commits(),
                Vec::<String>::new(),
                "{label}: nothing is committed into the field again"
            );
            assert!(
                !seen.iter().any(|call| call.starts_with("deliver")),
                "{label}: nothing is pasted into the field again: {seen:?}"
            );
            assert_eq!(draft.clears(), 1, "{label}: the draft is cleared once");
            assert!(
                seen.iter().any(|call| call.starts_with("copy")),
                "{label}: the held text went to the clipboard: {seen:?}"
            );
            assert!(!finished.delivered, "{label}: not delivered into the field");
            assert_eq!(
                finished.headline, "Copied — check the text field",
                "{label}: the overlay says why the words were held"
            );
            assert!(
                finished
                    .notice
                    .contains("Captured text is on the clipboard"),
                "{label}: the notice says where the text went: {}",
                finished.notice
            );
        }
    }

    #[tokio::test]
    async fn a_cancelled_capture_with_a_draft_never_commits_nor_pastes() {
        let draft = FakeDraft::default();
        draft.set_state(DraftState::Showing);
        let (finished, seen) = drafted(
            FakeHost::default(),
            &draft,
            CaptureOutcome::Cancelled {
                dictated: Some("half a thought".to_owned()),
            },
        )
        .await;
        assert!(finished.is_none());
        assert_eq!(draft.commits(), Vec::<String>::new());
        assert!(
            draft.shown().is_empty(),
            "delivery never shows words itself; the capture's partials do"
        );
        assert_eq!(seen, calls(&["capture_target", "field_draft"]));
    }

    #[tokio::test]
    async fn a_busy_seat_reports_its_problem_and_the_capture_pastes_in_the_overlay_as_today() {
        let problem = "Another input method is running, so words show in the overlay.".to_owned();
        let draft = FakeDraft::default();
        draft.set_state(DraftState::Unavailable); // the seat is busy, so the field refuses the words
        let host = FakeHost::default()
            .drafting(Arc::new(draft.clone()))
            .field_words(FieldWords::Offered {
                problem: Some(problem.clone()),
            });
        let (finished, seen) =
            drafted(host.clone(), &draft, accepted(CaptureRoute::Paste, "hi")).await;
        assert!(
            finished.is_some_and(|finished| finished.delivered),
            "a busy seat does not hold the capture back"
        );
        assert_eq!(draft.clears(), 1, "the draft that cannot show is cleared");
        assert_eq!(draft.commits(), Vec::<String>::new());
        assert!(
            seen.iter().any(|call| call.starts_with("deliver")),
            "{seen:?}"
        );
        assert_eq!(
            Host::field_words(&host),
            FieldWords::Offered {
                problem: Some(problem)
            },
            "Settings reads the sticky problem through the host"
        );
    }

    #[tokio::test]
    async fn live_words_in_the_overlay_never_open_a_draft_and_a_refused_draft_pastes_as_today() {
        // The default keeps the overlay: no draft is asked for.
        let delivery = Delivery::new(FakeHost::default().drafting(Arc::new(FakeDraft::default())));
        let recorder = Recorder::disabled();
        let config = DesktopConfig::from_json_str("{}").unwrap();
        let bound = delivery.bind(&config, &recorder).await;
        assert!(bound.draft().is_none());
        assert_eq!(delivery.host.calls(), calls(&["capture_target"]));

        // A desktop that cannot open one binds without a draft and delivers as today.
        let refused = FakeHost::default()
            .failing(
                "field_draft",
                HostError::Unsupported("No input method.".to_owned()),
            )
            .drafting(Arc::new(FakeDraft::default()));
        let (finished, seen) = {
            let delivery = Delivery::new(refused);
            let config = DesktopConfig::from_json_str(r#"{"live_words": "field"}"#).unwrap();
            let bound = delivery.bind(&config, &recorder).await;
            assert!(bound.draft().is_none(), "a refused draft binds none");
            let finished = delivery
                .finish(
                    &accepted(CaptureRoute::Paste, "hi"),
                    &bound,
                    &config,
                    &recorder,
                )
                .await;
            (finished, delivery.host.calls())
        };
        assert!(finished.is_some_and(|finished| finished.delivered));
        assert_eq!(
            seen,
            calls(&[
                "capture_target",
                "field_draft",
                "deliver:the editor:\"hi\":enter=false"
            ])
        );
    }

    #[tokio::test]
    async fn a_microphone_failure_says_what_was_kept_only_when_words_were_heard() {
        let cases = [
            (
                AudioError::DeviceLost,
                "The microphone was disconnected. What you said so far is on the clipboard.",
            ),
            (
                AudioError::DeviceChanged,
                "The default microphone changed. What you said so far is on the clipboard.",
            ),
            (
                AudioError::Dropped,
                "Thalvi could not keep up with the microphone audio. What you said so far is on the clipboard.",
            ),
            (
                AudioError::StreamFailed(cpal::ErrorKind::BackendError.into()),
                "The microphone stopped working. What you said so far is on the clipboard.",
            ),
        ];
        for (error, with_words) in cases {
            let failed = |text: Option<&str>| CaptureOutcome::Failed {
                error: CaptureError::Audio(error.clone()),
                recoverable_text: text.map(str::to_owned),
            };
            let (notice, seen) = run(FakeHost::default(), failed(Some("so far"))).await;
            assert_eq!(notice.as_deref(), Some(with_words), "{error}");
            assert_eq!(
                seen,
                calls(&["capture_target", "copy:\"so far\""]),
                "{error}"
            );

            let (notice, seen) = run(FakeHost::default(), failed(None)).await;
            assert_eq!(
                notice.as_deref(),
                Some(error.to_string().as_str()),
                "{error}"
            );
            assert_eq!(seen, calls(&["capture_target"]), "{error}");
        }
    }

    #[tokio::test]
    async fn scripted_tasks_run_through_the_host() {
        for (spoken, notice, call) in [
            (
                "Open the project page.",
                "Asked the browser to open the project page.",
                "open_url:https://github.com/NotPellew/Thalvi",
            ),
            ("switch to editor", "Focused the editor.", "focus_app:Code"),
            (
                "open example.com",
                "Asked the browser to open example.com.",
                "open_url:https://example.com/",
            ),
        ] {
            let (seen_notice, seen) =
                run(FakeHost::default(), accepted(CaptureRoute::Task, spoken)).await;
            assert_eq!(seen_notice.as_deref(), Some(notice), "{spoken}");
            assert_eq!(seen, calls(&["capture_target", call]), "{spoken}");
        }
    }

    #[tokio::test]
    async fn task_captures_record_the_destination_they_tried_never_the_wake_window() {
        use crate::history::{Capture, Outcome};

        const TASK_CONFIG: &str = r#"{
            "apps": {"editor": {"classes": ["Code"]}},
            "scripts": [
                {"phrase": "open the project page", "action": "open_url",
                 "destination": "https://github.com/NotPellew/Thalvi", "label": "the project page"},
                {"phrase": "switch to editor", "action": "focus_app", "destination": "editor",
                 "label": "the code editor"}
            ]
        }"#;

        async fn capture_of(host: FakeHost, spoken: &str) -> Option<Capture> {
            let delivery = Delivery::new(host);
            let recorder = Recorder::disabled();
            let config = DesktopConfig::from_json_str(TASK_CONFIG).unwrap();
            let bound = delivery.bind(&config, &recorder).await;
            assert_eq!(bound.window().as_deref(), Some("the editor"));
            let outcome = accepted(CaptureRoute::Task, spoken);
            let finished = delivery.finish(&outcome, &bound, &config, &recorder).await;
            Capture::of(&outcome, finished.as_ref(), bound.window())
        }

        for (spoken, target, outcome) in [
            (
                "open the project page",
                Some("https://github.com/NotPellew/Thalvi"),
                Outcome::Accepted,
            ),
            (
                "switch to editor",
                Some("the code editor"),
                Outcome::Accepted,
            ),
            ("do a backflip", None, Outcome::Failed),
        ] {
            let capture = capture_of(FakeHost::default(), spoken).await.unwrap();
            assert_eq!(
                (capture.target.as_deref(), capture.outcome),
                (target, outcome),
                "{spoken}"
            );
        }

        let failed = capture_of(
            FakeHost::default().failing(
                "focus_app",
                HostError::NothingTyped("No window of that app is open.".to_owned()),
            ),
            "switch to editor",
        )
        .await
        .unwrap();
        assert_eq!(
            (failed.target.as_deref(), failed.outcome),
            (Some("the code editor"), Outcome::Failed)
        );
    }

    #[tokio::test]
    async fn unknown_failed_and_impossible_tasks_keep_the_captured_text() {
        let (notice, seen) = run(
            FakeHost::default(),
            accepted(CaptureRoute::Task, "do a backflip"),
        )
        .await;
        assert_eq!(
            notice.as_deref(),
            Some("That task isn't configured yet. Captured text is on the clipboard.")
        );
        assert_eq!(seen, calls(&["capture_target", "copy:\"do a backflip\""]));

        let (notice, seen) = run(
            FakeHost::default().failing(
                "focus_app",
                HostError::NothingTyped("No window of that app is open.".to_owned()),
            ),
            accepted(CaptureRoute::Task, "switch to editor"),
        )
        .await;
        assert_eq!(
            notice.as_deref(),
            Some("No window of that app is open. Captured text is on the clipboard.")
        );
        assert_eq!(
            seen,
            calls(&[
                "capture_target",
                "focus_app:Code",
                "copy:\"switch to editor\""
            ])
        );

        let (notice, seen) = run(
            FakeHost::default().failing(
                "focus_app",
                HostError::Unsupported(
                    "Switching apps is unavailable on GNOME Wayland.".to_owned(),
                ),
            ),
            accepted(CaptureRoute::Task, "switch to editor"),
        )
        .await;
        assert_eq!(
            notice.as_deref(),
            Some(
                "Switching apps is unavailable on GNOME Wayland. Captured text is on the clipboard."
            )
        );
        assert_eq!(
            seen.last().map(String::as_str),
            Some("copy:\"switch to editor\"")
        );
    }

    #[test]
    fn only_a_pending_submit_asks_for_confirmation_and_names_the_window() {
        let pending = |route| EngineState::PendingEnding {
            route,
            text: "run it".to_owned(),
            waiting_for_quiet: false,
            preview: None,
        };
        assert_eq!(
            submit_notice(&pending(CaptureRoute::Submit), "firefox").as_deref(),
            Some(
                "Submit to firefox? This presses Enter. Stay quiet to confirm, or speak to continue.\nrun it"
            )
        );
        for state in [
            pending(CaptureRoute::Paste),
            pending(CaptureRoute::Task),
            EngineState::Listening,
        ] {
            assert_eq!(submit_notice(&state, "firefox"), None, "{state:?}");
        }
    }

    #[test]
    fn a_bound_window_names_its_app_only_when_bound_and_supported() {
        let bound = Bound::without_draft(Ok(FakeWindow("firefox")));
        assert_eq!(bound.window().as_deref(), Some("firefox"));
        let failed = Bound::<FakeWindow>::without_draft(Err(HostError::Unsupported(String::new())));
        assert_eq!(failed.window(), None);
        for (host, copies_only, expected) in [
            (
                FakeHost::default(),
                false,
                Some(WindowApp::new("firefox", "")),
            ),
            (FakeHost::default().clipboard_only(), true, None),
        ] {
            let delivery = Delivery::new(host);
            assert_eq!(delivery.copies_only(), copies_only);
            assert_eq!(delivery.writing_target(&bound), expected);
            assert_eq!(delivery.writing_target(&failed), None);
        }
    }

    #[tokio::test]
    async fn every_host_call_records_its_name_and_outcome_but_no_text() {
        let root =
            std::env::temp_dir().join(format!("thalvi-delivery-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let recorder = Recorder::in_dir(
            RecordKinds {
                metrics: true,
                text: false,
                audio: false,
            },
            &root,
        )
        .unwrap();
        let delivery = Delivery::new(
            FakeHost::default().failing("deliver", HostError::MaybePartial("Stopped.".to_owned())),
        );
        let config = DesktopConfig::from_json_str(CONFIG).unwrap();
        let bound = delivery.bind(&config, &recorder).await;
        delivery
            .finish(
                &accepted(CaptureRoute::Paste, "secret words"),
                &bound,
                &config,
                &recorder,
            )
            .await;
        recorder.finish().await;

        let written = std::fs::read_to_string(root.join("metrics.jsonl")).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let events: Vec<(String, String, bool)> = written
            .lines()
            .map(|line| {
                let line: serde_json::Value = serde_json::from_str(line).unwrap();
                (
                    line["call"].as_str().unwrap().to_owned(),
                    line["outcome"].as_str().unwrap().to_owned(),
                    line["event"] == "desktop_host_call" && line["duration_ms"].is_number(),
                )
            })
            .collect();
        assert_eq!(
            events,
            [
                ("capture_target".to_owned(), "ok".to_owned(), true),
                ("deliver".to_owned(), "maybe_partial".to_owned(), true),
                ("copy".to_owned(), "ok".to_owned(), true),
            ]
        );
        assert!(!written.contains("secret"));
    }

    #[tokio::test]
    async fn a_refused_field_draft_records_its_host_call_outcome_without_any_text() {
        let root = std::env::temp_dir().join(format!("thalvi-draft-metric-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let recorder = Recorder::in_dir(
            RecordKinds {
                metrics: true,
                text: false,
                audio: false,
            },
            &root,
        )
        .unwrap();
        let delivery = Delivery::new(
            FakeHost::default()
                .failing(
                    "field_draft",
                    HostError::Unsupported("No input method.".to_owned()),
                )
                .drafting(Arc::new(FakeDraft::default())),
        );
        let config = DesktopConfig::from_json_str(r#"{"live_words": "field"}"#).unwrap();
        let bound = delivery.bind(&config, &recorder).await;
        assert!(bound.draft().is_none());
        recorder.finish().await;

        let written = std::fs::read_to_string(root.join("metrics.jsonl")).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let events: Vec<(String, String)> = written
            .lines()
            .map(|line| {
                let line: serde_json::Value = serde_json::from_str(line).unwrap();
                (
                    line["call"].as_str().unwrap().to_owned(),
                    line["outcome"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            events,
            [
                ("capture_target".to_owned(), "ok".to_owned()),
                ("field_draft".to_owned(), "unsupported".to_owned()),
            ]
        );
        assert!(
            !written.contains("input method"),
            "the reason stays out of the metrics: {written}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_portal_paste_closes_the_input_session_15_s_after_the_last_one() {
        let delivery = Delivery::new(FakeHost::default().portal());
        let recorder = Recorder::disabled();
        let config = DesktopConfig::from_json_str(CONFIG).unwrap();
        let bound = delivery.bind(&config, &recorder).await;
        let paste = accepted(CaptureRoute::Paste, "hi");
        let releases = |delivery: &Delivery<FakeHost>| {
            delivery
                .host()
                .calls()
                .iter()
                .filter(|call| *call == "release_keys")
                .count()
        };
        delivery.finish(&paste, &bound, &config, &recorder).await;
        tokio::time::advance(Duration::from_millis(14_900)).await;
        tokio::task::yield_now().await;
        assert_eq!(releases(&delivery), 0, "not at 14.9 s");
        tokio::time::advance(Duration::from_millis(100)).await;
        assert!(delivery.released().await, "released at 15 s");
        assert_eq!(releases(&delivery), 1);

        // A paste at 10 s moves the release to 15 s after its own last key.
        let delivery = Delivery::new(FakeHost::default().portal());
        let bound = delivery.bind(&config, &recorder).await;
        delivery.finish(&paste, &bound, &config, &recorder).await;
        tokio::time::advance(Duration::from_secs(10)).await;
        delivery.finish(&paste, &bound, &config, &recorder).await;
        tokio::time::advance(Duration::from_millis(14_900)).await;
        tokio::task::yield_now().await;
        assert_eq!(releases(&delivery), 0, "the second paste moved the release");
        tokio::time::advance(Duration::from_millis(100)).await;
        assert!(delivery.released().await);
        assert_eq!(releases(&delivery), 1, "one release, not one per paste");

        // A paste that made no input calls schedules no release.
        let delivery = Delivery::new(FakeHost::default());
        let bound = delivery.bind(&config, &recorder).await;
        delivery.finish(&paste, &bound, &config, &recorder).await;
        tokio::time::advance(Duration::from_secs(60)).await;
        assert!(!delivery.released().await);
        assert!(
            !delivery
                .host()
                .calls()
                .iter()
                .any(|call| call == "release_keys")
        );
    }

    #[tokio::test]
    async fn portal_calls_record_their_name_outcome_and_latency_and_never_text() {
        let root =
            std::env::temp_dir().join(format!("thalvi-delivery-portal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let recorder = Recorder::in_dir(
            RecordKinds {
                metrics: true,
                text: false,
                audio: false,
            },
            &root,
        )
        .unwrap();
        let delivery = Delivery::new(FakeHost::default().portal());
        let config = DesktopConfig::from_json_str(CONFIG).unwrap();
        let bound = delivery.bind(&config, &recorder).await;
        delivery
            .finish(
                &accepted(CaptureRoute::Paste, "secret words"),
                &bound,
                &config,
                &recorder,
            )
            .await;
        recorder.finish().await;

        let written = std::fs::read_to_string(root.join("metrics.jsonl")).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let portal_events: Vec<(String, String, bool)> = written
            .lines()
            .filter(|line| line.contains("desktop_host_call") && line.contains("portal_"))
            .map(|line| {
                let line: serde_json::Value = serde_json::from_str(line).unwrap();
                (
                    line["call"].as_str().unwrap().to_owned(),
                    line["outcome"].as_str().unwrap().to_owned(),
                    line["duration_ms"].is_number(),
                )
            })
            .collect();
        assert_eq!(
            portal_events,
            [("portal_keys".to_owned(), "ok".to_owned(), true)]
        );
        assert!(!written.contains("secret"));
    }

    /// A warn-level subscriber that keeps every event's message, installed once per test run.
    struct WarnLog(Arc<Mutex<Vec<String>>>);

    impl tracing::Subscriber for WarnLog {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            struct Message(String);
            impl tracing::field::Visit for Message {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            let mut message = Message(String::new());
            event.record(&mut message);
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(message.0);
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    fn warn_log() -> Arc<Mutex<Vec<String>>> {
        static LOGS: std::sync::OnceLock<Arc<Mutex<Vec<String>>>> = std::sync::OnceLock::new();
        LOGS.get_or_init(|| {
            let logs = Arc::new(Mutex::new(Vec::new()));
            let _ = tracing::subscriber::set_global_default(WarnLog(Arc::clone(&logs)));
            logs
        })
        .clone()
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_input_session_release_is_logged_and_an_unsupported_one_is_not() {
        let logs = warn_log();
        for (error, expected) in [
            (
                HostError::NothingTyped("thalvi release probe".to_owned()),
                1,
            ),
            (HostError::Unsupported("thalvi release probe".to_owned()), 0),
        ] {
            logs.lock().unwrap_or_else(PoisonError::into_inner).clear();
            let delivery = Delivery::new(
                FakeHost::default()
                    .portal()
                    .failing("release_keys", error.clone()),
            );
            let recorder = Recorder::disabled();
            let config = DesktopConfig::from_json_str(CONFIG).unwrap();
            let bound = delivery.bind(&config, &recorder).await;
            delivery
                .finish(
                    &accepted(CaptureRoute::Paste, "hi"),
                    &bound,
                    &config,
                    &recorder,
                )
                .await;
            tokio::time::advance(RELEASE_AFTER + Duration::from_millis(100)).await;
            assert!(delivery.released().await, "{error}");
            let warned = logs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter(|message| message.contains("The input session was not closed"))
                .count();
            assert_eq!(warned, expected, "{error}");
        }
    }
}
