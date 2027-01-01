//! A host double that records every call and fails or panics the methods a test names.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use std::collections::VecDeque;

use crate::host::{
    App, AppMatchLimit, AudioDelivery, CopyKind, Delivered, Host, HostError, InputCall, Linking,
    PasteKeys, PasteText, Reference, Restored, WebUrl, WindowApp,
};
use crate::learn::{Field, FieldEnd, FieldLimit, FieldProbe};

/// The window the fake host binds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeWindow(pub &'static str);

impl fmt::Display for FakeWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

type FakeReads = VecDeque<Result<String, FieldEnd>>;

/// The reads a fake field will give, shared with the test that drives them.
#[derive(Clone, Default)]
pub struct FakeFieldSource(Arc<Mutex<(FakeReads, usize)>>);

impl FakeFieldSource {
    /// Queues one read of `text`.
    pub fn text(&self, text: impl Into<String>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .push_back(Ok(text.into()));
    }

    /// Queues one read that ends the field visit.
    pub fn end(&self, end: FieldEnd) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .push_back(Err(end));
    }

    /// A field that reads this source.
    pub fn field(&self) -> Box<dyn Field> {
        Box::new(FakeField {
            source: self.clone(),
        })
    }

    /// How many reads of the field have happened.
    #[must_use]
    pub fn reads(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).1
    }
}

struct FakeField {
    source: FakeFieldSource,
}

impl Field for FakeField {
    fn text(&mut self) -> Result<String, FieldEnd> {
        let mut source = self.source.0.lock().unwrap_or_else(PoisonError::into_inner);
        source.1 += 1;
        source.0.pop_front().unwrap_or_else(|| Ok(String::new()))
    }
}

/// Resolves into the field a test set up, or into a reason it cannot be watched.
#[derive(Clone)]
pub struct FakeProbe {
    source: FakeFieldSource,
    limit: Option<FieldLimit>,
}

impl FakeProbe {
    /// A probe whose field reads `source`.
    #[must_use]
    pub fn new(source: FakeFieldSource) -> Self {
        Self {
            source,
            limit: None,
        }
    }

    /// Why this probe cannot watch a field.
    #[must_use]
    pub fn limit(&self) -> Option<FieldLimit> {
        self.limit.clone()
    }

    /// A probe that cannot watch a field.
    #[must_use]
    pub fn unavailable(limit: FieldLimit) -> Self {
        Self {
            source: FakeFieldSource::default(),
            limit: Some(limit),
        }
    }
}

impl FieldProbe for FakeProbe {
    fn field(self: Box<Self>, _pasted: &str) -> Result<Box<dyn Field>, FieldLimit> {
        match self.limit {
            Some(limit) => Err(limit),
            None => Ok(Box::new(FakeField {
                source: self.source,
            })),
        }
    }
}

#[derive(Clone)]
enum Behavior {
    Fail(HostError),
    Panic,
}

/// Succeeds at everything unless told otherwise.
#[derive(Clone, Default)]
pub struct FakeHost {
    restore: Option<Arc<std::sync::Barrier>>,
    calls: Arc<Mutex<Vec<String>>>,
    behavior: BTreeMap<&'static str, Behavior>,
    clipboard_only: bool,
    shell_copied: bool,
    terminal: bool,
    /// Delivers through an input session, so `deliver` queues one drained input call; the
    /// latency that call is recorded with.
    portal_latency: Option<Duration>,
    input_calls: Arc<Mutex<Vec<InputCall>>>,
    probe: Arc<Mutex<Option<FakeProbe>>>,
    boxed_probe: Arc<Mutex<Option<Box<dyn FieldProbe>>>>,
    /// The pull requests the bound window's menu highlights when asked to link them.
    offered: Vec<u32>,
}

impl FakeHost {
    #[must_use]
    pub fn pause_restore(mut self, barrier: Arc<std::sync::Barrier>) -> Self {
        self.restore = Some(barrier);
        self
    }

    #[must_use]
    pub fn failing(mut self, method: &'static str, error: HostError) -> Self {
        self.behavior.insert(method, Behavior::Fail(error));
        self
    }

