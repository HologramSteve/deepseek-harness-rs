//! Native V4 row admission rules.
//!
//! Port of `packages/session/session-format-v3-to-v4`. Rules decode only the fields they inspect
//! from a row's raw `data` JSON; unread values are skipped without being materialized.
//!
//! Ported for current-generation reads: physical row admission (`codec.ts`, `developer.ts`,
//! `message-sources.ts`, `retired-syntax.ts`, `system-message.ts`, `tool-role.ts`,
//! `fork-result.ts`), and the generation-wide checks of `validation.ts` and `relationships.ts`
//! (inherited cut, message sources, delivery markers, catalog facts, lifecycle). Not ported: the
//! V3 → V4 migration (`migration.ts`, `sources.ts`, `content.ts`, `references.ts`,
//! `extension-identities.ts`).

pub mod admission;
pub mod developer;
pub mod relationships;
mod view;

pub use dsh_session::json;

pub use admission::{assert_v4_message_sources, assert_v4_row_admission, decode_seq_ranges, native_catalog_fact, RowFields};
pub use developer::assert_v4_developer_data;
pub use relationships::assert_released_v4_relationships;

/// A V4 format violation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFormatError {
    /// Diagnostic text.
    pub message: String,
    /// Whether the log uses syntax this reader refuses rather than a malformed value; the
    /// TypeScript counterpart is `SessionFormatUnsupportedMigrationError`.
    pub unsupported: bool,
}

impl SessionFormatError {
    /// A malformed value.
    /// @param message - diagnostic text.
    /// @returns the error.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self { message: message.into(), unsupported: false }
    }

    /// Retired or unknown syntax.
    /// @param message - diagnostic text.
    /// @returns the error.
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self { message: message.into(), unsupported: true }
    }
}

impl std::fmt::Display for SessionFormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SessionFormatError {}
