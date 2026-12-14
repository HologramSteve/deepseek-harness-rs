//! Session log surface replay. Port of `validateSessionLog`'s surface stage in
//! `packages/core/session-store/src/validation.ts` and `surface.ts`: every event passes the
//! surface transition in order — surface markers, developer tool additions against their request
//! header, plugin message projections, and positional replacements with their tool-result and
//! system-head rules.

use dsh_session::json::{deep_eq_values, Js, Raw};
use dsh_session::surface::{assert_source_event_references, validate_session_event_data, validate_surface_metadata, SurfaceOp};
use dsh_session::SessionEvent;
use std::collections::HashMap;

/// Event types whose model-visible effect requires a [`MessageProjection`]. Mirrors
/// `MESSAGE_PROJECTION_EVENT_TYPES` in `packages/core/session/src/known-event-types.ts`.
pub const MESSAGE_PROJECTION_EVENT_TYPES: [&str; 1] = ["image/offload"];

/// History immediately before a message-projection event.
pub struct ProjectionContext<'s, 'a> {
    /// Current surface seqs in model-visible order.
    pub nodes: &'s [u64],
    /// Events from seq 0, including later ones; entries at or beyond the candidate are not inputs.
    pub events: &'s [SessionEvent<'a>],
    /// Previously projected messages keyed by their original event seqs.
    pub messages: &'s HashMap<u64, sonic_rs::Value>,
}

/// `SessionMessageProjection`: a pure interpretation of one plugin-owned event that changes
/// existing message content.
pub trait MessageProjection {
    /// The interpreted event type.
    /// @returns the type.
    fn event_type(&self) -> &str;

    /// Validate the complete decision and return the changed messages.
    /// @param event - the candidate event.
    /// @param context - history preceding it.
    /// @returns the changed messages keyed by their original seqs, or the rejection.
    fn project(&self, event: &SessionEvent<'_>, context: &ProjectionContext<'_, '_>) -> Result<Vec<(u64, sonic_rs::Value)>, String>;
}

/// The message an event carries: `data` for `user/message`, `data.message` otherwise.
/// @param event - a message-producing event.
/// @returns the raw message.
pub fn event_message<'a>(event: &SessionEvent<'a>) -> Raw<'a> {
    let data = Raw(event.data);
    if event.event_type == "user/message" {
        data
    } else {
        data.field("message")
    }
}

