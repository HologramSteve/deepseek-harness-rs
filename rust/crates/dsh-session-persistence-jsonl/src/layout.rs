//! On-disk layout of the JSONL backend: path-segment encoding, project directory keys, and
//! canonical generation filenames. Port of the path helpers in
//! `packages/session/session-persistence-jsonl/src/format.ts` and
//! `packages/session/session-format/src/filename.ts`.

use std::path::{Path, PathBuf};

/// Physical encoding of JSONL Session artifacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonlCompression {
    /// Each append batch is one independent Zstandard frame.
    Zstd,
    /// Plain UTF-8 JSONL.
    None,
}

impl JsonlCompression {
    /// Filename suffix after `.jsonl`.
    /// @returns `.zstd` for Zstandard, empty for plaintext.
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Zstd => ".zstd",
            Self::None => "",
        }
    }

    /// The other physical encoding.
    /// @returns the encoding this one excludes from a root.
    pub fn opposite(self) -> Self {
        match self {
            Self::Zstd => Self::None,
            Self::None => Self::Zstd,
        }
    }
}

fn is_safe_unit(unit: u16) -> bool {
    matches!(unit, 0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A | 0x2E | 0x5F | 0x2D)
}

fn push_escape(out: &mut String, unit: u16) {
    out.push_str(&format!("~{unit:04X}"));
}

/// Encode a string as one safe path segment, injectively over UTF-16 code units: safe ASCII
/// units stay literal and every other unit, including `~`, becomes `~XXXX`.
/// @param raw - non-empty string to encode.
/// @returns the escaped segment, or `None` for an empty string.
pub fn encode_segment(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    if raw == "." {
        return Some("~002E".into());
    }
    if raw == ".." {
        return Some("~002E~002E".into());
    }
    let mut out = String::with_capacity(raw.len());
    for unit in raw.encode_utf16() {
        if is_safe_unit(unit) {
            out.push(unit as u8 as char);
        } else {
            push_escape(&mut out, unit);
        }
    }
    Some(out)
}

/// Build the readable directory key for a project path: separators collapse to one `-`, unsafe
/// units use the `~XXXX` escape, and the slug is bounded to 251 UTF-16 units inside `--…--`.
/// @param cwd - non-empty project directory.
/// @returns the project directory name, or `None` for an empty path.
pub fn project_key(cwd: &str) -> Option<String> {
    if cwd.is_empty() {
        return None;
    }
    let mut readable = String::with_capacity(cwd.len());
    let mut separator_run = false;
    for unit in cwd.encode_utf16() {
        if matches!(unit, 0x2F | 0x5C | 0x3A) {
            if !separator_run {
                readable.push('-');
            }
            separator_run = true;
        } else if is_safe_unit(unit) {
            readable.push(unit as u8 as char);
            separator_run = false;
        } else {
            push_escape(&mut readable, unit);
            separator_run = false;
        }
    }
    let trimmed = readable.trim_start_matches('-');
    let slug = if trimmed.is_empty() { "root" } else { trimmed };
    let bounded: String = slug.chars().take(251).collect();
    Some(format!("--{bounded}--"))
}

/// Directory of one Session beneath its project directory.
/// @param root - backend root.
/// @param cwd - project directory; `None` selects `_no-cwd`.
/// @param id - Session id.
/// @returns the Session directory, or `None` for an empty id or cwd.
pub fn session_dir(root: &Path, cwd: Option<&str>, id: &str) -> Option<PathBuf> {
    let project = match cwd {
        None => "_no-cwd".to_owned(),
        Some(cwd) => project_key(cwd)?,
    };
    Some(root.join(project).join(encode_segment(id)?))
}

/// Canonical filename of one immutable generation.
/// @param version - Session format version.
/// @param compression - physical encoding.
/// @returns `session.jsonl` for version zero or `session.vN.jsonl`, plus the encoding suffix.
pub fn generation_log_filename(version: u64, compression: JsonlCompression) -> String {
    let base = if version == 0 { "session.jsonl".to_owned() } else { format!("session.v{version}.jsonl") };
    format!("{base}{}", compression.suffix())
}

/// Parse a canonical generation filename for one encoding. Temporary, uppercase, leading-zero,
/// and `.v0` names are not canonical.
/// @param filename - one Session directory entry.
/// @param compression - physical encoding.
/// @returns the generation version, or `None` for a noncanonical name.
pub fn parse_generation_log_filename(filename: &str, compression: JsonlCompression) -> Option<u64> {
    let base = filename.strip_suffix(compression.suffix())?;
    if base == "session.jsonl" {
        return Some(0);
    }
    let digits = base.strip_prefix("session.v")?.strip_suffix(".jsonl")?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().filter(|version| *version < (1u64 << 53))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_segments_injectively() {
        assert_eq!(encode_segment("bench-session").unwrap(), "bench-session");
        assert_eq!(encode_segment("../a~b").unwrap(), "..~002Fa~007Eb");
        assert_eq!(encode_segment("..").unwrap(), "~002E~002E");
        assert_eq!(encode_segment("é😀").unwrap(), "~00E9~D83D~DE00");
        assert!(encode_segment("").is_none());
    }

    #[test]
    fn builds_project_keys() {
        assert_eq!(project_key("/bench").unwrap(), "--bench--");
        assert_eq!(project_key("C:\\Users\\me").unwrap(), "--C-Users-me--");
        assert_eq!(project_key("/").unwrap(), "--root--");
        assert_eq!(project_key("/a b//c").unwrap(), "--a~0020b-c--");
    }

    #[test]
    fn parses_only_canonical_generation_filenames() {
        let z = JsonlCompression::Zstd;
        assert_eq!(parse_generation_log_filename("session.jsonl.zstd", z), Some(0));
        assert_eq!(parse_generation_log_filename("session.v4.jsonl.zstd", z), Some(4));
        assert_eq!(parse_generation_log_filename("session.v04.jsonl.zstd", z), None);
        assert_eq!(parse_generation_log_filename("session.v0.jsonl.zstd", z), None);
        assert_eq!(parse_generation_log_filename("session.v4.jsonl", z), None);
        assert_eq!(parse_generation_log_filename("session.v4.jsonl", JsonlCompression::None), Some(4));
        assert_eq!(generation_log_filename(4, z), "session.v4.jsonl.zstd");
        assert_eq!(generation_log_filename(0, JsonlCompression::None), "session.jsonl");
    }
}
