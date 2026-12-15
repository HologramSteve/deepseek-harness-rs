//! Restore validation of a complete released V3 artifact, as the historical V3 catalog runs it
//! for a child Session. Port of `restoreReleasedV3Artifact` in
//! `packages/session/session-format-v2-to-v3/src/validation.ts` and of
//! `restoreReleasedV2Artifact` in `packages/session/session-format-v1-to-v2/src/validation.ts`:
//! system-head ownership, then a private relationship view checked by the released V2 artifact
//! rules and the frozen relationships of `dsh-session-format-v0-to-v1`.

use crate::migration::is_repair_identity;
use crate::{assert_event_admission, assert_v3_event_known, v2_disposition};
use dsh_session_format::value::{count, fail, keys, record, refuse, safe_integer, strict_eq, string, Check, Object};
use dsh_session_format_v0_to_v1::relationships::{assert_released_artifact_relationships, Artifact, Extensions};
use serde_json::{json, Value};

const V2_SURFACE_TYPES: [&str; 3] = ["user/message", "assistant/message", "tool/result"];
const V3_SURFACE_TYPES: [&str; 4] = ["system/message", "user/message", "assistant/message", "tool/result"];
const SURFACE_OPTIONAL: [&str; 3] = ["ignorable", "sourceEventSeqs", "surfaceOp"];
const LOG_OPTIONAL: [&str; 1] = ["ignorable"];
const HEADER_REQUIRED: [&str; 5] = ["version", "id", "createdAt", "isSeeded", "delegationDepth"];
const HEADER_OPTIONAL: [&str; 4] = ["cwd", "parentSession", "origin", "agentPreset"];

/// `assertReleasedV2Header` over the logical header, whose `version` is replaced by 2.
fn assert_v2_header(header: &Object) -> Check {
    let label = "format v2 header";
    keys(header, &HEADER_REQUIRED, &HEADER_OPTIONAL, label)?;
    if string(header.get("id")).is_none() {
        return fail("format v2 header id must be a string");
    }
    count(header.get("createdAt"), "format v2 header createdAt")?;
    count(header.get("delegationDepth"), "format v2 header delegationDepth")?;
    if !header.get("isSeeded").is_some_and(Value::is_boolean) {
        return fail("format v2 header isSeeded must be boolean");
    }
    if header.get("cwd").is_some_and(|cwd| !cwd.as_str().is_some_and(|cwd| std::path::Path::new(cwd).is_absolute())) {
        return fail("format v2 header cwd must be absolute");
    }
    for key in ["parentSession", "agentPreset"] {
        if header.get(key).is_some_and(|value| !value.is_string()) {
            return fail(format!("format v2 header {key} must be a string"));
        }
    }
    if header.get("origin").is_some_and(|origin| origin != "subagent") {
        return fail("format v2 header origin must be \"subagent\"");
    }
    Ok(())
}

