//! Projection units and their fold driver.
//!
//! Port of the fold contract of `@deepseek-ai/dsh-session-projection`: a unit owns a plain state
//! value, starts from [`ProjectionUnit::init`], and folds committed events in log order. A
//! transition that fails freezes the unit at the state of the prefix it accepted and marks it
//! failed, so one malformed payload does not fail the whole read.

use dsh_session::SessionEvent;
use std::fmt;

/// Failure of one projection transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionError {
    /// Key of the failing unit.
    pub key: &'static str,
    /// Log position of the rejected event.
    pub seq: u64,
    /// Description of the rejected payload.
    pub message: String,
}

impl fmt::Display for ProjectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "projection {} rejected event {}: {}", self.key, self.seq, self.message)
    }
}

impl std::error::Error for ProjectionError {}

/// One projection unit: a pure fold of committed events into a whole current value.
pub trait ProjectionUnit {
    /// Projection key, identical to the TypeScript unit key.
    const KEY: &'static str;
    /// Persisted state version, identical to the TypeScript unit's `stateVersion`.
    const STATE_VERSION: u32;
    /// Fold state.
    type State;

    /// Create the state before the first event.
    /// @returns the empty state.
    fn init() -> Self::State;

    /// Fold one committed event into the state.
    /// @param state - state of the preceding prefix; left unchanged when the transition fails.
    /// @param event - the next committed event.
    /// @returns an error description when the event payload cannot be interpreted.
    fn apply(state: &mut Self::State, event: &SessionEvent<'_>) -> Result<(), String>;

    /// Append the wire view of the state as JSON, matching the TypeScript unit's `wire.view`.
    /// @param state - the folded state.
    /// @param out - destination buffer.
    fn write_view(state: &Self::State, out: &mut String);
}

/// A unit's folded state together with its first transition failure.
pub struct Folded<U: ProjectionUnit> {
    /// State of the longest accepted prefix.
    pub state: U::State,
    /// The first rejected transition, after which the unit stopped folding.
    pub error: Option<ProjectionError>,
}

/// Incremental fold of one unit over events delivered in log order.
pub struct ProjectionFold<U: ProjectionUnit> {
    folded: Folded<U>,
}

impl<U: ProjectionUnit> Default for ProjectionFold<U> {
    fn default() -> Self {
        Self { folded: Folded { state: U::init(), error: None } }
    }
}

impl<U: ProjectionUnit> ProjectionFold<U> {
    /// Fold the next event unless an earlier transition failed.
    /// @param event - the next committed event.
    pub fn push(&mut self, event: &SessionEvent<'_>) {
        if self.folded.error.is_some() {
            return;
        }
        if let Err(message) = U::apply(&mut self.folded.state, event) {
            self.folded.error = Some(ProjectionError { key: U::KEY, seq: event.seq, message });
        }
    }

    /// Finish folding.
    /// @returns the folded state and its first failure.
    pub fn finish(self) -> Folded<U> {
        self.folded
    }
}

/// Fold one unit over a complete event sequence.
/// @param events - committed events in log order.
/// @returns the folded state and its first failure.
pub fn fold<'e, 'a: 'e, U: ProjectionUnit>(events: impl IntoIterator<Item = &'e SessionEvent<'a>>) -> Folded<U> {
    let mut fold = ProjectionFold::<U>::default();
    for event in events {
        fold.push(event);
    }
    fold.finish()
}