    /// Delivers to the clipboard only, as a desktop that cannot type does.
    #[must_use]
    pub fn clipboard_only(mut self) -> Self {
        self.clipboard_only = true;
        self
    }

    /// Sends no keys and reports that the shell was in front when delivery began.
    #[must_use]
    pub fn copied_from_shell(mut self) -> Self {
        self.shell_copied = true;
        self
    }

    /// Binds a terminal.
    #[must_use]
    pub fn terminal(mut self) -> Self {
        self.terminal = true;
        self
    }

    /// Delivers through an input session like the GNOME portal: each `deliver` queues one input
    /// call that `take_input_calls` drains, and, as on GNOME, the bound window's app is unknown.
    #[must_use]
    pub fn portal(mut self) -> Self {
        self.portal_latency = Some(Duration::from_millis(1));
        self
    }

    /// Arms `probe` for the next paste.
    #[must_use]
    pub fn watching(self, probe: FakeProbe) -> Self {
        *self.probe.lock().unwrap_or_else(PoisonError::into_inner) = Some(probe);
        self
    }

    /// Arms a custom probe for the next paste.
    #[must_use]
    pub fn watching_boxed(self, probe: Box<dyn FieldProbe>) -> Self {
        *self
            .boxed_probe
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(probe);
        self
    }

    /// Highlights these pull requests when asked to link them; any other number is not offered.
    #[must_use]
    pub fn offering(mut self, numbers: &[u32]) -> Self {
        self.offered = numbers.to_vec();
        self
    }

    #[must_use]
    pub fn panicking(mut self, method: &'static str) -> Self {
        self.behavior.insert(method, Behavior::Panic);
        self
    }

    /// Every call so far, as `method` or `method:argument`, in order.
    #[must_use]
    pub fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .map(|calls| calls.clone())
            .unwrap_or_default()
    }

    #[expect(clippy::panic, reason = "the test asked this method to panic")]
    fn record(&self, method: &'static str, call: String) -> Result<(), HostError> {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(call);
        }
        match self.behavior.get(method) {
            Some(Behavior::Fail(error)) => Err(error.clone()),
            Some(Behavior::Panic) => panic!("the fake host was told to panic in {method}"),
            None => Ok(()),
        }
    }
}

impl Host for FakeHost {
    type Target = FakeWindow;

    fn overlay_takes_clicks(&self) -> bool {
        true
    }

    fn copies_only(&self) -> bool {
        self.clipboard_only
    }

    fn is_terminal(&self, _target: &FakeWindow) -> bool {
        self.terminal
    }

    fn learn_fields(&self, on: bool) -> Result<(), FieldLimit> {
        self.record("learn_fields", format!("learn_fields:{on}"))
            .map_err(|_| FieldLimit::Desktop("The fake host refused the field listener."))
    }