/// `restoreReleasedV3Artifact`: validate system ownership, protected-head operations, ordinary
/// relationships, and the inherited cut of a complete V3 artifact.
/// @param header - the logical V3 header; its `version` must be 3.
/// @param inherited_event_count - the artifact's inherited cut.
/// @param events - the dense logical V3 events, `sourceEventSeqs` decoded.
/// @param known_event_types - event types understood by the installed Session package.
/// @returns `Ok`, or the first violation.
pub fn restore_released_v3_artifact(header: &Object, inherited_event_count: u64, events: &[Value], known_event_types: &[&str]) -> Check {
    if header.get("version").and_then(Value::as_f64) != Some(3.0) {
        return fail("expected format v3 header");
    }
    let mut v2_header = header.clone();
    v2_header.insert("version".into(), Value::from(2));
    assert_v2_header(&v2_header)?;
    let mut step: Option<(Option<Value>, Option<Value>)> = None;
    let mut head: Option<u64> = None;
    let mut has_surface = false;
    let mut projected = Vec::with_capacity(events.len());
    for value in events {
        let Some(event) = value.as_object() else { return fail("format v3 event must be an object") };
        assert_event_admission(event)?;
        assert_v3_event_known(event, known_event_types)?;
        let event_type = string(event.get("type")).unwrap_or_default();
        let seq = event.get("seq").and_then(Value::as_u64).unwrap_or_default();
        match event_type {
            "step/start" => {
                let data = record(event.get("data"), event_type)?;
                step = Some((data.get("turn").cloned(), data.get("step").cloned()));
            }
            "step/end" | "turn/end" => step = None,
            _ => {}
        }
        let endpoint = |replace: &Object, key: &str| replace.get(key).and_then(Value::as_u64);
        if event_type == "system/message" {
            let data = record(event.get("data"), "system/message")?;
            let matches = step
                .as_ref()
                .is_some_and(|(turn, step)| strict_eq(turn.as_ref(), data.get("turn")) && strict_eq(step.as_ref(), data.get("step")));
            if !matches {
                return fail("system/message does not match an open step");
            }
            if has_surface && head.is_none() {
                return fail("system/message requires a protected first surface head");
            }
            let operation = event.get("surfaceOp");
            if operation == Some(&Value::from("append")) {
                if !has_surface {
                    head = Some(seq);
                }
            } else {
                let replace = record(operation, "system replacement")?;
                let (start, end) = (endpoint(replace, "startSeq"), endpoint(replace, "endSeq"));
                if head.is_some() && (start == head || end == head) {
                    if start != head || end != head {
                        return fail("system/message must replace exactly the current system head");
                    }
                    head = Some(seq);
                }
            }
        } else if V3_SURFACE_TYPES.contains(&event_type) && event.get("surfaceOp") != Some(&Value::from("append")) {
            let replace = record(event.get("surfaceOp"), "surface replacement")?;
            if head.is_some() && (endpoint(replace, "startSeq") == head || endpoint(replace, "endSeq") == head) {
                return fail("surface replacement cannot shadow the protected system head");
            }
        }
        if matches!(event_type, "compaction/prune" | "compaction/summary") {
            let data = record(event.get("data"), event_type)?;
            let shadows_head = data
                .get("shadowedSeqs")
                .and_then(Value::as_array)
                .is_some_and(|seqs| head.is_some_and(|head| seqs.iter().any(|seq| seq.as_u64() == Some(head))));
            if shadows_head {
                return fail("compaction cannot shadow the protected system head");
            }
        }
        if V3_SURFACE_TYPES.contains(&event_type) {
            has_surface = true;
        }
        let mut view = relationship_event(event, event_type, seq)?;
        if V3_SURFACE_TYPES.contains(&event_type) && event.get("surfaceOp") != Some(&Value::from("append")) {
            let replace = record(event.get("surfaceOp"), "surface replacement")?;
            let operation = json!({"op": "replace", "start": replace.get("startSeq"), "end": replace.get("endSeq")});
            view.insert("surfaceOp".into(), operation);
        }
        projected.push(Value::Object(view));
    }
    restore_released_v2_artifact(&v2_header, inherited_event_count, &projected, known_event_types, 3.0)
}

/// `relationshipEvent`: the private view the frozen relationship validator reads.
fn relationship_event(event: &Object, event_type: &str, seq: u64) -> Check<Object> {
    let mut view = event.clone();
    match event_type {
        "tool/ptc-dispatch-start" => {
            view.insert("type".into(), Value::from("tool/code-dispatch-start"));
            return Ok(view);
        }
        "tool/ptc-dispatch" => {
            view.insert("type".into(), Value::from("tool/code-dispatch"));
            return Ok(view);
        }
        "tool/code-dispatch-start" | "tool/code-dispatch" => {
            assert_event_admission(event)?;
            // Obsolete ignorable events do not participate in released PTC lifecycle validation.
            view.insert("type".into(), Value::from("v3/opaque-released-event"));
            return Ok(view);
        }
        "system/message" => {
            let message = record(record(event.get("data"), "system data")?.get("message"), "system message")?;
            let mut user = message.clone();
            user.insert("role".into(), Value::from("user"));
            view.insert("type".into(), Value::from("user/message"));
            view.insert("data".into(), Value::Object(user));
            return Ok(view);
        }
        "tool/result" => {}
        _ => return Ok(view),
    }
    let data = record(event.get("data"), "tool result")?;
    let Some(error) = data.get("error") else { return Ok(view) };
    if record(Some(error), "tool error")?.get("code") != Some(&Value::from("TOOL_NOT_STARTED")) {
        return Ok(view);
    }
    let message = record(data.get("message"), "tool message")?;
    let source = record(message.get("source"), "tool source")?;
    if !is_repair_identity(message.get("id"), source.get("callId")) {
        return Ok(view);
    }
    let call_id = string(source.get("callId")).unwrap_or_default();
    let mut message = message.clone();
    message.insert("id".into(), Value::from(format!("interrupted-tool-result-{call_id}-{seq}")));
    let mut data = data.clone();
    data.insert("message".into(), Value::Object(message));
    view.insert("data".into(), Value::Object(data));
    Ok(view)
}

