//! Session event envelope, format version, and known event vocabulary.
//!
//! Port of the read-side types of `@deepseek-ai/dsh-session` (`packages/core/session`). A
//! [`SessionEvent`] borrows its fields from the decoded log text: the envelope (`type`, `seq`,
//! `time`, `ignorable`) is decoded once while scanning, and each consumer decodes only the
//! `data` fields it reads from the retained raw JSON. JSON decoding uses `sonic-rs`, a SIMD
//! parser that skips unread values without materializing them.

use serde::Deserialize;
use sonic_rs::LazyValue;
use std::borrow::Cow;

/// Current physical Session format generation written and read by this build.
pub const SESSION_FORMAT_VERSION: u32 = 4;

/// Every `SessionEventMap` member declared by the TypeScript implementation, sorted.
/// Mirrors the generated `KNOWN_SESSION_EVENT_TYPES` in `packages/core/session/src/known-event-types.ts`.
pub const KNOWN_SESSION_EVENT_TYPES: &[&str] = &[
    "action-cards/decision",
    "agent-preset/selected",
    "agent/inbox/spliced",
    "approval/asked",
    "approval/decided",
    "approval/policy",
    "assistant/attempt",
    "assistant/message",
    "command/done",
    "command/run",
    "compaction/end",
    "compaction/prune",
    "compaction/start",
    "compaction/summary",
    "deliverables/presented",
    "developer/message",
    "feedback/message-delete",
    "feedback/message-put",
    "feedback/record",
    "goal/change",
    "hook/invoked",
    "hook/result",
    "image/offload",
    "job/registered",
    "job/settled",
    "llm/retry",
    "llm/retry-started",
    "model/selection",
    "permission/preset",
    "plan/mode",
    "request/context",
    "request/header",
    "sandbox/mode",
    "schedule/change",
    "session-log-deepseek/delivery-accepted",
    "session/end-seed",
    "session/title",
    "session/title-llm-request",
    "step/end",
    "step/start",
    "subagent/catalog",
    "subagent/descriptor",
    "subagent/model-selection-policy",
    "system/message",
    "team/member",
    "team/message/delivered",
    "team/message/queued",
    "team/mode",
    "team/task",
    "todo/write",
    "tool-workflow/agent-end",
    "tool-workflow/agent-start",
    "tool-workflow/run-end",
    "tool-workflow/run-start",
    "tool/call",
    "tool/ptc-dispatch",
    "tool/ptc-dispatch-start",
    "tool/result",
    "turn/end",
    "turn/start",
    "user/message",
    "web/deepseek-search-llm-request",
    "working-directory/change",
    "workspace-root/change",
    "workspace/changes",
];

/// Whether this build interprets events of one type.
/// @param event_type - the envelope `type` value.
/// @returns `true` when the type is in [`KNOWN_SESSION_EVENT_TYPES`].
pub fn is_known_event_type(event_type: &str) -> bool {
    KNOWN_SESSION_EVENT_TYPES.binary_search(&event_type).is_ok()
}

/// Session origin recorded in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionOrigin {
    /// A delegated child Session.
    Subagent,
    /// A side conversation.
    Side,
    /// A rewound copy.
    Rewind,
}

impl SessionOrigin {
    /// Parse the header `origin` value.
    /// @param value - the JSON string value.
    /// @returns the origin, or `None` for an unsupported value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "subagent" => Some(Self::Subagent),
            "side" => Some(Self::Side),
            "rewind" => Some(Self::Rewind),
            _ => None,
        }
    }
}

/// Immutable Session metadata from the log header.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionHeader {
    /// Session format version; always [`SESSION_FORMAT_VERSION`] after a successful read.
    pub version: u32,
    /// Session id.
    pub id: String,
    /// Creation time in epoch milliseconds.
    pub created_at: u64,
    /// Absolute project directory, when recorded.
    pub cwd: Option<String>,
    /// Parent Session id for a seeded or delegated Session.
    pub parent_session: Option<String>,
    /// Whether the log starts with an inherited prefix.
    pub is_seeded: bool,
    /// Session origin, when recorded.
    pub origin: Option<SessionOrigin>,
    /// Delegation depth; zero for a top-level Session.
    pub delegation_depth: u64,
    /// Selected agent preset, when recorded.
    pub agent_preset: Option<String>,
}

