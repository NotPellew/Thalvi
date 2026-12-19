//! Scoped desktop automation. Element text is untrusted data and never authorizes an action.

use super::InputCall;
use std::sync::Arc;

#[cfg(test)]
mod tests;
#[cfg(any(target_os = "windows", test))]
pub(super) mod worker;

#[cfg(target_os = "windows")]
pub use super::windows::uia::connect;

/// Neither Linux host offers UI Automation.
#[cfg(target_os = "linux")]
pub fn connect(_: impl Fn(InputCall) + Send + 'static) -> Result<Box<dyn Client>, Error> {
    Err(Error::Unsupported)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Unsupported,
    Timeout,
    Busy,
    Provider,
    Missing,
    Ambiguous,
    Limit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Window,
    Document,
    Container {
        role: Option<i32>,
        name: Option<String>,
        automation_id: Option<String>,
    },
}

/// Depth zero returns just the scope root. Count includes that root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub scope: Scope,
    pub depth: u8,
    pub count: u16,
}

/// Identifies one binding within the client's active scope. Carries no authorization.
#[derive(Clone, Debug)]
pub struct Handle(#[cfg(target_os = "windows")] pub(super) Arc<()>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pattern {
    Invoke,
    Value,
    ScrollItem,
    SelectionItem,
    Toggle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Enabled,
    Focused,
    Offscreen,
    Password,
    Selected,
    Toggled,
}

#[derive(Debug)]
pub struct Element {
    pub handle: Handle,
    pub role: i32,
    pub name: String,
    pub automation_id: String,
    pub value: Option<String>,
    pub states: Vec<State>,
    /// Left, top, right, bottom in physical screen pixels.
    pub bounds: [i32; 4],
    pub patterns: Vec<Pattern>,
}

pub enum Action {
    Invoke,
    SetValue(String),
    Focus,
    ScrollIntoView,
    Select,
    Toggle,
}

/// A postcondition on the observed window or any control in the same scope.
pub enum Effect {
    WindowName(String),
    Name(Handle, String),
    Value(Handle, String),
    State(Handle, State, bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Applied,
    NotApplied,
    /// The action may have taken effect. Never retry.
    Unknown,
    NotDispatched,
    Cancelled,
}

/// An executor supplies its request's stop check, evaluated on the worker at dispatch.
pub type Stopped = Arc<dyn Fn() -> bool + Send + Sync>;

/// Blocking calls for the executor, off the engine and overlay threads.
pub trait Client: Send {
    fn prepare(&mut self, window: isize) -> Result<(), Error>;
    fn observe(&mut self, window: isize, query: Query) -> Result<Vec<Element>, Error>;
    fn act(&mut self, target: Handle, action: Action, effect: Effect, stopped: Stopped) -> Outcome;
}
