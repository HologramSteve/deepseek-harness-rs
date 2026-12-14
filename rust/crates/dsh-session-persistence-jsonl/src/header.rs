//! Header record validation. Port of `parseHeaderRecord`, `isHeaderLine`, and the foreign-version
//! and retired-field refusals in `packages/session/session-persistence-jsonl/src/format.ts`.

use crate::ReadError;
use dsh_session::{SessionHeader, SessionOrigin, SESSION_FORMAT_VERSION};
use serde_json::{Map, Value};
use std::path::Path;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const REQUIRED_KEYS: [&str; 6] = ["type", "version", "id", "createdAt", "isSeeded", "delegationDepth"];
const OPTIONAL_KEYS: [&str; 4] = ["cwd", "parentSession", "origin", "agentPreset"];

/// A non-negative safe integer that is not `-0`, as the TypeScript header guard requires.
fn safe_count(value: &Value) -> Option<u64> {
    let number = value.as_number()?;
    if let Some(unsigned) = number.as_u64() {
        // serde_json decodes `-0` as a negative-zero float, so an integer here is never `-0`.
        return (unsigned as f64 <= MAX_SAFE_INTEGER).then_some(unsigned);
    }
    let float = number.as_f64()?;
    let valid = float.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&float) && !float.is_sign_negative();
    valid.then_some(float as u64)
}

fn optional_string(object: &Map<String, Value>, key: &str) -> Result<Option<String>, ()> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(()),
    }
}

fn corrupt_header() -> ReadError {
    ReadError::Corrupt("corrupt session log: first line is not a session header".into())
}

/// Validate one complete header record, including its trailing newline.
/// @param record - the first JSONL record of an artifact.
/// @returns the Session header, or the same error classification the TypeScript reader reports.
pub fn parse_header_record(record: &[u8]) -> Result<SessionHeader, ReadError> {
    if record.is_empty() || record.last() != Some(&b'\n') || memchr::memchr(b'\n', record) != Some(record.len() - 1) {
        return Err(ReadError::Corrupt("empty or header-less session log".into()));
    }
    let text = String::from_utf8_lossy(&record[..record.len() - 1]);
    let parsed: Value =
        serde_json::from_str(&text).map_err(|_| ReadError::Corrupt("corrupt session log: header line is not valid JSON".into()))?;
    let Value::Object(object) = parsed else {
        return Err(ReadError::Corrupt("corrupt session log: first line is not a JSON object".into()));
    };
    if let Some(version) = object.get("version").and_then(Value::as_f64) {
        if version != f64::from(SESSION_FORMAT_VERSION) {
            let id = match object.get("id") {
                Some(Value::String(id)) => id.clone(),
                Some(other) => other.to_string(),
                None => "undefined".into(),
            };
            return Err(ReadError::Unsupported(format!(
                "session {id} uses format version {version}, which this build cannot read; upgrade the harness"
            )));
        }
    }
    if object.contains_key("sandboxMode") || object.contains_key("approvalPolicy") {
        return Err(ReadError::Corrupt("session header uses retired policy baseline fields".into()));
    }
    if !REQUIRED_KEYS.iter().all(|key| object.contains_key(*key))
        || !object.keys().all(|key| REQUIRED_KEYS.contains(&key.as_str()) || OPTIONAL_KEYS.contains(&key.as_str()))
        || object.get("type") != Some(&Value::String("session".into()))
    {
        return Err(corrupt_header());
    }
    let id = match object.get("id") {
        Some(Value::String(id)) => id.clone(),
        _ => return Err(corrupt_header()),
    };
    let created_at = object.get("createdAt").and_then(safe_count).ok_or_else(corrupt_header)?;
    let delegation_depth = object.get("delegationDepth").and_then(safe_count).ok_or_else(corrupt_header)?;
    let is_seeded = object.get("isSeeded").and_then(Value::as_bool).ok_or_else(corrupt_header)?;
    let cwd = optional_string(&object, "cwd").map_err(|()| corrupt_header())?;
    if cwd.as_deref().is_some_and(|cwd| !Path::new(cwd).is_absolute()) {
        return Err(corrupt_header());
    }
    let parent_session = optional_string(&object, "parentSession").map_err(|()| corrupt_header())?;
    let agent_preset = optional_string(&object, "agentPreset").map_err(|()| corrupt_header())?;
    let origin = match object.get("origin") {
        None => None,
        Some(Value::String(origin)) => Some(SessionOrigin::parse(origin).ok_or_else(corrupt_header)?),
        Some(_) => return Err(corrupt_header()),
    };
    Ok(SessionHeader {
        version: SESSION_FORMAT_VERSION,
        id,
        created_at,
        cwd,
        parent_session,
        is_seeded,
        origin,
        delegation_depth,
        agent_preset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<SessionHeader, ReadError> {
        parse_header_record(format!("{text}\n").as_bytes())
    }

    #[test]
    fn accepts_a_current_header() {
        let header = parse(
            r#"{"type":"session","version":4,"id":"s","createdAt":1,"cwd":"/w","isSeeded":false,"delegationDepth":0,"origin":"side"}"#,
        )
        .unwrap();
        assert_eq!(header.id, "s");
        assert_eq!(header.cwd.as_deref(), Some("/w"));
        assert_eq!(header.origin, Some(SessionOrigin::Side));
    }

    #[test]
    fn refuses_foreign_versions_before_shape_checks() {
        assert!(matches!(parse(r#"{"version":5,"id":"s"}"#), Err(ReadError::Unsupported(_))));
    }

    #[test]
    fn rejects_malformed_headers() {
        for text in [
            r#"{"type":"session","version":4,"id":"s","createdAt":1,"isSeeded":false}"#,
            r#"{"type":"session","version":4,"id":"s","createdAt":1,"isSeeded":false,"delegationDepth":0,"extra":1}"#,
            r#"{"type":"session","version":4,"id":"s","createdAt":-0,"isSeeded":false,"delegationDepth":0}"#,
            r#"{"type":"session","version":4,"id":"s","createdAt":1.5,"isSeeded":false,"delegationDepth":0}"#,
            r#"{"type":"session","version":4,"id":"s","createdAt":1,"isSeeded":false,"delegationDepth":0,"cwd":"rel"}"#,
            r#"{"type":"session","version":4,"id":"s","createdAt":1,"isSeeded":false,"delegationDepth":0,"origin":"x"}"#,
            r#"{"type":"session","version":4,"id":"s","createdAt":1,"isSeeded":false,"delegationDepth":0,"sandboxMode":"x"}"#,
            "[]",
            "{",
        ] {
            assert!(matches!(parse(text), Err(ReadError::Corrupt(_))), "{text}");
        }
    }
}