/// `validateSessionLog`'s surface stage over events that passed the per-event checks.
/// @param events - the complete log from seq 0.
/// @param projections - message interpreters for plugin-owned events.
/// @returns `Ok`, or the first invalid transition as `invalid seed event at index <seq>: …`.
pub fn replay_surface(events: &[SessionEvent<'_>], projections: &[&dyn MessageProjection]) -> Result<(), String> {
    let mut nodes: Vec<u64> = Vec::new();
    let mut projected: HashMap<u64, sonic_rs::Value> = HashMap::new();
    for (index, event) in events.iter().enumerate() {
        plan_and_apply(event, events, &mut nodes, &mut projected, projections)
            .map_err(|error| format!("invalid seed event at index {index}: {error}"))?;
    }
    Ok(())
}

fn plan_and_apply(
    event: &SessionEvent<'_>,
    events: &[SessionEvent<'_>],
    nodes: &mut Vec<u64>,
    projected: &mut HashMap<u64, sonic_rs::Value>,
    projections: &[&dyn MessageProjection],
) -> Result<(), String> {
    let surface_op = validate_surface_metadata(event)?;
    assert_developer_header(event, events)?;
    let event_type = event.event_type.as_ref();
    if let Some(projection) = projections.iter().find(|projection| projection.event_type() == event_type) {
        let messages = projection.project(event, &ProjectionContext { nodes, events, messages: projected })?;
        projected.extend(messages);
        return Ok(());
    }
    if MESSAGE_PROJECTION_EVENT_TYPES.contains(&event_type) {
        return Err(format!(
            "session event \"{event_type}\" requires a message projection; load its owning plugin or supply its projection definition"
        ));
    }
    match surface_op {
        None => Ok(()),
        Some(SurfaceOp::Append) => {
            nodes.push(event.seq);
            Ok(())
        }
        Some(SurfaceOp::Replace { start, end }) => {
            let start_index = nodes
                .iter()
                .position(|seq| *seq == start)
                .ok_or_else(|| format!("surface replace: start seq {start} not found in surface"))?;
            let end_index =
                nodes.iter().position(|seq| *seq == end).ok_or_else(|| format!("surface replace: end seq {end} not found in surface"))?;
            if start_index > end_index {
                return Err(format!("surface replace: start seq {start} (index {start_index}) is after end seq {end} (index {end_index})"));
            }
            let shadowed = nodes[start_index..=end_index].to_vec();
            assert_source_event_references(event, &shadowed)?;
            assert_tool_result_rewrite(event, &shadowed, events)?;
            if start_index == 0
                && events.get(nodes[0] as usize).is_some_and(|head| head.event_type == "system/message")
                && (event_type != "system/message" || shadowed.len() != 1)
            {
                return Err(
                    "surface replace: node 0 holds the system prompt and may be rewritten only by a system/message over exactly that node"
                        .into(),
                );
            }
            nodes.splice(start_index..=end_index, [event.seq]);
            Ok(())
        }
    }
}

/// `assertDeveloperHeader`: tool additions resolve against their immutable request header.
fn assert_developer_header(event: &SessionEvent<'_>, events: &[SessionEvent<'_>]) -> Result<(), String> {
    if event.event_type != "developer/message" {
        return Ok(());
    }
    let data = Raw(event.data);
    validate_session_event_data("developer/message", data, &format!("developer/message at seq {}", event.seq))?;
    let header_seq = data.field("headerSeq");
    if !header_seq.is_present() {
        return Ok(());
    }
    let seq = header_seq.as_count().unwrap_or(u64::MAX);
    let header = events.get(seq as usize).filter(|header| seq < event.seq && header.event_type == "request/header");
    let Some(header) = header else {
        return Err("developer/message headerSeq must reference an earlier request/header".into());
    };
    let tools = Raw(header.data).field("header").field("tools").elements();
    for block in data.field("message").field("content").elements() {
        if !block.field("type").is_str("tool-addition") {
            continue;
        }
        let name = block.field("toolName").js();
        let definitions: Vec<Raw<'_>> = tools.iter().copied().filter(|tool| tool.field("name").js().strict_eq(&name)).collect();
        let name = block.field("toolName").as_str().unwrap_or_default();
        if definitions.len() != 1 {
            return Err(format!("developer/message tool-addition \"{name}\" must name exactly one tool in headerSeq {seq}"));
        }
        let definition = definitions[0];
        if definition.field("description").as_str().is_none() || !definition.field("parameters").is_object() {
            return Err(format!("developer/message tool-addition \"{name}\" requires a complete tool definition in headerSeq {seq}"));
        }
        let defer = definition.field("deferLoading");
        if defer.is_present() && defer.js() != Js::Bool(true) {
            return Err("developer/message referenced tool deferLoading must be true when present".into());
        }
    }
    Ok(())
}

/// The payload with `message.content` set to `null`, for content-only rewrite comparison.
fn without_message_content(data: Option<&str>) -> Option<sonic_rs::Value> {
    use sonic_rs::{JsonValueMutTrait, JsonValueTrait};
    let mut value: sonic_rs::Value = sonic_rs::from_str(data?).ok()?;
    let object = value.as_object_mut()?;
    let mut message = object.get(&"message").filter(|message| message.is_object()).cloned().unwrap_or_else(sonic_rs::Value::new_object);
    message.as_object_mut()?.insert("content", sonic_rs::Value::new_null());
    object.insert("message", message);
    Some(value)
}

/// `assertToolResultRewrite`: a tool-result replacement rewrites exactly one current result and
/// changes only its content.
fn assert_tool_result_rewrite(event: &SessionEvent<'_>, shadowed: &[u64], events: &[SessionEvent<'_>]) -> Result<(), String> {
    if event.event_type != "tool/result" {
        return Ok(());
    }
    if shadowed.len() != 1 {
        return Err("tool/result surface replacement must rewrite exactly one current node".into());
    }
    let original = events.get(shadowed[0] as usize).filter(|original| original.event_type == "tool/result");
    let Some(original) = original else {
        return Err("tool/result surface replacement must target a current tool/result".into());
    };
    match (without_message_content(original.data), without_message_content(event.data)) {
        (Some(left), Some(right)) if deep_eq_values(&left, &right) => Ok(()),
        _ => Err("tool/result surface replacement may change only content".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replay(rows: &[&'static str]) -> Result<(), String> {
        let events: Vec<SessionEvent<'static>> = rows.iter().map(|row| SessionEvent::from_row(row).unwrap()).collect();
        replay_surface(&events, &[])
    }

    const SYSTEM: &str = r#"{"type":"system/message","seq":0,"time":0,"surfaceOp":"append","data":{"message":{"content":[]}}}"#;
    const USER: &str = r#"{"type":"user/message","seq":1,"time":0,"surfaceOp":"append","data":{}}"#;

    #[test]
    fn replacements_respect_the_surface_and_the_system_head() {
        assert!(replay(&[SYSTEM, USER, r#"{"type":"user/message","seq":2,"time":0,"surfaceOp":{"op":"replace","startSeq":1,"endSeq":1},"sourceEventSeqs":[1],"data":{}}"#]).is_ok());
        let head = replay(&[
            SYSTEM,
            USER,
            r#"{"type":"user/message","seq":2,"time":0,"surfaceOp":{"op":"replace","startSeq":0,"endSeq":1},"sourceEventSeqs":[0,1],"data":{}}"#,
        ]);
        assert!(head.unwrap_err().contains("system prompt"));
        let gone = replay(&[
            SYSTEM,
            USER,
            r#"{"type":"user/message","seq":2,"time":0,"surfaceOp":{"op":"replace","startSeq":1,"endSeq":1},"sourceEventSeqs":[1],"data":{}}"#,
            r#"{"type":"user/message","seq":3,"time":0,"surfaceOp":{"op":"replace","startSeq":1,"endSeq":1},"sourceEventSeqs":[1],"data":{}}"#,
        ]);
        assert!(gone.unwrap_err().contains("start seq 1 not found"));
    }

    #[test]
    fn tool_result_rewrites_change_only_content() {
        let original = r#"{"type":"tool/result","seq":0,"time":0,"surfaceOp":"append","data":{"turn":1,"message":{"id":"t","content":[{"type":"text","text":"a"}]}}}"#;
        assert!(replay(&[original, r#"{"type":"tool/result","seq":1,"time":0,"surfaceOp":{"op":"replace","startSeq":0,"endSeq":0},"sourceEventSeqs":[0],"data":{"message":{"content":[],"id":"t"},"turn":1}}"#]).is_ok());
        assert!(replay(&[original, r#"{"type":"tool/result","seq":1,"time":0,"surfaceOp":{"op":"replace","startSeq":0,"endSeq":0},"sourceEventSeqs":[0],"data":{"message":{"content":[],"id":"u"},"turn":1}}"#]).is_err());
    }

    #[test]
    fn projection_events_require_their_interpreter() {
        assert!(replay(&[r#"{"type":"image/offload","seq":0,"time":0,"data":{"targets":[]}}"#])
            .unwrap_err()
            .contains("requires a message projection"));
    }
}
