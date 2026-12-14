//! Native V4 row admission and per-event message checks. Port of `codec.ts`
//! (`assertV4RowAdmission`), `message-sources.ts`, `retired-syntax.ts`, `system-message.ts`,
//! `tool-role.ts`, `fork-result.ts`, and the catalog-fact checks of `facts.ts` and `validation.ts`.
//!
//! Row admission runs on every parsed physical row before tail recovery, so a violation fails the
//! read even inside a recoverable suffix. The message-source and catalog checks run on admitted
//! events of a complete artifact.

use crate::developer::assert_developer_payload;
use crate::json::{Js, Obj, Raw};
use crate::view::{Member, Message, Payload};
use crate::SessionFormatError;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use std::borrow::Cow;
use std::fmt;

type Check<T = ()> = Result<T, SessionFormatError>;

fn fail<T>(message: impl Into<String>) -> Check<T> {
    Err(SessionFormatError::invalid(message))
}

/// The envelope fields of one parsed physical row, each kept as raw JSON text. Later duplicate
/// keys replace earlier ones, as `JSON.parse` does.
#[derive(Debug, Default, Clone)]
pub struct RowFields<'a> {
    /// `type`.
    pub event_type: Raw<'a>,
    /// `seq`.
    pub seq: Raw<'a>,
    /// `time`.
    pub time: Raw<'a>,
    /// `data`.
    pub data: Raw<'a>,
    /// `ignorable`.
    pub ignorable: Raw<'a>,
    /// `sourceEventSeqs`, in its physical range encoding.
    pub source_event_seqs: Raw<'a>,
    /// `surfaceOp`.
    pub surface_op: Raw<'a>,
    /// The first key outside the released event fields, if any.
    pub unexpected: Option<String>,
}

impl<'de: 'a, 'a> Deserialize<'de> for RowFields<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RowVisitor<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for RowVisitor<'a> {
            type Value = RowFields<'a>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an event row object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<RowFields<'a>, A::Error> {
                let mut row = RowFields::default();
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    let value: Raw<'a> = map.next_value()?;
                    match key.as_ref() {
                        "type" => row.event_type = value,
                        "seq" => row.seq = value,
                        "time" => row.time = value,
                        "data" => row.data = value,
                        "ignorable" => row.ignorable = value,
                        "sourceEventSeqs" => row.source_event_seqs = value,
                        "surfaceOp" => row.surface_op = value,
                        other => {
                            if row.unexpected.is_none() {
                                row.unexpected = Some(other.to_owned());
                            }
                        }
                    }
                }
                Ok(row)
            }
        }
        deserializer.deserialize_map(RowVisitor(std::marker::PhantomData))
    }
}

impl<'a> RowFields<'a> {
    /// Parse one physical row.
    /// @param row - one JSONL record without its newline.
    /// @returns the fields, `Ok(None)` for valid JSON that is not an object, or the syntax error.
    pub fn parse(row: &'a str) -> Result<Option<Self>, sonic_rs::Error> {
        match crate::json::from_str::<RowFields<'a>>(row) {
            Ok(fields) => Ok(Some(fields)),
            Err(error) if error.is_syntax() || error.is_eof() => Err(error),
            // Valid JSON of another kind: `from_str::<IgnoredAny>` separates it from syntax errors.
            Err(error) => match sonic_rs::from_str::<serde::de::IgnoredAny>(row) {
                Ok(_) => Ok(None),
                Err(_) => Err(error),
            },
        }
    }

    /// The row type when it is a string.
    /// @returns the type, or `None` for an absent or non-string type.
    pub fn type_name(&self) -> Option<Cow<'a, str>> {
        self.event_type.as_str()
    }
}

/// `assertV4RowAdmission` with the installed vocabulary, which always includes `developer/message`.
/// @param row - the parsed physical row.
/// @returns `Ok` when the row may enter decoding, or the refusal.
pub fn assert_v4_row_admission(row: &RowFields<'_>) -> Check {
    let event_type = row.type_name();
    let event_type = event_type.as_deref().unwrap_or_default();
    let payload = Payload::new(event_type, row.data);
    assert_developer_payload(event_type, &payload)?;
    assert_source_row_admission(event_type, &payload)?;
    assert_retired_syntax(event_type, row, &payload)?;
    if event_type == "system/message" {
        assert_system_message_fields(&payload)?;
    }
    if event_type == "tool/result" {
        assert_tool_result_message(row, &payload)?;
        assert_fork_result(row, &payload)?;
    }
    Ok(())
}

