//! Released V0 and V1 header and payload admission. Port of `assertReleasedSessionFormatHeader`
//! and `assertReleasedEventPayload` in `packages/session/session-format-v0-to-v1/src/validation.ts`.

use crate::dispositions::released_v0_disposition;
use crate::payload::{assert_released_payload_semantics, keys, record};
use dsh_session_format::value::{count, fail, is_lossless_json, refuse, string, Check, Object};
use serde_json::Value;

/// Released `subagent/descriptor` payload versions.
const SUBAGENT_DESCRIPTOR_VERSIONS: [f64; 3] = [1.0, 2.0, 3.0];

/// `assertReleasedSessionFormatHeader`: the logical header shared by released V0 and V1.
/// @param header - the logical header fields.
/// @param version - the exact expected generation, 0 or 1.
/// @returns `Ok`, or the first violation.
pub fn assert_released_header(header: &Object, version: u32) -> Check {
    let label = format!("format v{version} header");
    keys(
        header,
        &["version", "id", "createdAt", "isSeeded", "delegationDepth"],
        &["cwd", "parentSession", "origin", "agentPreset"],
        &label,
    )?;
    if header.get("version").and_then(Value::as_f64) != Some(f64::from(version)) {
        return fail(format!("expected format v{version} header"));
    }
    if string(header.get("id")).is_none() {
        return fail(format!("{label} id must be a string"));
    }
    count(header.get("createdAt"), &format!("{label} createdAt"))?;
    if !header.get("isSeeded").is_some_and(Value::is_boolean) {
        return fail(format!("{label} isSeeded must be a boolean"));
    }
    count(header.get("delegationDepth"), &format!("{label} delegationDepth"))?;
    for key in ["cwd", "parentSession", "agentPreset"] {
        if header.get(key).is_some_and(|field| !field.is_string()) {
            return fail(format!("{label} {key} must be a string"));
        }
    }
    if string(header.get("cwd")).is_some_and(|cwd| !std::path::Path::new(cwd).is_absolute()) {
        return fail(format!("{label} cwd must be absolute"));
    }
    if header.get("origin").is_some_and(|origin| origin != "subagent") {
        return fail(format!("{label} origin must be \"subagent\""));
    }
    Ok(())
}

/// `assertReleasedEventPayload`: exact payload members and nested rules of one known event.
/// @param event_type - the event type.
/// @param seq - the event seq, dense after decoding.
/// @param data - the event payload.
/// @param version - payload generation, 0 or 1.
/// @returns `Ok`, or the first violation.
pub fn assert_released_event_payload(event_type: &str, seq: u64, data: Option<&Value>, version: u32) -> Check {
    let Some(disposition) = released_v0_disposition(event_type) else {
        return refuse(format!(
            "format v0 contains unknown historical event type {} at seq {seq}; migration refuses unknown historical events even when ignorable",
            Value::from(event_type)
        ));
    };
    let payload = record(data, &format!("{event_type} {seq} data"))?;
    if event_type == "subagent/descriptor"
        && !payload.get("version").and_then(Value::as_f64).is_some_and(|known| SUBAGENT_DESCRIPTOR_VERSIONS.contains(&known))
    {
        let descriptor = count(payload.get("version"), &format!("{event_type} {seq} version"))?;
        if version == 0 {
            return refuse(format!("{event_type} {seq} uses unsupported descriptor version {descriptor}"));
        }
        return Ok(());
    }
    let mut optional = disposition.optional.to_vec();
    if version == 1 && event_type == "session-log-deepseek/delivery-accepted" {
        optional.push("sessionFormatVersion");
    }
    keys(payload, disposition.required, &optional, &format!("{event_type} {seq} data"))?;
    for key in disposition.opaque {
        if payload.get(*key).is_some_and(|member| !is_lossless_json(member)) {
            return fail(format!("{event_type} {seq} opaque {key} is not lossless JSON"));
        }
    }
    assert_released_payload_semantics(event_type, seq, data, version)
}
