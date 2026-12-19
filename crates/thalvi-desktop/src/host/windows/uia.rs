//! Windows UI Automation client. COM objects and cached patterns never leave their worker.

#![expect(unsafe_code, reason = "platform: UI Automation is a COM interface")]

mod effect;
mod observe;
#[cfg(test)]
mod smoke;

use super::{Identity, Real, Win32, field};
use crate::host::InputCall;
use crate::host::uia::{
    Action, Client, Confirmation, Effect, Element, Error, Handle, Outcome, Query, Stopped,
    worker::Worker,
};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{IUIAutomation, IUIAutomationElement};

#[cfg(test)]
pub(super) static FIXTURE_DESKTOP: std::sync::Mutex<()> = std::sync::Mutex::new(());

const CALL: Duration = Duration::from_secs(2);

/// Start lazily. The sink receives elapsed times and outcome tags only.
pub fn connect(record: impl Fn(InputCall) + Send + 'static) -> Result<Box<dyn Client>, Error> {
    Ok(Box::new(Automation {
        worker: Worker::new(Session::open),
        record: Box::new(record),
    }))
}

struct Automation {
    worker: Worker<Session>,
    record: Box<dyn Fn(InputCall) + Send>,
}

impl Automation {
    fn report(&self, start: Instant, name: &'static str, outcome: &'static str) {
        (self.record)(InputCall {
            name,
            outcome,
            latency: start.elapsed(),
        });
    }
}

impl Client for Automation {
    fn prepare(&mut self, window: isize) -> Result<(), Error> {
        let start = Instant::now();
        let result = self.worker.call(CALL, move |session, _| {
            identity(window)?;
            // SAFETY: the HWND identifies a live external window and the worker owns the client.
            unsafe {
                let root = session.api.ElementFromHandle(HWND(window as *mut _))?;
                let _ = session.api.ControlViewWalker()?.GetFirstChildElement(&root);
            }
            Ok(())
        });
        self.report(
            start,
            "uia.prepare",
            if result.is_ok() { "ok" } else { "failed" },
        );
        result
    }

    fn observe(
        &mut self,
        window: isize,
        query: Query,
        stopped: Stopped,
    ) -> Result<Vec<Element>, Error> {
        let start = Instant::now();
        let result = self
            .worker
            .call(Duration::from_secs(5), move |session, until| {
                if stopped() {
                    return Err(Error::Disabled);
                }
                session.observe(window, &query, until)
            });
        self.report(
            start,
            "uia.observe",
            match &result {
                Ok(_) => "ok",
                Err(Error::Limit) => "limit",
                Err(Error::Timeout) => "timeout",
                Err(Error::Provider) => "provider",
                Err(Error::Missing) => "missing",
                Err(Error::Disabled) => "cancelled",
                Err(_) => "failed",
            },
        );
        result
    }

    fn act(&mut self, target: Handle, action: Action, effect: Effect, stopped: Stopped) -> Outcome {
        let start = Instant::now();
        let name = match action {
            Action::Invoke => "uia.invoke",
            Action::SetValue(_) => "uia.set_value",
            Action::Focus => "uia.focus",
            Action::ScrollIntoView => "uia.scroll_into_view",
            Action::Select => "uia.select",
            Action::Toggle => "uia.toggle",
        };
        let outcome = self.worker.act(CALL, move |session, until, claimed| {
            session.act(&target, &action, &effect, &*stopped, until, claimed)
        });
        self.report(
            start,
            name,
            match outcome {
                Outcome::Applied(Confirmation::Event) => "applied_event",
                Outcome::Applied(Confirmation::Read) => "applied_read",
                Outcome::Unknown => "unknown",
                Outcome::NotApplied => "not_applied",
                Outcome::Cancelled => "cancelled",
                Outcome::NotDispatched(_) => "not_dispatched",
            },
        );
        outcome
    }
}

impl From<windows::core::Error> for Error {
    fn from(_: windows::core::Error) -> Self {
        Self::Provider
    }
}

fn identity(window: isize) -> Result<Identity, Error> {
    let process = Real.process(window).ok_or(Error::Missing)?;
    if process.identity.pid == std::process::id()
        || !matches!((process.integrity,Real.own_integrity()),(Some(level),Some(own)) if level<=own)
    {
        return Err(Error::Unsupported);
    }
    Ok(process.identity)
}

struct Session {
    api: IUIAutomation,
    scope: Option<(isize, Identity, Query)>,
    nodes: Vec<Node>,
    // Drop the apartment last, after all interface pointers.
    _apartment: field::Apartment,
}

struct Node {
    parent: Option<usize>,
    raw: IUIAutomationElement,
    handle: Handle,
    fingerprint: (i32, String, String),
}

impl Session {
    fn open() -> Result<Self, Error> {
        let (api, apartment) = field::open_client().ok_or(Error::Provider)?;
        Ok(Self {
            api,
            scope: None,
            nodes: Vec::new(),
            _apartment: apartment,
        })
    }

    fn resolve(&self, handle: &Handle) -> Result<&Node, Error> {
        self.nodes
            .iter()
            .find(|node| handle == &node.handle)
            .ok_or(Error::Missing)
    }
}
