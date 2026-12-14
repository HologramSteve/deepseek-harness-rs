//! Native V4 row admission rules.
//!
//! Port of `packages/session/session-format-v3-to-v4`. Rules decode only the fields they inspect
//! from a row's raw `data` JSON; unread values are skipped without being materialized.
//!
//! Ported: developer-role and tool-change admission (`developer.ts`), the generation-wide
//! lifecycle relationships (`relationships.ts`), and the inherited-cut and delivery-marker checks
//! of `validation.ts`. Not yet ported: message sources, retired syntax, system-message fields,
//! tool-role results, fork results, and subagent catalog facts.

pub mod developer;
pub mod json;
pub mod relationships;

pub use developer::assert_v4_developer_data;
pub use relationships::assert_released_v4_relationships;

/// A V4 format violation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFormatError(pub String);

impl std::fmt::Display for SessionFormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SessionFormatError {}
