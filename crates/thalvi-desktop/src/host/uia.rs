//! Scoped desktop automation. Element text is untrusted data and never authorizes an action.

use std::sync::Arc;

#[cfg(test)]
mod tests;
#[cfg(any(target_os = "windows", test))]
pub(super) mod worker;

#[cfg(target_os = "windows")]
pub use super::windows::uia::connect;

#[cfg(target_os = "linux")]
pub use super::linux::connect_uia as connect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unsupported,
    Timeout,
    Busy,
    Provider,
    Missing,
    Ambiguous,
    Limit,
    Disabled,
    AlreadySatisfied,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Result grids and standalone status controls of a search document.
    SearchResults(String),
    Window,
    Document,
    Container {
        role: Option<i32>,
        name: Option<String>,
        automation_id: Option<String>,
    },
}

impl Scope {
    /// Largest complete observation accepted for this scope.
    #[must_use]
    pub const fn max_count(&self) -> u16 {
        match self {
            // Spotify exposes several grids at once, with the song actions late in the tree.
            Self::SearchResults(_) => 2048,
            _ => 512,
        }
    }
}

/// Depth zero returns just the scope root. Count includes that root.
/// More than `count` elements, a count outside the scope limit, or depth over 32 returns [`Error::Limit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub scope: Scope,
    pub depth: u8,
    pub count: u16,
}

/// Identifies one binding within the client's active scope. Carries no authorization.
#[derive(Clone, Debug)]
pub struct Handle(pub(super) Arc<()>);

impl PartialEq for Handle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Handle {}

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
    /// Index of the parent in this observation, absent for scope roots.
    pub parent: Option<usize>,
    pub handle: Handle,
    pub role: i32,
    pub name: String,
    pub help: String,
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
    /// The caller confirms playback using the OS media session. Dispatch alone returns Unknown.
    MediaPlayback,
    WindowName(String),
    Name(Handle, String),
    Value(Handle, String),
    State(Handle, State, bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirmation {
    Event,
    Read,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Applied(Confirmation),
    NotApplied,
    /// The action may have taken effect. Never retry.
    Unknown,
    NotDispatched(Error),
    Cancelled,
}

/// An executor supplies its request's stop check, evaluated on the worker at dispatch.
pub type Stopped = Arc<dyn Fn() -> bool + Send + Sync>;

/// Blocking calls for the executor, off the engine and overlay threads.
/// Observe again after a timeout. Replacement workers never inherit old handles.
pub trait Client: Send {
    fn prepare(&mut self, window: isize) -> Result<(), Error>;
    fn observe(
        &mut self,
        window: isize,
        query: Query,
        stopped: Stopped,
    ) -> Result<Vec<Element>, Error>;
    fn act(&mut self, target: Handle, action: Action, effect: Effect, stopped: Stopped) -> Outcome;
}