/// Envelope fields of one physical event row, decoded without materializing `data`.
#[derive(Debug, Deserialize)]
pub struct SessionEventEnvelope<'a> {
    /// Event type.
    #[serde(rename = "type", borrow)]
    pub event_type: Cow<'a, str>,
    /// Dense zero-based log position.
    pub seq: f64,
    /// Append time in epoch milliseconds.
    pub time: f64,
    /// Event payload as raw JSON text; absent payloads read as `None`.
    #[serde(borrow, default)]
    pub data: Option<LazyValue<'a>>,
    /// Whether a reader that does not know `type` may skip the event.
    #[serde(default)]
    pub ignorable: Option<bool>,
}

/// One committed Session event, borrowed from the decoded log text.
#[derive(Debug, Clone)]
pub struct SessionEvent<'a> {
    /// Event type.
    pub event_type: Cow<'a, str>,
    /// Dense zero-based log position.
    pub seq: u64,
    /// Append time in epoch milliseconds.
    pub time: f64,
    /// Event payload as raw JSON text, validated when the log was scanned.
    pub data: Option<&'a str>,
    /// Whether a reader that does not know `type` may skip the event.
    pub ignorable: bool,
    /// The complete physical row, for readers of envelope fields beyond `type`, `seq`, `time`, and `data`.
    pub row: &'a str,
}

impl<'a> SessionEventEnvelope<'a> {
    /// Decode the envelope of one physical row.
    /// @param row - one JSONL record without its newline.
    /// @returns the envelope, or the decoding error for a non-object or mistyped envelope.
    pub fn parse(row: &'a str) -> Result<Self, sonic_rs::Error> {
        sonic_rs::from_str(row)
    }

    /// The payload's raw JSON text, borrowed from the row.
    /// @returns the payload text, or `None` when the row has no `data` field.
    pub fn data_text(&self) -> Option<&'a str> {
        self.data.as_ref().map(|data| match data.as_raw_cow() {
            Cow::Borrowed(text) => text,
            Cow::Owned(_) => unreachable!("a LazyValue decoded from a &str borrows its raw text"),
        })
    }

    /// Convert into an event at one log position.
    /// @param seq - the event's dense position.
    /// @param row - the physical row the envelope was decoded from.
    /// @returns the event.
    pub fn into_event(self, seq: u64, row: &'a str) -> SessionEvent<'a> {
        let data = self.data_text();
        SessionEvent { event_type: self.event_type, seq, time: self.time, data, ignorable: self.ignorable == Some(true), row }
    }
}

impl<'a> SessionEvent<'a> {
    /// Decode one physical row into an event at its recorded `seq`, without format validation.
    /// @param row - one JSONL record without its newline.
    /// @returns the event, or the decoding error.
    pub fn from_row(row: &'a str) -> Result<Self, sonic_rs::Error> {
        let envelope = SessionEventEnvelope::parse(row)?;
        let seq = envelope.seq as u64;
        Ok(envelope.into_event(seq, row))
    }

    /// Decode the payload into a consumer-owned view type.
    /// @returns the decoded payload, or the decoding error for a missing or mismatched payload.
    pub fn data_as<T: Deserialize<'a>>(&self) -> Result<T, sonic_rs::Error> {
        sonic_rs::from_str(self.data.unwrap_or("null"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_event_types_are_sorted_for_binary_search() {
        let mut sorted = KNOWN_SESSION_EVENT_TYPES.to_vec();
        sorted.sort_unstable();
        assert_eq!(sorted, KNOWN_SESSION_EVENT_TYPES);
        assert!(is_known_event_type("turn/start"));
        assert!(!is_known_event_type("future/event"));
    }
}
