//! Developer-role and tool-change admission. Port of `developer.ts`: `developer/message` events
//! carry a developer-role message with positive turn and step, a producer-owned source, and a
//! `headerSeq` exactly when they add tools; tool-addition and tool-removal blocks appear only in
//! developer messages; ordinary messages never use the developer role; and a tool declared in a
//! request header carries `deferLoading: true` when it carries the key at all.

use crate::json::Raw;
use crate::SessionFormatError;
use serde::Deserialize;

type Check = Result<(), SessionFormatError>;

fn fail(message: impl Into<String>) -> Check {
    Err(SessionFormatError::invalid(message))
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(rename = "type", borrow, default)]
    block_type: Raw<'a>,
    #[serde(rename = "toolName", borrow, default)]
    tool_name: Raw<'a>,
    #[serde(borrow, default)]
    tool: Raw<'a>,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow, default)]
    id: Raw<'a>,
    #[serde(borrow, default)]
    role: Raw<'a>,
    #[serde(borrow, default)]
    content: Raw<'a>,
    #[serde(borrow, default)]
    source: Raw<'a>,
}

#[derive(Deserialize)]
struct Source<'a> {
    #[serde(borrow, default)]
    kind: Raw<'a>,
}

#[derive(Deserialize)]
struct Data<'a> {
    #[serde(borrow, default)]
    message: Raw<'a>,
    #[serde(borrow, default)]
    turn: Raw<'a>,
    #[serde(borrow, default)]
    step: Raw<'a>,
    #[serde(rename = "headerSeq", borrow, default)]
    header_seq: Raw<'a>,
    #[serde(borrow, default)]
    inserted: Raw<'a>,
    #[serde(borrow, default)]
    messages: Raw<'a>,
    #[serde(borrow, default)]
    summary: Raw<'a>,
    #[serde(rename = "rawOutput", borrow, default)]
    raw_output: Raw<'a>,
    #[serde(borrow, default)]
    stream: Raw<'a>,
    #[serde(borrow, default)]
    header: Raw<'a>,
}

#[derive(Deserialize)]
struct StreamEntry<'a> {
    #[serde(rename = "type", borrow, default)]
    entry_type: Raw<'a>,
    #[serde(borrow, default)]
    chunk: Raw<'a>,
}

#[derive(Deserialize)]
struct Chunk<'a> {
    #[serde(rename = "type", borrow, default)]
    chunk_type: Raw<'a>,
    #[serde(rename = "blockType", borrow, default)]
    block_type: Raw<'a>,
    #[serde(borrow, default)]
    block: Raw<'a>,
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

fn assert_tool_change(block: Raw<'_>, developer: bool) -> Check {
    let Some(view) = block.object::<Block<'_>>() else { return Ok(()) };
    let Some(kind) = is_tool_change(view.block_type) else { return Ok(()) };
    if !developer {
        return fail(format!("format v4 {kind} requires developer role"));
    }
    if view.tool_name.as_str().is_none_or(|name| name.is_empty()) {
        return fail(format!("format v4 {kind} requires a nonempty toolName"));
    }
    if kind == "tool-addition" && view.tool.is_present() {
        return fail("format v4 tool-addition must omit inline tool definitions");
    }
    Ok(())
}

fn assert_content(value: Raw<'_>, developer: bool) -> Check {
    value.elements().into_iter().try_for_each(|block| assert_tool_change(block, developer))
}

fn assert_ordinary_message(value: Raw<'_>) -> Check {
    let Some(message) = value.object::<Message<'_>>() else { return Ok(()) };
    if message.role.is_str("developer") {
        return fail("format v4 developer/message and developer role must occur together");
    }
    assert_content(message.content, false)
}

fn assert_developer_message(message: &Message<'_>) -> Check {
    assert_content(message.content, true)?;
    let source = message.source.object::<Source<'_>>();
    let kind = source.as_ref().and_then(|source| source.kind.as_str());
    let valid_source = kind.as_deref().is_some_and(|kind| !kind.is_empty() && kind != "plugin");
    if message.id.as_str().is_none_or(|id| id.is_empty()) || !message.content.is_array() || !valid_source {
        return fail("format v4 developer message requires id, role, content, and a producer-owned source");
    }
    Ok(())
}

fn assert_developer_event(data: &Data<'_>) -> Check {
    let message = data.message.object::<Message<'_>>().filter(|message| message.role.is_str("developer"));
    let Some(message) = message else {
        return fail("format v4 developer/message requires turn, step, and a developer message");
    };
    for (field, value) in [("turn", data.turn), ("step", data.step)] {
        match value.as_count() {
            None => return fail(format!("developer/message {field} must be a non-negative safe integer")),
            Some(0) => return fail(format!("developer/message {field} must be positive")),
            Some(_) => {}
        }
    }
    assert_developer_message(&message)?;
    let has_additions = message
        .content
        .elements()
        .into_iter()
        .any(|block| block.object::<Block<'_>>().is_some_and(|block| block.block_type.is_str("tool-addition")));
    if has_additions {
        if data.header_seq.as_count().is_none() {
            return fail("developer/message headerSeq must be a non-negative safe integer");
        }
    } else if data.header_seq.is_present() {
        return fail("format v4 developer/message must omit headerSeq without tool additions");
    }
    Ok(())
}

fn assert_stream(stream: Raw<'_>) -> Check {
    for entry in stream.elements() {
        let Some(entry) = entry.object::<StreamEntry<'_>>() else { continue };
        if !entry.entry_type.is_str("chunk") {
            continue;
        }
        let Some(chunk) = entry.chunk.object::<Chunk<'_>>() else { continue };
        if chunk.chunk_type.is_str("block-end") {
            assert_tool_change(chunk.block, false)?;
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
    let raw = Raw(data);
    let Some(data) = raw.object::<Data<'_>>() else {
        if event_type == "developer/message" {
            return fail("format v4 developer/message data must be an object");
        }
        return Ok(());
    };
    match event_type {
        "developer/message" => assert_developer_event(&data)?,
        "user/message" => assert_ordinary_message(raw)?,
        "system/message" | "assistant/message" | "tool/result" => assert_ordinary_message(data.message)?,
        "agent/inbox/spliced" => data.inserted.elements().into_iter().try_for_each(assert_ordinary_message)?,
        "session/title-llm-request" => data.messages.elements().into_iter().try_for_each(assert_ordinary_message)?,
        _ => {}
    }
    if event_type == "compaction/summary" {
        assert_content(data.summary, false)?;
        assert_content(data.raw_output, false)?;
    }
    if event_type == "assistant/message" || event_type == "assistant/attempt" {
        assert_stream(data.stream)?;
    }
    if event_type == "request/header" {
        assert_request_header(data.header)?;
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
        assert!(check("assistant/message", r#"{"message":{"role":"assistant","content":[{"type":"tool-removal","toolName":"x"}]}}"#).is_err());
        assert!(check("assistant/message", r#"{"message":{"role":"assistant","content":[{"type":"text","text":"tool-addition"}]}}"#).is_ok());
        assert!(check("assistant/attempt", r#"{"stream":[{"type":"chunk","time":1,"chunk":{"type":"block-start","index":0,"blockType":"tool-addition"}}]}"#).is_err());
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
