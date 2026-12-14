//! Per-event Session log checks. Port of the event checks of `checkSessionLog` in
//! `packages/core/session/src/validation.ts`: the event envelope, `validateSessionEventData`,
//! request-header configuration, Assistant settlement fields, and message shapes
//! (`assertMessageEventShape`), including system-section attribution.
//!
//! Header fields, dense seqs, and the inherited cut are checked by the persistence reader before
//! these checks run; [`check_session_events`] covers the remaining envelope rule that the reader
//! accepts, a `-0` seq.

use crate::json::{Js, Raw};
use crate::surface::{event_seq, validate_session_event_data};
use crate::SessionEvent;
use serde::Deserialize;

#[derive(Deserialize, Default)]
struct Payload<'a> {
    #[serde(borrow, default)]
    turn: Raw<'a>,
    #[serde(borrow, default)]
    step: Raw<'a>,
    #[serde(borrow, default)]
    stream: Raw<'a>,
    #[serde(borrow, default)]
    message: Raw<'a>,
    #[serde(borrow, default)]
    header: Raw<'a>,
    #[serde(borrow, default)]
    reason: Raw<'a>,
    #[serde(rename = "startsSeries", borrow, default)]
    starts_series: Raw<'a>,
}

#[derive(Deserialize, Default)]
struct Message<'a> {
    #[serde(borrow, default)]
    id: Raw<'a>,
    #[serde(borrow, default)]
    role: Raw<'a>,
    #[serde(borrow, default)]
    source: Raw<'a>,
    #[serde(borrow, default)]
    content: Raw<'a>,
    #[serde(rename = "toolCallId", borrow, default)]
    tool_call_id: Raw<'a>,
}

#[derive(Deserialize, Default)]
struct Source<'a> {
    #[serde(borrow, default)]
    kind: Raw<'a>,
    #[serde(borrow, default)]
    provider: Raw<'a>,
    #[serde(borrow, default)]
    model: Raw<'a>,
    #[serde(rename = "callId", borrow, default)]
    call_id: Raw<'a>,
    #[serde(borrow, default)]
    complete: Raw<'a>,
    #[serde(borrow, default)]
    reset: Raw<'a>,
    #[serde(borrow, default)]
    sections: Raw<'a>,
}

fn nonempty(value: Raw<'_>) -> bool {
    value.as_str().is_some_and(|text| !text.is_empty())
}

/// `hasProviderModel`: an object (arrays included, as `typeof`) with nonempty `provider` and `model` strings.
fn has_provider_model(value: Raw<'_>) -> bool {
    value.is_object() && nonempty(value.field("provider")) && nonempty(value.field("model"))
}

/// Check every event of a log in seq order.
/// @param events - the events, closers included.
/// @returns `Ok`, or the first violation.
pub fn check_session_events<'a>(events: impl IntoIterator<Item = SessionEvent<'a>>) -> Result<(), String> {
    for (index, event) in events.into_iter().enumerate() {
        check_session_event(&event, index)?;
    }
    Ok(())
}

/// `assertSessionEventEnvelope` for one event at its log position.
/// @param event - the event.
/// @param index - its position.
/// @returns `Ok`, or the violation.
pub fn check_session_event(event: &SessionEvent<'_>, index: usize) -> Result<(), String> {
    // `JSON.parse` keeps `-0`, which the envelope refuses; only seq 0 can carry it.
    if index == 0 && sonic_rs::get(event.row, ["seq"]).is_ok_and(|seq| seq.as_raw_str().trim_start().starts_with('-')) {
        return Err(format!("seed event at index {index} has an invalid event envelope"));
    }
    let event_type = event.event_type.as_ref();
    let data = Raw(event.data);
    validate_session_event_data(event_type, data, &format!("seed {event_type} at index {index}"))?;
    match event_type {
        "request/header" | "developer/message" | "system/message" | "user/message" | "assistant/attempt" | "assistant/message"
        | "tool/result" => assert_current_llm_shape(event_type, data, index),
        _ => Ok(()),
    }
}

fn assert_current_llm_shape(event_type: &str, data: Raw<'_>, index: usize) -> Result<(), String> {
    let payload: Payload<'_> = if data.is_object() {
        data.object().ok_or_else(|| format!("seed {event_type} at index {index} has malformed data"))?
    } else {
        Payload::default()
    };
    if event_type == "request/header" {
        assert_request_header(&payload, index)?;
    }
    if event_type == "assistant/attempt" {
        return assert_settlement(&payload, event_type, index);
    }
    if event_type == "request/header" {
        return Ok(());
    }
    let subject = format!("seed {event_type} at index {index}");
    let message = if event_type == "user/message" { data } else { payload.message };
    assert_message_event_shape(event_type, message, &subject)?;
    if event_type == "assistant/message" {
        assert_settlement(&payload, event_type, index)?;
    }
    Ok(())
}