    fn watch_field(&self, _target: &FakeWindow) -> Result<Box<dyn FieldProbe>, FieldLimit> {
        self.record("watch_field", "watch_field".to_owned())
            .map_err(|_| FieldLimit::Desktop("The fake host refused the field probe."))?;
        if let Some(probe) = self
            .boxed_probe
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            return Ok(probe);
        }
        let probe = self
            .probe
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| FakeProbe::new(FakeFieldSource::default()));
        match probe.limit() {
            Some(limit) => Err(limit),
            None => Ok(Box::new(probe)),
        }
    }

    fn writing_target(&self, target: &FakeWindow) -> Result<WindowApp, AppMatchLimit> {
        if self.clipboard_only || self.portal_latency.is_some() {
            return Err(AppMatchLimit::Gnome);
        }
        Ok(WindowApp::new(target.0, ""))
    }

    fn recent_app(&self) -> Result<Option<WindowApp>, AppMatchLimit> {
        if self.clipboard_only {
            Err(AppMatchLimit::Gnome)
        } else {
            Ok(Some(WindowApp::new("the editor", "")))
        }
    }

    fn capture_target(&self) -> Result<FakeWindow, HostError> {
        self.record("capture_target", "capture_target".to_owned())?;
        Ok(FakeWindow("the editor"))
    }

    fn deliver(
        &self,
        target: &FakeWindow,
        text: &PasteText,
        enter: bool,
    ) -> Result<Delivered, HostError> {
        let result = self.record(
            "deliver",
            format!("deliver:{}:{:?}:enter={enter}", target.0, text.as_str()),
        );
        if let (Some(latency), true) = (self.portal_latency, result.is_ok()) {
            self.input_calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(InputCall {
                    name: "portal_keys",
                    outcome: "ok",
                    latency,
                });
        }
        result.map(|()| {
            if self.shell_copied {
                Delivered::CopiedFromShell(crate::host::ShellCheck {
                    class: "Shell_TrayWnd".to_owned(),
                })
            } else if self.clipboard_only {
                Delivered::OnClipboard
            } else {
                Delivered::InWindow
            }
        })
    }

    fn audio_target(&self) -> Result<Option<FakeWindow>, HostError> {
        self.record("audio_target", "audio_target".to_owned())?;
        Ok(Some(FakeWindow("T3 Code")))
    }

    fn copy_audio(
        &self,
        path: &Path,
        into: Option<&FakeWindow>,
    ) -> Result<AudioDelivery, HostError> {
        self.record("copy_audio", format!("audio:{}", path.display()))?;
        Ok(if into.is_some() {
            AudioDelivery::PasteRequested
        } else {
            AudioDelivery::Copied
        })
    }

    fn link_reference(
        &self,
        target: &FakeWindow,
        reference: Reference,
        _locked: &dyn Fn() -> bool,
    ) -> Result<Linking, HostError> {
        self.record(
            "link_reference",
            format!("link:{}:{}", target.0, reference.number),
        )?;
        Ok(if self.offered.contains(&reference.number) {
            Linking::Linked
        } else {
            Linking::NotOffered
        })
    }

    fn copy(&self, text: &str, _kind: CopyKind) -> Result<(), HostError> {
        self.record("copy", format!("copy:{text:?}"))
    }

    fn paste_keys(&self, on: bool) -> Result<(), HostError> {
        self.record("paste_keys", format!("paste_keys:{on}"))
    }

    fn list_keys(&self, on: bool) -> Result<(), HostError> {
        self.record("list_keys", format!("list_keys:{on}"))
    }

    fn paste_keys_switch(&self) -> PasteKeys {
        PasteKeys::NotOffered
    }

    fn release_keys(&self) -> Result<(), HostError> {
        self.record("release_keys", "release_keys".to_owned())
    }

    fn take_input_calls(&self) -> Vec<InputCall> {
        std::mem::take(
            &mut *self
                .input_calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    fn restore_clipboard(&self) -> Result<Restored, HostError> {
        self.record("restore_clipboard", "restore_clipboard".to_owned())
            .map(|()| Restored::Nothing)
    }

    fn focus_service(
        &self,
        _service: crate::control::Service,
        permit: &crate::control::Permit,
    ) -> crate::control::Focus {
        use crate::control::Focus;
        let result = permit
            .step("Restore", || {
                let _ = self.record("restore", "restore".into());
                if let Some(barrier) = &self.restore {
                    barrier.wait();
                    barrier.wait();
                }
            })
            .and_then(|()| {
                permit.step("Foreground change", || {
                    self.record("foreground", "foreground".into())
                })
            });
        match result {
            Err(stopped) => Focus::Stopped(stopped),
            Ok(Err(_)) => Focus::Unconfirmed,
            Ok(Ok(())) => Focus::Focused,
        }
    }

    fn focus_app(&self, app: &App) -> Result<FakeWindow, HostError> {
        self.record("focus_app", format!("focus_app:{}", app.classes.join(",")))?;
        Ok(FakeWindow("the app"))
    }

    fn open_url(&self, url: &WebUrl) -> Result<(), HostError> {
        self.record("open_url", format!("open_url:{}", url.as_str()))
    }

    fn open_folder(&self, path: &Path) -> Result<(), HostError> {
        self.record("open_folder", format!("open_folder:{}", path.display()))
    }
}
