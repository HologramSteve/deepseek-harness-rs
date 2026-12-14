//! The error every Session format rule reports. Port of `SessionFormatError` and
//! `SessionFormatUnsupportedMigrationError` in `packages/session/session-format/src/error.ts`.

/// A Session format violation.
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
