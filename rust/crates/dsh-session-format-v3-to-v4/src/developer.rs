//! Developer-role and tool-change admission. Port of `developer.ts`: `developer/message` events
//! carry a developer-role message with positive turn and step, a producer-owned source, and a
//! `headerSeq` exactly when they add tools; tool-addition and tool-removal blocks appear only in
//! developer messages; ordinary messages never use the developer role; and a tool declared in a
//! request header carries `deferLoading: true` when it carries the key at all.

use crate::json::Raw;
use crate::view::{Member, Message, Payload};
use crate::SessionFormatError;
use serde::Deserialize;

type Check = Result<(), SessionFormatError>;

fn fail(message: impl Into<String>) -> Check {
    Err(SessionFormatError::invalid(message))
}

#[derive(Deserialize)]
struct RequestHeader<'a> {
    #[serde(borrow, default)]
    tools: Raw<'a>,
}

#[derive(Deserialize)]
struct Tool<'a> {
    #[serde(rename = "deferLoading", borrow, default)]
    defer_loading: Raw<'a>,
}

fn is_tool_change(kind: Raw<'_>) -> Option<&'static str> {
    match kind.as_str().as_deref() {
        Some("tool-addition") => Some("tool-addition"),
        Some("tool-removal") => Some("tool-removal"),
        _ => None,
    }
}

fn assert_tool_change(block: &Member<'_>, developer: bool) -> Check {
    let Some(kind) = is_tool_change(block.get("type")) else { return Ok(()) };
    if !developer {
        return fail(format!("format v4 {kind} requires developer role"));
    }
    if block.get("toolName").as_str().is_none_or(|name| name.is_empty()) {
        return fail(format!("format v4 {kind} requires a nonempty toolName"));
    }
    if kind == "tool-addition" && block.get("tool").is_present() {
        return fail("format v4 tool-addition must omit inline tool definitions");
    }
    Ok(())
}

fn assert_content(blocks: &[Member<'_>], developer: bool) -> Check {
    blocks.iter().try_for_each(|block| assert_tool_change(block, developer))
}

fn assert_ordinary_message(message: &Message<'_>) -> Check {
    if !message.is_object() {
        return Ok(());
    }
    if message.get("role").is_str("developer") {
        return fail("format v4 developer/message and developer role must occur together");
    }
    assert_content(&message.content.members, false)
}

fn assert_developer_message(message: &Message<'_>) -> Check {
    assert_content(&message.content.members, true)?;
    let kind = message.get("source").field("kind");
    let kind = kind.as_str();
    let valid_source = kind.as_deref().is_some_and(|kind| !kind.is_empty() && kind != "plugin");
    if message.get("id").as_str().is_none_or(|id| id.is_empty()) || !message.content.is_array || !valid_source {
        return fail("format v4 developer message requires id, role, content, and a producer-owned source");
    }
    Ok(())
}

fn assert_developer_event(payload: &Payload<'_>) -> Check {
    let message = payload.message();
    if !message.is_object() || !message.get("role").is_str("developer") {
        return fail("format v4 developer/message requires turn, step, and a developer message");
    }
    for field in ["turn", "step"] {
        match payload.get(field).as_count() {
            None => return fail(format!("developer/message {field} must be a non-negative safe integer")),
            Some(0) => return fail(format!("developer/message {field} must be positive")),
            Some(_) => {}
        }
    }
    assert_developer_message(message)?;
    let header_seq = payload.get("headerSeq");
    if message.content.members.iter().any(|block| block.get("type").is_str("tool-addition")) {
        if header_seq.as_count().is_none() {
            return fail("developer/message headerSeq must be a non-negative safe integer");
        }
    } else if header_seq.is_present() {
        return fail("format v4 developer/message must omit headerSeq without tool additions");
    }
    Ok(())
}

fn assert_stream(payload: &Payload<'_>) -> Check {
    for chunk in &payload.chunks {
        if chunk.chunk_type.is_str("block-end") {
            assert_tool_change(&chunk.block, false)?;
        }
        if chunk.chunk_type.is_str("block-start") && is_tool_change(chunk.block_type).is_some() {
            return fail("format v4 tool-change blocks require developer role");
        }
    }
    Ok(())
}

fn assert_request_header(header: Raw<'_>) -> Check {
    let Some(header) = header.object::<RequestHeader<'_>>() else { return Ok(()) };
    for tool in header.tools.elements() {
        let Some(tool) = tool.object::<Tool<'_>>() else { continue };
        if tool.defer_loading.is_present() && tool.defer_loading.0.map(str::trim) != Some("true") {
            return fail("format v4 tool deferLoading must be true when present");
        }
    }
    Ok(())
}

/// Validate developer-role and tool-change admission for one event, per `assertV4DeveloperData`.
/// @param event_type - the envelope `type`.
/// @param data - the raw `data` JSON, or `None` when the row has no payload.
/// @returns the first violation.
pub fn assert_v4_developer_data(event_type: &str, data: Option<&str>) -> Check {
    assert_developer_payload(event_type, &Payload::new(event_type, Raw(data)))
}

/// [`assert_v4_developer_data`] over an already decoded payload.
pub(crate) fn assert_developer_payload(event_type: &str, payload: &Payload<'_>) -> Check {
    if payload.data.is_none() {
        if event_type == "developer/message" {
            return fail("format v4 developer/message data must be an object");
        }
        return Ok(());
    }
    match event_type {
        "developer/message" => assert_developer_event(payload)?,
        "user/message" | "system/message" | "assistant/message" | "tool/result" | "agent/inbox/spliced" | "session/title-llm-request" => {
            payload.messages.iter().try_for_each(assert_ordinary_message)?;
        }
        "compaction/summary" => {
            assert_content(&Member::list(payload.get("summary")), false)?;
            assert_content(&Member::list(payload.get("rawOutput")), false)?;
        }
        "request/header" => assert_request_header(payload.get("header"))?,
        _ => {}
    }
    if event_type == "assistant/message" || event_type == "assistant/attempt" {
        assert_stream(payload)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(event_type: &str, data: &str) -> Check {
        assert_v4_developer_data(event_type, Some(data))
    }

    const DEV: &str = r#"{"turn":1,"step":1,"headerSeq":3,"message":{"id":"m","role":"developer","source":{"kind":"tools"},"content":[{"type":"tool-addition","toolName":"ping"}]}}"#;

    #[test]
    fn accepts_a_tool_addition_developer_message() {
        assert_eq!(check("developer/message", DEV), Ok(()));
    }

    #[test]
    fn rejects_developer_message_violations() {
        for data in [
            DEV.replace(r#""toolName":"ping""#, r#""toolName":"""#),
            DEV.replace(r#""toolName":"ping""#, r#""toolName":"ping","tool":null"#),
            DEV.replace(r#""headerSeq":3,"#, ""),
            DEV.replace(r#""turn":1"#, r#""turn":0"#),
            DEV.replace(r#""kind":"tools""#, r#""kind":"plugin""#),
            DEV.replace(r#""role":"developer""#, r#""role":"user""#),
            DEV.replace(r#"{"type":"tool-addition","toolName":"ping"}"#, r#"{"type":"text","text":"x"}"#),
        ] {
            assert!(check("developer/message", &data).is_err(), "{data}");
        }
        assert!(assert_v4_developer_data("developer/message", None).is_err());
    }

    #[test]
    fn ordinary_messages_cannot_use_developer_role_or_tool_changes() {
        assert!(check("user/message", r#"{"role":"developer","content":[]}"#).is_err());
        assert!(
            check("assistant/message", r#"{"message":{"role":"assistant","content":[{"type":"tool-removal","toolName":"x"}]}}"#).is_err()
        );
        assert!(
            check("assistant/message", r#"{"message":{"role":"assistant","content":[{"type":"text","text":"tool-addition"}]}}"#).is_ok()
        );
        assert!(check(
            "assistant/attempt",
            r#"{"stream":[{"type":"chunk","time":1,"chunk":{"type":"block-start","index":0,"blockType":"tool-addition"}}]}"#
        )
        .is_err());
        assert!(check("agent/inbox/spliced", r#"{"inserted":[{"role":"developer"}]}"#).is_err());
        assert!(check("tool/result", r#"{"message":null}"#).is_ok());
    }

    #[test]
    fn request_header_tools_defer_loading_must_be_true_when_present() {
        assert!(check("request/header", r#"{"header":{"tools":[{"name":"a","deferLoading":true},{"name":"b"}]}}"#).is_ok());
        assert!(check("request/header", r#"{"header":{"tools":[{"name":"a","deferLoading":false}]}}"#).is_err());
        assert!(check("request/header", r#"{"header":{"tools":[{"name":"a","deferLoading":null}]}}"#).is_err());
    }
}