fn producer_source(message: Raw<'_>) -> Check {
    source_kind(message.field("source"))
}

fn source_kind(source: Raw<'_>) -> Check {
    let kind = source.field("kind").as_str();
    match kind.as_deref() {
        Some(kind) if !kind.is_empty() && kind != "plugin" => Ok(()),
        _ => fail("format v4 message requires a producer-owned source kind"),
    }
}

/// `assertV4SourceRowAdmission`: refuse a retired plugin source in any interpreted message slot.
fn assert_source_row_admission(event_type: &str, payload: &Payload<'_>) -> Check {
    let interpreted = matches!(
        event_type,
        "user/message" | "system/message" | "assistant/message" | "tool/result" | "agent/inbox/spliced" | "session/title-llm-request"
    );
    if !interpreted {
        return Ok(());
    }
    for message in &payload.messages {
        let source = message.get("source");
        if source.field("kind").is_str("plugin") {
            source_kind(source)?;
        }
    }
    Ok(())
}

/// `assertV4MessageSources`: every declared durable message slot carries a producer-owned source.
/// @param event_type - the event type.
/// @param data - the event payload.
/// @returns `Ok`, or the error for a missing slot or source.
pub fn assert_v4_message_sources(event_type: &str, data: Raw<'_>) -> Check {
    if !data.is_object() {
        return Ok(());
    }
    match event_type {
        "user/message" => producer_source(data),
        "developer/message" | "system/message" | "assistant/message" | "tool/result" => {
            let message = data.field("message");
            if !message.is_object() {
                return fail(format!("{event_type} requires a message"));
            }
            producer_source(message)
        }
        "agent/inbox/spliced" | "session/title-llm-request" => {
            let messages = data.field(if event_type == "agent/inbox/spliced" { "inserted" } else { "messages" });
            if !messages.is_array() {
                return fail(format!("{event_type} requires message array"));
            }
            for message in messages.elements() {
                if !message.is_object() {
                    return fail(format!("{event_type} requires message objects"));
                }
                producer_source(message)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn is_tool_result_block(block: &Member<'_>) -> bool {
    block.get("type").is_str("tool-result")
}

fn retired_wrapper(event_type: &str, row: &RowFields<'_>) -> SessionFormatError {
    let seq = row.seq.0.unwrap_or("undefined");
    SessionFormatError::invalid(format!("format v4 {event_type} at seq {seq} content must not contain a released tool-result wrapper"))
}

/// `assertV4RetiredSyntax`: refuse retired event types, `header.system`, and tool-result wrappers
/// in interpreted content slots.
fn assert_retired_syntax(event_type: &str, row: &RowFields<'_>, payload: &Payload<'_>) -> Check {
    if matches!(event_type, "tool/code-dispatch-start" | "tool/code-dispatch") && row.ignorable.js() != Js::Bool(true) {
        return Err(SessionFormatError::unsupported(format!("format v4 rejects retired event type {event_type}")));
    }
    if event_type == "request/header" {
        let header = payload.get("header");
        if payload.data.is_none() || !header.is_object() {
            return fail("format v4 request/header requires data and header objects");
        }
        if header.field("system").is_present() {
            return fail("format v4 request/header rejects retired header.system");
        }
        return Ok(());
    }
    if payload.data.is_none() {
        return Ok(());
    }
    let wrapped = |blocks: &[Member<'_>]| blocks.iter().any(is_tool_result_block);
    let retired = match event_type {
        "user/message"
        | "developer/message"
        | "assistant/message"
        | "team/message/queued"
        | "agent/inbox/spliced"
        | "session/title-llm-request" => payload.messages.iter().any(|message| wrapped(&message.content.members)),
        "compaction/summary" => wrapped(&Member::list(payload.get("summary"))) || wrapped(&Member::list(payload.get("rawOutput"))),
        "tool/ptc-dispatch" => wrapped(&Member::list(payload.get("content"))),
        _ => false,
    };
    let streamed = payload.chunks.iter().any(|chunk| {
        (chunk.chunk_type.is_str("block-end") && is_tool_result_block(&chunk.block))
            || (chunk.chunk_type.is_str("block-start") && chunk.block_type.is_str("tool-result"))
    });
    if retired || streamed {
        return Err(retired_wrapper(event_type, row));
    }
    Ok(())
}

fn object<'a>(value: Raw<'a>, subject: &str) -> Check<Raw<'a>> {
    if value.is_object() {
        Ok(value)
    } else {
        fail(format!("format v4 {subject} requires an object"))
    }
}

fn string(value: Raw<'_>, subject: &str, nonempty: bool) -> Check {
    match value.as_str() {
        Some(text) if !nonempty || !text.is_empty() => Ok(()),
        _ => fail(format!("format v4 {subject} requires a string{}", if nonempty { " with content" } else { "" })),
    }
}

fn count(value: Raw<'_>, subject: &str) -> Check<u64> {
    value.as_count().map_or_else(|| fail(format!("{subject} must be a non-negative safe integer")), Ok)
}

fn positive(value: Raw<'_>, subject: &str) -> Check {
    if count(value, subject)? == 0 {
        return fail(format!("format v4 {subject} must be positive"));
    }
    Ok(())
}

fn assert_system_image(value: Raw<'_>) -> Check {
    let Some(attachment) = Obj::of(value) else { return fail("format v4 system image attachment requires an object") };
    string(attachment.get("attachmentId"), "system image attachmentId", true)?;
    let media_type = attachment.get("mediaType").as_str();
    if !matches!(media_type.as_deref(), Some("image/png" | "image/jpeg" | "image/webp" | "image/gif")) {
        return fail("format v4 system image requires a supported mediaType");
    }
    count(attachment.get("bytes"), "system image bytes")?;
    positive(attachment.get("width"), "system image width")?;
    positive(attachment.get("height"), "system image height")?;
    let name = attachment.get("name");
    if name.is_present() {
        string(name, "system image name", false)?;
    }
    let original = attachment.get("originalDimensions");
    if original.is_present() {
        let Some(original) = Obj::of(original) else { return fail("format v4 system image originalDimensions requires an object") };
        positive(original.get("width"), "system image original width")?;
        positive(original.get("height"), "system image original height")?;
    }
    Ok(())
}

/// `assertV4SystemMessageFields`: interpreted fields of a `system/message` row.
fn assert_system_message_fields(payload: &Payload<'_>) -> Check {
    object(payload.raw, "system/message data")?;
    positive(payload.get("turn"), "system/message turn")?;
    positive(payload.get("step"), "system/message step")?;
    let message = payload.message();
    if !message.is_object() {
        return fail("format v4 system message requires an object");
    }
    string(message.get("id"), "system message id", true)?;
    if !message.get("role").is_str("system") {
        return fail("format v4 system message requires system role");
    }
    if !message.content.is_array {
        return fail("format v4 system message requires content array");
    }
    for block in &message.content.members {
        if block.obj.is_none() {
            return fail("format v4 system content block requires an object");
        }
        let block_type = block.get("type");
        string(block_type, "system content type", true)?;
        match block_type.as_str().as_deref() {
            Some("text" | "reasoning") => string(block.get("text"), "system content text", false)?,
            Some("tool-call") => {
                string(block.get("id"), "system tool-call id", true)?;
                string(block.get("name"), "system tool-call name", true)?;
                string(block.get("arguments"), "system tool-call arguments", false)?;
            }
            Some("image") => assert_system_image(block.get("attachment"))?,
            Some("tool-result") => return fail("format v4 system content rejects retired tool-result wrappers"),
            // Content blocks are merge-extensible; only known block fields are interpreted.
            _ => {}
        }
    }
    Ok(())
}

/// `assertV4ToolResultMessage`: a `tool/result` row carries an exact first-class tool-role message.
fn assert_tool_result_message(row: &RowFields<'_>, payload: &Payload<'_>) -> Check {
    let subject = || format!("format v4 tool/result at seq {}", row.seq.0.unwrap_or("undefined"));
    if payload.data.is_none() {
        return fail(format!("{} data must be an object", subject()));
    }
    let message = payload.message();
    if !message.is_object() {
        return fail(format!("{} message must be an object", subject()));
    }
    if message.get("id").as_str().is_none_or(|id| id.is_empty()) {
        return fail(format!("{} requires a first-class message with a string id", subject()));
    }
    if !message.get("role").is_str("tool") {
        return fail(format!("{} requires a tool-role message", subject()));
    }
    let source = Obj::of(message.get("source")).unwrap_or_default();
    let tool_call_id = message.get("toolCallId").as_str();
    let matches_source = tool_call_id.as_deref().is_some_and(|id| !id.is_empty() && source.get("callId").as_str().as_deref() == Some(id));
    if !matches_source {
        return fail(format!("{} requires toolCallId matching its tool source", subject()));
    }
    if !source.get("kind").is_str("tool") {
        return fail(format!("{} requires a tool source", subject()));
    }
    if !message.content.is_array {
        return fail(format!("{} requires array content", subject()));
    }
    if message.content.members.iter().any(is_tool_result_block) {
        return fail(format!("{} content must not contain a released tool-result wrapper", subject()));
    }
    let is_error = message.get("isError").js();
    if !matches!(is_error, Js::Undefined | Js::Bool(_)) {
        return fail(format!("{} isError must be boolean when present", subject()));
    }
    if payload.get("error").is_present() && is_error != Js::Bool(true) {
        return fail(format!("{} carries error metadata for a non-error tool result", subject()));
    }
    Ok(())
}

/// `assertV4ForkResult`: a fork-generated not-started result keeps its identity and error text.
fn assert_fork_result(row: &RowFields<'_>, payload: &Payload<'_>) -> Check {
    let Some(error) = Obj::of(payload.get("error")) else { return Ok(()) };
    let message = payload.message();
    let id = message.get("id").as_str();
    let forked = error.get("code").is_str("TOOL_NOT_STARTED")
        && message.is_object()
        && id.as_deref().is_some_and(|id| id.starts_with("forked-tool-result-"));
    if payload.data.is_none() || !forked {
        return Ok(());
    }
    if fork_result_is_valid(row, &error, message, id.as_deref().unwrap_or_default()) {
        Ok(())
    } else {
        fail("invalid V4 not-started fork result")
    }
}

fn fork_result_is_valid(row: &RowFields<'_>, error: &Obj<'_>, message: &Message<'_>, id: &str) -> bool {
    let source = Obj::of(message.get("source")).unwrap_or_default();
    let Some(call_id) = source.get("callId").as_str() else { return false };
    let prefix = format!("forked-tool-result-{call_id}-");
    let Some(suffix) = id.strip_prefix(prefix.as_str()) else { return false };
    let canonical = suffix == "0" || (!suffix.is_empty() && !suffix.starts_with('0') && suffix.bytes().all(|byte| byte.is_ascii_digit()));
    let sequence = suffix.parse::<f64>().unwrap_or(f64::NAN);
    if !canonical || sequence > 9_007_199_254_740_991.0 {
        return false;
    }
    let operation = row.surface_op;
    let replacement = operation.field("op").is_str("replace");
    let seq = row.seq.js();
    let position_valid = if replacement { matches!(seq, Js::Number(seq) if sequence < seq) } else { seq.is_number(sequence) };
    let sources = row.source_event_seqs;
    let sources_valid = if replacement {
        let members = sources.elements();
        sources.is_array() && members.len() == 1 && members[0].js().is_number(sequence)
    } else {
        !sources.is_present() && operation.is_str("append")
    };
    let text = if message.content.is_array && message.content.members.len() == 1 { &message.content.members[0] } else { &Member::ABSENT };
    position_valid
        && error.get("name").is_str("ToolNotStartedError")
        && sources_valid
        && message.get("role").is_str("tool")
        && message.get("isError").js() == Js::Bool(true)
        && message.get("toolCallId").as_str().as_deref() == Some(call_id.as_ref())
        && source.get("kind").is_str("tool")
        && text.get("type").is_str("text")
        && text.get("text").as_str().is_some()
}

/// `decodeSeqRanges` of the released V2 codec; see [`dsh_session::decode_source_event_seqs`].
/// @param value - the physical array.
/// @param max_entries - the event's own seq.
/// @returns the logical seqs, or the error.
pub fn decode_seq_ranges(value: Raw<'_>, max_entries: u64) -> Check<Vec<u64>> {
    dsh_session::decode_source_event_seqs(value, max_entries).map_err(SessionFormatError::invalid)
}

/// The identity a `subagent/catalog` payload contributes to the uniqueness checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogIdentity {
    /// Child Session id.
    pub child_id: String,
    /// Child name; `None` when the payload carries no `name` or an object or array `name`. A
    /// historical payload's other non-string name is kept as `raw:` plus its JSON text.
    pub name: Option<String>,
}

fn is_catalog_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes[1..].iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

/// `nativeCatalogFact`: validate an own `subagent/catalog` payload, version 3 or historical.
/// @param value - the payload.
/// @returns the child identity, or the error for an unsupported fact.
pub fn native_catalog_fact(value: Raw<'_>) -> Check<CatalogIdentity> {
    const UNSUPPORTED: &str = "subagent/catalog requires a supported versioned catalog fact";
    let version = value.field("version").js();
    let mode = value.field("mode").as_str();
    let mode = mode.as_deref();
    let label = value.field("label");
    let label_valid = !label.is_present() || label.as_str().is_some();
    let Some(child_id) = value.field("childId").as_str() else { return fail(UNSUPPORTED) };
    if !value.is_object() {
        return fail(UNSUPPORTED);
    }
    if version.is_number(3.0) {
        let name = value.field("name").as_str();
        let valid = matches!(mode, Some("continuable" | "external"))
            && name.as_deref().is_some_and(|name| is_catalog_name(name) && name != "lead")
            && (mode != Some("continuable") || label.as_str().is_some())
            && label_valid;
        if !valid {
            return fail(UNSUPPORTED);
        }
        count(value.field("childCreatedAt"), "catalog child creation time")?;
        return Ok(CatalogIdentity { child_id: child_id.into_owned(), name: name.map(Cow::into_owned) });
    }
    let historical = [0.0, 1.0, 2.0].iter().any(|candidate| version.is_number(*candidate));
    let valid = historical
        && matches!(mode, Some("continuable" | "one-shot" | "external" | "unknown"))
        && version.is_number(2.0) == (mode == Some("external"))
        && !(version.is_number(0.0) && mode == Some("unknown"))
        && (mode != Some("continuable") || label.as_str().is_some())
        && label_valid;
    if !valid {
        return fail(UNSUPPORTED);
    }
    count(value.field("childCreatedAt"), "catalog child creation time")?;
    let name = value.field("name");
    // A `Set` compares other primitives by value and every object or array as distinct.
    let name = match name.js() {
        Js::String(name) => Some(name.into_owned()),
        Js::Undefined | Js::Object(_) | Js::Array(_) => None,
        _ => name.0.map(|raw| format!("raw:{raw}")),
    };
    Ok(CatalogIdentity { child_id: child_id.into_owned(), name })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admit(row: &str) -> Check {
        assert_v4_row_admission(&RowFields::parse(row).unwrap().unwrap())
    }

    #[test]
    fn row_fields_keep_raw_values_and_the_first_unexpected_key() {
        let row = RowFields::parse(r#"{"type":"a","seq":1,"extra":{"x":1},"time":2,"data":null,"other":0}"#).unwrap().unwrap();
        assert_eq!(row.type_name().as_deref(), Some("a"));
        assert_eq!(row.data.0, Some("null"));
        assert_eq!(row.unexpected.as_deref(), Some("extra"));
        assert!(RowFields::parse("[1]").unwrap().is_none());
        assert!(RowFields::parse("{").is_err());
    }

    #[test]
    fn plugin_sources_are_refused_in_rows_and_events() {
        assert!(admit(r#"{"type":"user/message","seq":0,"time":0,"data":{"source":{"kind":"plugin","plugin":"x"},"content":[]}}"#).is_err());
        assert!(admit(r#"{"type":"user/message","seq":0,"time":0,"data":{"source":{"kind":"user"},"content":[]}}"#).is_ok());
        assert!(assert_v4_message_sources("user/message", Raw(Some(r#"{"content":[]}"#))).is_err());
        assert!(assert_v4_message_sources("assistant/message", Raw(Some(r#"{"turn":1}"#))).is_err());
        assert!(assert_v4_message_sources("agent/inbox/spliced", Raw(Some(r#"{"inserted":[{"source":{"kind":"team"}}]}"#))).is_ok());
    }

    #[test]
    fn retired_syntax_is_refused() {
        let retired = admit(r#"{"type":"tool/code-dispatch","seq":0,"time":0,"data":{}}"#).unwrap_err();
        assert!(retired.unsupported);
        assert!(admit(r#"{"type":"tool/code-dispatch","seq":0,"time":0,"data":{},"ignorable":true}"#).is_ok());
        assert!(admit(r#"{"type":"request/header","seq":0,"time":0,"data":{"header":{"system":"x"}}}"#).is_err());
        assert!(admit(r#"{"type":"compaction/summary","seq":0,"time":0,"data":{"summary":[{"type":"tool-result"}]}}"#).is_err());
        let stream = r#"{"type":"assistant/attempt","seq":0,"time":0,"data":{"stream":[{"type":"chunk","time":0,"chunk":{"type":"block-start","index":0,"blockType":"tool-result"}}]}}"#;
        assert!(admit(stream).is_err());
    }

    #[test]
    fn system_messages_require_interpreted_fields() {
        let valid = r#"{"type":"system/message","seq":0,"time":0,"data":{"turn":1,"step":1,"message":{"id":"m","role":"system","source":{"kind":"system-prompt"},"content":[{"type":"text","text":"x"},{"type":"plugin:x"}]}}}"#;
        assert!(admit(valid).is_ok());
        assert!(admit(&valid.replace(r#""turn":1"#, r#""turn":0"#)).is_err());
        assert!(admit(&valid.replace(
            r#"{"type":"plugin:x"}"#,
            r#"{"type":"image","attachment":{"attachmentId":"a","mediaType":"image/bmp","bytes":1,"width":1,"height":1}}"#
        ))
        .is_err());
    }

    #[test]
    fn tool_results_are_first_class_and_fork_results_keep_identity() {
        let message = |extra: &str| {
            format!(
                r#"{{"type":"tool/result","seq":5,"time":0,"surfaceOp":"append","data":{{"message":{{"id":"forked-tool-result-c-5","role":"tool","source":{{"kind":"tool","callId":"c"}},"toolCallId":"c","isError":true,"content":[{{"type":"text","text":"t"}}]}}{extra}}}}}"#
            )
        };
        assert!(admit(&message("")).is_ok());
        let not_started = r#","error":{"code":"TOOL_NOT_STARTED","name":"ToolNotStartedError"}"#;
        assert!(admit(&message(not_started)).is_ok());
        assert!(admit(&message(not_started).replace("-c-5", "-c-4")).is_err());
        assert!(admit(&message("").replace(r#""toolCallId":"c""#, r#""toolCallId":"d""#)).is_err());
        assert!(admit(&message("").replace(r#","isError":true"#, "").replace("}]}}", r#"}]},"error":{}}"#)).is_err());
    }

    #[test]
    fn source_ranges_expand_and_stay_earlier() {
        assert_eq!(decode_seq_ranges(Raw(Some("[1,[3,5],7]")), 8).unwrap(), vec![1, 3, 4, 5, 7]);
        assert_eq!(decode_seq_ranges(Raw(Some("[4,2]")), 8).unwrap(), vec![4, 2]);
        assert!(decode_seq_ranges(Raw(Some("[[3,5],4]")), 8).is_err());
        assert!(decode_seq_ranges(Raw(Some("[[3,8]]")), 8).is_err());
        assert!(decode_seq_ranges(Raw(Some("[2,2]")), 8).is_err());
        assert!(decode_seq_ranges(Raw(Some("[[1,2,3]]")), 8).is_err());
    }

    #[test]
    fn catalog_facts_follow_their_version() {
        let v3 = Raw(Some(r#"{"version":3,"childId":"c","mode":"external","name":"scout","childCreatedAt":1}"#));
        assert_eq!(native_catalog_fact(v3).unwrap().name.as_deref(), Some("scout"));
        assert!(
            native_catalog_fact(Raw(Some(r#"{"version":3,"childId":"c","mode":"external","name":"lead","childCreatedAt":1}"#))).is_err()
        );
        assert!(native_catalog_fact(Raw(Some(r#"{"version":2,"childId":"c","mode":"external","childCreatedAt":1}"#))).is_ok());
        assert!(native_catalog_fact(Raw(Some(r#"{"version":1,"childId":"c","mode":"external","childCreatedAt":1}"#))).is_err());
        assert!(native_catalog_fact(Raw(Some(r#"{"version":0,"childId":"c","mode":"continuable","childCreatedAt":1}"#))).is_err());
    }
}
