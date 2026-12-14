//! In-memory V3 → V4 migration on open.
//!
//! Port of `decodeStreamingMigration` and `MigratingJsonlRows` in
//! `packages/session/session-persistence-jsonl/src/generation.ts` with the V3 catalog restore: the
//! V3 rows are decoded by the released V3 decoder, transformed by the V3 → V4 stage, and the
//! transformed artifact is validated by the native V4 scanner and relationships, which cover
//! `restoreReleasedV4Artifact`. Nothing is published; the source generation stays unchanged.

use crate::{read_plain, zstd_frames, ReadError, Recovery, SessionLog};
use dsh_session_format_v2_to_v3::{decode_v3_header, Recovery as V3Recovery, V3Decoder, V3Header};
use dsh_session_format_v3_to_v4::migration::V3ToV4Stage;
use dsh_session_format_v3_to_v4::SessionFormatError;
use serde_json::Value;

const MIGRATION_NAME: &str = "@deepseek-ai/dsh-session-format-v3-to-v4";

fn format_error(error: SessionFormatError) -> ReadError {
    if error.unsupported {
        ReadError::Unsupported(error.message)
    } else {
        ReadError::Corrupt(format!("SessionFormatError: {}", error.message))
    }
}

/// `throwUnsupportedRefusal`: a stage failure refuses the migration.
fn refusal(error: SessionFormatError) -> SessionFormatError {
    if error.unsupported {
        return error;
    }
    SessionFormatError::unsupported(format!("{MIGRATION_NAME} refuses this format v3 Session: {}", error.message))
}

/// `storedVersion` of the header line.
fn stored_version(header: &Value) -> Result<f64, ReadError> {
    let Some(header) = header.as_object() else {
        return Err(ReadError::Corrupt("corrupt session log: first line is not a JSON object".into()));
    };
    match header.get("version").and_then(Value::as_f64) {
        Some(version) if version.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&version) && !version.is_sign_negative() => {
            Ok(version)
        }
        _ => Err(ReadError::Corrupt("corrupt session log: header version is not a non-negative safe integer".into())),
    }
}

/// Row parsing with the migration's recovery: after the first unparsable row, a parsed `turn/end`
/// row fails the read and every other row is skipped without admission.
struct MigratingRows {
    decoder: V3Decoder,
    stage: V3ToV4Stage,
    events: Vec<Value>,
    row_index: usize,
    issue: Option<String>,
}

impl MigratingRows {
    fn new(header: &V3Header) -> Self {
        Self {
            decoder: V3Decoder::new(header, V3Recovery::Recoverable),
            stage: V3ToV4Stage::new(header),
            events: Vec::new(),
            row_index: 0,
            issue: None,
        }
    }

    /// Consume every newline-terminated row of `text`.
    /// @returns the length of the trailing record fragment.
    fn write(&mut self, text: &[u8]) -> Result<usize, ReadError> {
        let mut start = 0;
        for newline in memchr::memchr_iter(b'\n', text) {
            self.consume(&text[start..newline])?;
            start = newline + 1;
        }
        Ok(text.len() - start)
    }

    fn consume(&mut self, line: &[u8]) -> Result<(), ReadError> {
        self.row_index += 1;
        let row: Value = match serde_json::from_str(&String::from_utf8_lossy(line)) {
            Ok(row) => row,
            Err(_) => {
                self.issue.get_or_insert_with(|| format!("corrupt session log: row {} is not valid JSON", self.row_index));
                return Ok(());
            }
        };
        if let Some(issue) = &self.issue {
            if row.get("type").and_then(Value::as_str) == Some("turn/end") {
                return Err(ReadError::Corrupt(issue.clone()));
            }
            return Ok(());
        }
        let (stage, events) = (&mut self.stage, &mut self.events);
        self.decoder
            .decode_row(row, &mut |event| stage.transform_event(event, &mut |target| events.push(target)).map_err(refusal))
            .map_err(format_error)
    }

    fn finish(self, header: &V3Header) -> Result<String, ReadError> {
        self.decoder.finish().map_err(format_error)?;
        let cut = self.stage.finish().map_err(|error| format_error(refusal(error)))?;
        if !header.is_seeded && cut != 0 {
            return Err(ReadError::Corrupt(format!("SessionFormatError: {MIGRATION_NAME} changed its predeclared inherited cut")));
        }
        let mut physical = serde_json::Map::new();
        physical.insert("type".into(), Value::from("session"));
        for (key, field) in &header.fields {
            physical.insert(key.clone(), if key == "version" { Value::from(4) } else { field.clone() });
        }
        let mut text = Value::Object(physical).to_string();
        text.push('\n');
        for event in &self.events {
            text.push_str(&event.to_string());
            text.push('\n');
        }
        Ok(text)
    }
}

