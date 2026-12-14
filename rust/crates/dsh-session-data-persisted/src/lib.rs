//! Read-only Session data over JSONL persistence. Port of the read path of
//! `packages/session/session-data-persisted` (`openRead`): read the stored log, close an
//! interrupted final turn in memory, and validate the result with `checkSessionLog`'s per-event
//! checks and `validateSessionLog`'s surface replay.
//!
//! Closers are never written: a reader does not modify the stored log.

use dsh_session::repair::interrupted_turn_closers;
use dsh_session::validation::check_session_events;
use dsh_session::{SessionEvent, SessionHeader};
use dsh_session_persistence_jsonl::{JsonlReader, ReadError, SessionLog};
use dsh_session_store::{replay_surface, MessageProjection};
use std::fmt;

/// Why a read open failed.
#[derive(Debug)]
pub enum OpenError {
    /// Storage could not produce a valid stored log.
    Read(ReadError),
    /// The stored log, with its closers, fails Session validation (`SESSION_DATA_CORRUPT`).
    Corrupt(String),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenError::Read(error) => error.fmt(f),
            OpenError::Corrupt(message) => write!(f, "SESSION_DATA_CORRUPT: {message}"),
        }
    }
}

impl std::error::Error for OpenError {}

impl From<ReadError> for OpenError {
    fn from(error: ReadError) -> Self {
        OpenError::Read(error)
    }
}

/// A Session opened for reading: the stored events followed by in-memory closers.
pub struct ReadonlySessionData {
    log: SessionLog,
    closers: Vec<String>,
}

impl ReadonlySessionData {
    /// Wrap a stored log, close its interrupted final turn, and validate the result.
    /// @param log - the stored log.
    /// @param projections - message interpreters for plugin-owned events.
    /// @returns the data, or the error for a log that fails Session validation.
    pub fn new(log: SessionLog, projections: &[&dyn MessageProjection]) -> Result<Self, OpenError> {
        // `turn/start` resets every piece of closer state, so the scan starts at the last one.
        let last_turn = log.events().enumerate().filter(|(_, event)| event.event_type == "turn/start").last();
        let tail = log.events().skip(last_turn.map_or(log.len(), |(index, _)| index));
        let closers = interrupted_turn_closers(tail).map_err(OpenError::Corrupt)?;
        let data = Self { log, closers };
        check_session_events(data.events()).map_err(OpenError::Corrupt)?;
        let events: Vec<SessionEvent<'_>> = data.events().collect();
        replay_surface(&events, projections).map_err(OpenError::Corrupt)?;
        Ok(data)
    }

    /// The Session header.
    /// @returns the header.
    pub fn header(&self) -> &SessionHeader {
        self.log.header()
    }

    /// Events read from storage, excluding closers.
    /// @returns the persisted event count.
    pub fn persisted_event_count(&self) -> usize {
        self.log.len()
    }

    /// Number of events, closers included.
    /// @returns the next seq.
    pub fn len(&self) -> usize {
        self.log.len() + self.closers.len()
    }

    /// Whether the Session has no events.
    /// @returns `true` for a header-only Session.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Events in seq order, closers last.
    /// @returns an iterator of borrowed events.
    pub fn events(&self) -> impl Iterator<Item = SessionEvent<'_>> + '_ {
        let closers = self.closers.iter().map(|row| SessionEvent::from_row(row).expect("closer rows are built as valid envelopes"));
        self.log.events().chain(closers)
    }
}

/// `openRead`: open a stored Session for reading.
/// @param reader - the JSONL backend.
/// @param id - Session id.
/// @param projections - message interpreters for plugin-owned events.
/// @returns the data, or the storage or validation error.
pub fn open_read(reader: &JsonlReader, id: &str, projections: &[&dyn MessageProjection]) -> Result<ReadonlySessionData, OpenError> {
    ReadonlySessionData::new(reader.open(id)?, projections)
}