fn assert_request_header(payload: &Payload<'_>, index: usize) -> Result<(), String> {
    let config = payload.header.field("config");
    if !has_provider_model(config) {
        return Err(format!("seed request/header at index {index} lacks provider/model"));
    }
    let effort = config.field("reasoningEffort");
    if effort.is_present() && !nonempty(effort) {
        return Err(format!("seed request/header at index {index} has an invalid reasoningEffort"));
    }
    let defaults = payload.header.field("adapterDefaults");
    if defaults.is_present() {
        let invalid = !defaults.is_object()
            || defaults.keys().iter().any(|key| key != "reasoningEffort" && key != "maxTokens")
            || defaults.keys().iter().any(|key| defaults.field(key).js() != Js::Bool(true))
            || (defaults.field("reasoningEffort").js() == Js::Bool(true) && !effort.is_present())
            || (defaults.field("maxTokens").js() == Js::Bool(true) && !config.field("maxTokens").is_present());
        if invalid {
            return Err(format!("seed request/header at index {index} has invalid adapterDefaults"));
        }
    }
    if !matches!(payload.reason.as_str().as_deref(), Some("initial" | "resume" | "change" | "series")) {
        return Err(format!("seed request/header at index {index} has an invalid reason"));
    }
    if payload.starts_series.is_present() && payload.starts_series.js() != Js::Bool(true) {
        return Err(format!("seed request/header at index {index} has an invalid startsSeries marker"));
    }
    Ok(())
}

fn assert_settlement(payload: &Payload<'_>, event_type: &str, index: usize) -> Result<(), String> {
    if event_seq(payload.turn).is_none() || event_seq(payload.step).is_none() || !payload.stream.is_array() {
        return Err(format!("seed {event_type} at index {index} has invalid settlement fields"));
    }
    Ok(())
}