fn start(header_line: &[u8]) -> Result<(V3Header, MigratingRows), ReadError> {
    let text = String::from_utf8_lossy(header_line);
    let value: Value =
        serde_json::from_str(&text).map_err(|_| ReadError::Corrupt("corrupt session log: header line is not valid JSON".into()))?;
    let version = stored_version(&value)?;
    if version != 3.0 {
        return Err(ReadError::Corrupt(format!("resolved JSONL source filename identifies v3, but its header identifies v{version}")));
    }
    let header = decode_v3_header(&value).map_err(format_error)?;
    let rows = MigratingRows::new(&header);
    Ok((header, rows))
}

/// Migrate a V3 artifact to the logical V4 log it restores to.
/// @param bytes - the V3 artifact.
/// @param zstd - whether the artifact is Zstandard-framed.
/// @returns the transformed log, validated as V4.
pub fn read_v3(bytes: &[u8], zstd: bool) -> Result<SessionLog, ReadError> {
    let (header, rows) = if zstd {
        let scan = zstd_frames::scan_zstd_frames(bytes)?;
        let Some(first) = scan.frames.first() else {
            return Err(ReadError::Corrupt("empty or header-less Zstandard session log".into()));
        };
        let header_plain = zstd_frames::decode_frame(&bytes[first.start..first.end])?;
        if header_plain.is_empty() || memchr::memchr(b'\n', &header_plain) != Some(header_plain.len() - 1) {
            return Err(ReadError::Corrupt("corrupt Zstandard session log: first frame is not exactly one header line".into()));
        }
        let (header, mut rows) = start(&header_plain[..header_plain.len() - 1])?;
        let body_end = scan.frames.last().map_or(first.end, |frame| frame.end);
        let mut plain = Vec::new();
        if body_end > first.end {
            zstd_frames::decode_frames_into(&bytes[first.end..body_end], 0, &mut plain)?;
        }
        if rows.write(&plain)? != 0 {
            return Err(ReadError::Corrupt("corrupt Zstandard session log: complete frame contains a torn JSONL record".into()));
        }
        if let Some(torn_start) = scan.torn_start {
            rows.write(&zstd_frames::decode_torn_prefix(&bytes[torn_start..]))?;
        }
        (header, rows)
    } else {
        let header_end = memchr::memchr(b'\n', bytes).ok_or_else(|| ReadError::Corrupt("empty or header-less session log".into()))?;
        let (header, mut rows) = start(&bytes[..header_end])?;
        rows.write(&bytes[header_end + 1..])?;
        (header, rows)
    };
    let text = rows.finish(&header)?;
    read_plain(text.into_bytes(), Recovery::Strict).map_err(|error| match error {
        ReadError::Corrupt(detail) | ReadError::Unsupported(detail) => {
            ReadError::Unsupported(format!("Session migration from v3 to v4 refuses the transformed artifact: {detail}"))
        }
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = r#"{"type":"session","version":3,"id":"s","createdAt":1,"cwd":"/w","isSeeded":false,"delegationDepth":0}"#;

    fn plain(rows: &[&str]) -> Vec<u8> {
        let mut text = format!("{HEADER}\n");
        for row in rows {
            text.push_str(row);
            text.push('\n');
        }
        text.into_bytes()
    }

    const TURN: [&str; 2] = [
        r#"{"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}"#,
        r#"{"type":"turn/end","seq":1,"time":2,"data":{"turn":1,"reason":{"kind":"done"}}}"#,
    ];

    #[test]
    fn migrates_a_plain_v3_log_in_memory() {
        let log = read_v3(&plain(&TURN), false).unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log.header().version, 4);
    }

    #[test]
    fn migrates_zstd_frames_and_their_torn_tail() {
        let mut bytes = zstd::stream::encode_all(format!("{HEADER}\n").as_bytes(), 3).unwrap();
        bytes.extend(zstd::stream::encode_all(format!("{}\n", TURN[0]).as_bytes(), 3).unwrap());
        let torn = zstd::stream::encode_all(format!("{}\n", TURN[1]).as_bytes(), 3).unwrap();
        bytes.extend(&torn[..torn.len() - 2]);
        let log = read_v3(&bytes, true).unwrap();
        assert!(!log.is_empty());
    }

    #[test]
    fn a_turn_end_after_an_unparsable_row_fails() {
        assert!(matches!(read_v3(&plain(&["{not json", TURN[1]]), false), Err(ReadError::Corrupt(_))));
        assert_eq!(read_v3(&plain(&["{not json", TURN[0]]), false).unwrap().len(), 0);
    }

    #[test]
    fn stage_failures_refuse_the_migration() {
        let unknown = r#"{"type":"vendor/thing","seq":0,"time":1,"data":{}}"#;
        assert!(matches!(read_v3(&plain(&[unknown]), false), Err(ReadError::Unsupported(_))));
    }
}