/// `restoreReleasedV2Artifact` in `current` mode.
/// @param header - the logical header with `version` 2.
/// @param inherited_event_count - the inherited cut.
/// @param events - the dense logical events.
/// @param known_event_types - event types understood by the installed Session package.
/// @param relationship_version - the generation whose version-sensitive relationships are checked.
/// @returns `Ok`, or the first violation.
pub fn restore_released_v2_artifact(
    header: &Object,
    inherited_event_count: u64,
    events: &[Value],
    known_event_types: &[&str],
    relationship_version: f64,
) -> Check {
    assert_v2_header(header)?;
    if header.get("version").and_then(Value::as_f64) != Some(2.0) {
        return fail("expected format v2 header");
    }
    let is_seeded = header.get("isSeeded") == Some(&Value::Bool(true));
    let cut = inherited_event_count;
    if cut > events.len() as u64 {
        return fail("format v2 inherited event count exceeds its events");
    }
    if !is_seeded && cut != 0 {
        return fail("unseeded format v2 Session has inherited events");
    }
    let mut last_inherited_marker = None;
    for (index, value) in events.iter().enumerate() {
        let event = record(Some(value), format_args!("format v2 event {index}"))?;
        let Some(event_type) = string(event.get("type")) else { return fail(format!("format v2 event {index} type must be a string")) };
        let disposition = v2_disposition(event_type);
        let installed = known_event_types.contains(&event_type);
        let ignorable_unknown = disposition.is_none() && event.get("ignorable") == Some(&Value::Bool(true));
        if disposition.is_none() && !installed && !ignorable_unknown {
            return refuse(format!("format v2 contains unknown event type {} at seq {index}", Value::from(event_type)));
        }
        let surface = disposition.is_some() && V2_SURFACE_TYPES.contains(&event_type);
        let optional: &[&str] = if disposition.is_none() || surface { &SURFACE_OPTIONAL } else { &LOG_OPTIONAL };
        keys(event, &["type", "seq", "time", "data"], optional, format_args!("format v2 event {index}"))?;
        if event.get("seq").and_then(Value::as_f64) != Some(index as f64) {
            return fail(format!("format v2 event {index} is not dense"));
        }
        safe_integer(event.get("time"), format_args!("format v2 event {index} time"))?;
        if event.get("ignorable").is_some_and(|ignorable| ignorable != &Value::Bool(true)) {
            return fail(format!("format v2 event {index} ignorable must be true when present"));
        }
        if event_type == "session/end-seed" {
            let data = record(event.get("data"), format_args!("session/end-seed {index} data"))?;
            if data.get("inherited") == Some(&Value::Bool(true)) {
                last_inherited_marker = Some(index as u64);
            }
        }
    }
    if is_seeded && last_inherited_marker != Some(cut) {
        return fail("format v2 seeded header disagrees with its last inherited end-seed marker");
    }
    if !is_seeded && last_inherited_marker.is_some() {
        return fail("format v2 unseeded Session contains an inherited end-seed marker");
    }
    let artifact = Artifact {
        version: relationship_version,
        id: string(header.get("id")).unwrap_or_default(),
        has_parent: header.contains_key("parentSession"),
        inherited_event_count: cut,
        events,
    };
    let extensions = Extensions {
        step_events: &["assistant/attempt"],
        preserved_source_title_request_text: true,
        legacy_interrupted_turn_restart: false,
    };
    assert_released_artifact_relationships(artifact, extensions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> Object {
        json!({"version":3,"id":"s","createdAt":1,"cwd":"/w","isSeeded":false,"delegationDepth":0}).as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn a_system_message_needs_an_open_step() {
        let events = [
            json!({"type":"system/message","seq":0,"time":1,"surfaceOp":"append","data":{"turn":1,"step":1,"message":{"id":"m","role":"system","source":{"kind":"plugin","plugin":"p"},"content":[{"type":"text","text":"x"}]}}}),
        ];
        let error = restore_released_v3_artifact(&header(), 0, &events, &[]).unwrap_err();
        assert_eq!(error.message, "system/message does not match an open step");
    }

    #[test]
    fn restores_a_complete_turn() {
        let events = [
            json!({"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}),
            json!({"type":"turn/end","seq":1,"time":2,"data":{"turn":1,"reason":{"kind":"completed"}}}),
        ];
        restore_released_v3_artifact(&header(), 0, &events, &[]).unwrap();
        let unopened = [json!({"type":"turn/end","seq":0,"time":2,"data":{"turn":1,"reason":{"kind":"completed"}}})];
        assert!(restore_released_v3_artifact(&header(), 0, &unopened, &[]).is_err());
    }
}