/// `assertMessageEventShape` for one message-producing event.
/// @param event_type - the event type.
/// @param message - the carried message (`data` itself for `user/message`).
/// @param subject - diagnostic prefix.
/// @returns `Ok`, or the violation.
pub fn assert_message_event_shape(event_type: &str, message: Raw<'_>, subject: &str) -> Result<(), String> {
    let expected_role = match event_type {
        "system/message" => "system",
        "developer/message" => "developer",
        "user/message" => "user",
        "assistant/message" => "assistant",
        "tool/result" => "tool",
        _ => return Ok(()),
    };
    let view: Option<Message<'_>> = message.object();
    let Some(view) = view.filter(|view| nonempty(view.id)) else {
        return Err(format!("{subject} lacks an identified message"));
    };
    if !view.role.is_str(expected_role) {
        return Err(format!("{subject} message must have role \"{expected_role}\""));
    }
    let source: Option<Source<'_>> = view.source.object();
    let Some(source) = source.filter(|source| nonempty(source.kind)) else {
        return Err(format!("{subject} message has invalid source"));
    };
    if !view.content.is_array() {
        return Err(format!("{subject} message has invalid content"));
    }
    match event_type {
        "system/message" => {
            if !source.kind.is_str("system-prompt") {
                return Err(format!("{subject} message must have system-prompt source"));
            }
            assert_system_section_metadata(&source, view.content, subject)
        }
        "assistant/message" => {
            if !source.kind.is_str("model") || !(nonempty(source.provider) && nonempty(source.model)) {
                return Err(format!("{subject} message must have model source"));
            }
            Ok(())
        }
        "tool/result" => {
            if !source.kind.is_str("tool") || !nonempty(source.call_id) {
                return Err(format!("{subject} message must have tool source"));
            }
            if !view.tool_call_id.js().strict_eq(&source.call_id.js()) {
                return Err(format!("{subject} message has mismatched tool call ids"));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// `assertSystemSectionMetadata`: prompt markers and section attribution of a system message.
fn assert_system_section_metadata(source: &Source<'_>, content: Raw<'_>, subject: &str) -> Result<(), String> {
    for (marker, value) in [("complete", source.complete), ("reset", source.reset)] {
        if value.is_present() && value.js() != Js::Bool(true) {
            return Err(format!("{subject} has invalid {marker} system prompt marker"));
        }
    }
    if !source.sections.is_present() {
        if source.reset.is_present() {
            return Err(format!("{subject} requires system section attribution"));
        }
        return Ok(());
    }
    let invalid = || Err(format!("{subject} has invalid system section attribution"));
    let blocks = content.elements();
    let all_text =
        blocks.iter().all(|block| block.is_object() && block.field("type").is_str("text") && block.field("text").as_str().is_some());
    if !source.sections.is_array() || !content.is_array() || !all_text {
        return invalid();
    }
    let mut names: Vec<String> = Vec::new();
    let mut indices: Vec<u64> = Vec::new();
    for section in source.sections.elements() {
        let name = section.field("name").as_str().filter(|name| !name.is_empty() && section.is_object());
        let Some(name) = name else { return invalid() };
        let state = section.field("state");
        let active = state.is_str("active");
        if !active && !state.is_str("retired") {
            return invalid();
        }
        let order = section.field("order").js();
        if active && !matches!(order, Js::Number(order) if order.is_finite()) {
            return invalid();
        }
        let content_index = section.field("contentIndex");
        if !active && content_index.is_present() {
            return invalid();
        }
        let mut references: Vec<Raw<'_>> = if active { vec![content_index] } else { Vec::new() };
        let notices = section.field("noticeIndex");
        if notices.is_present() {
            if !notices.is_array() {
                return invalid();
            }
            references.extend(notices.elements());
        }
        if names.iter().any(|existing| *existing == name) {
            return invalid();
        }
        names.push(name.into_owned());
        for reference in references {
            // `Number.isSafeInteger` accepts `-0`, which then equals index 0.
            let index = match reference.js() {
                Js::Number(value) if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 && value >= 0.0 => value as u64,
                _ => return invalid(),
            };
            if index >= blocks.len() as u64 || indices.contains(&index) {
                return invalid();
            }
            indices.push(index);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(row: &'static str) -> Result<(), String> {
        check_session_event(&SessionEvent::from_row(row).unwrap(), 1)
    }

    const SYSTEM: &str = r#"{"type":"system/message","seq":1,"time":0,"surfaceOp":"append","data":{"turn":1,"step":1,"message":{"id":"m","role":"system","source":{"kind":"system-prompt","sections":[{"name":"a","state":"active","order":0,"contentIndex":0}]},"content":[{"type":"text","text":"x"}]}}}"#;

    #[test]
    fn system_sections_reference_unique_text_blocks() {
        assert!(check(SYSTEM).is_ok());
        let leaked: &'static str = Box::leak(
            SYSTEM.replace(r#"[{"type":"text","text":"x"}]"#, r#"[{"type":"text","text":"x"},{"type":"plugin:x"}]"#).into_boxed_str(),
        );
        assert!(check(leaked).unwrap_err().contains("invalid system section attribution"));
        let missing: &'static str = Box::leak(SYSTEM.replace(r#""contentIndex":0"#, r#""contentIndex":1"#).into_boxed_str());
        assert!(check(missing).is_err());
        let retired: &'static str =
            Box::leak(SYSTEM.replace(r#""state":"active","order":0,"contentIndex":0"#, r#""state":"retired""#).into_boxed_str());
        assert!(check(retired).is_ok());
    }

    #[test]
    fn messages_carry_identity_role_and_source() {
        assert!(check(r#"{"type":"user/message","seq":1,"time":0,"data":{"id":"u","role":"user","source":{"kind":"user"},"content":[]}}"#)
            .is_ok());
        assert!(check(r#"{"type":"user/message","seq":1,"time":0,"data":{"role":"user","source":{"kind":"user"},"content":[]}}"#).is_err());
        assert!(check(r#"{"type":"assistant/message","seq":1,"time":0,"data":{"turn":1,"step":1,"stream":[],"message":{"id":"a","role":"assistant","source":{"kind":"model","provider":"p"},"content":[]}}}"#).is_err());
        assert!(check(r#"{"type":"assistant/message","seq":1,"time":0,"data":{"turn":1,"step":1,"stream":[],"message":{"id":"a","role":"assistant","source":{"kind":"model","provider":"p","model":"m"},"content":[]}}}"#).is_ok());
        assert!(check(r#"{"type":"tool/result","seq":1,"time":0,"data":{"message":{"id":"t","role":"tool","toolCallId":"c","source":{"kind":"tool","callId":"d"},"content":[]}}}"#).is_err());
    }

    #[test]
    fn request_headers_carry_provider_model_and_reason() {
        let header = |extra: &str| {
            format!(
                r#"{{"type":"request/header","seq":1,"time":0,"data":{{"reason":"initial","header":{{"config":{{"provider":"p","model":"m"}}{extra}}}}}}}"#
            )
        };
        let ok: &'static str = Box::leak(header("").into_boxed_str());
        assert!(check(ok).is_ok());
        let defaults: &'static str = Box::leak(header(r#","adapterDefaults":{"maxTokens":true}"#).into_boxed_str());
        assert!(check(defaults).is_err());
        assert!(check(
            r#"{"type":"request/header","seq":1,"time":0,"data":{"reason":"later","header":{"config":{"provider":"p","model":"m"}}}}"#
        )
        .is_err());
    }

    #[test]
    fn negative_zero_seq_is_refused() {
        let event = SessionEvent::from_row(r#"{"type":"turn/start","seq":-0,"time":0,"data":{"turn":1}}"#).unwrap();
        assert!(check_session_event(&event, 0).is_err());
    }
}
