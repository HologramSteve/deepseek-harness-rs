//! Native V4 row admission and per-event message checks. Port of `codec.ts`
//! (`assertV4RowAdmission`), `message-sources.ts`, `retired-syntax.ts`, `system-message.ts`,
//! `tool-role.ts`, `fork-result.ts`, and the catalog-fact checks of `facts.ts` and `validation.ts`.
//!
//! Row admission runs on every parsed physical row before tail recovery, so a violation fails the
//! read even inside a recoverable suffix. The message-source and catalog checks run on admitted
//! events of a complete artifact.

use crate::developer::assert_v4_developer_data;
use crate::json::{Js, Raw};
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
        match sonic_rs::from_str::<RowFields<'a>>(row) {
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
    assert_v4_developer_data(event_type, row.data.0)?;
    assert_source_row_admission(event_type, row.data)?;
    assert_retired_syntax(event_type, row)?;
    assert_system_message_fields(event_type, row.data)?;
    if event_type == "tool/result" {
        assert_tool_result_message(row)?;
        assert_fork_result(row)?;
    }
    Ok(())
}

fn producer_source(message: Raw<'_>) -> Check {
    let kind = message.field("source").field("kind").as_str();
    match kind.as_deref() {
        Some(kind) if !kind.is_empty() && kind != "plugin" => Ok(()),
        _ => fail("format v4 message requires a producer-owned source kind"),
    }
}

/// `assertV4SourceRowAdmission`: refuse a retired plugin source in any interpreted message slot.
fn assert_source_row_admission(event_type: &str, data: Raw<'_>) -> Check {
    if !data.is_object() {
        return Ok(());
    }
    let messages = match event_type {
        "user/message" => vec![data],
        "system/message" | "assistant/message" | "tool/result" => vec![data.field("message")],
        "agent/inbox/spliced" => data.field("inserted").elements(),
        "session/title-llm-request" => data.field("messages").elements(),
        _ => Vec::new(),
    };
    for message in messages {
        if message.field("source").field("kind").is_str("plugin") {
            producer_source(message)?;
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

fn is_tool_result_block(block: Raw<'_>) -> bool {
    block.field("type").is_str("tool-result")
}

fn assert_retired_content(content: Raw<'_>, subject: &str) -> Check {
    if content.elements().into_iter().any(is_tool_result_block) {
        return fail(format!("{subject} must not contain a released tool-result wrapper"));
    }
    Ok(())
}

/// `assertV4RetiredSyntax`: refuse retired event types, `header.system`, and tool-result wrappers
/// in interpreted content slots.
fn assert_retired_syntax(event_type: &str, row: &RowFields<'_>) -> Check {
    if matches!(event_type, "tool/code-dispatch-start" | "tool/code-dispatch") && row.ignorable.js() != Js::Bool(true) {
        return Err(SessionFormatError::unsupported(format!("format v4 rejects retired event type {event_type}")));
    }
    let data = row.data;
    if event_type == "request/header" {
        let header = data.field("header");
        if !data.is_object() || !header.is_object() {
            return fail("format v4 request/header requires data and header objects");
        }
        if header.field("system").is_present() {
            return fail("format v4 request/header rejects retired header.system");
        }
        return Ok(());
    }
    if !data.is_object() {
        return Ok(());
    }
    let subject = format!("format v4 {event_type} at seq {} content", row.seq.0.unwrap_or("undefined"));
    match event_type {
        "user/message" => assert_retired_content(data.field("content"), &subject)?,
        "developer/message" | "assistant/message" | "team/message/queued" => {
            assert_retired_content(data.field("message").field("content"), &subject)?;
        }
        "agent/inbox/spliced" | "session/title-llm-request" => {
            let key = if event_type == "agent/inbox/spliced" { "inserted" } else { "messages" };
            for message in data.field(key).elements() {
                assert_retired_content(message.field("content"), &subject)?;
            }
        }
        "compaction/summary" => {
            assert_retired_content(data.field("summary"), &subject)?;
            assert_retired_content(data.field("rawOutput"), &subject)?;
        }
        "tool/ptc-dispatch" => assert_retired_content(data.field("content"), &subject)?,
        _ => {}
    }
    if matches!(event_type, "assistant/message" | "assistant/attempt") {
        for entry in data.field("stream").elements() {
            if !entry.field("type").is_str("chunk") {
                continue;
            }
            let chunk = entry.field("chunk");
            let chunk_type = chunk.field("type");
            let wrapper = (chunk_type.is_str("block-end") && is_tool_result_block(chunk.field("block")))
                || (chunk_type.is_str("block-start") && chunk.field("blockType").is_str("tool-result"));
            if wrapper {
                return fail(format!("{subject} must not contain a released tool-result wrapper"));
            }
        }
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
    let attachment = object(value, "system image attachment")?;
    string(attachment.field("attachmentId"), "system image attachmentId", true)?;
    let media_type = attachment.field("mediaType").as_str();
    if !matches!(media_type.as_deref(), Some("image/png" | "image/jpeg" | "image/webp" | "image/gif")) {
        return fail("format v4 system image requires a supported mediaType");
    }
    count(attachment.field("bytes"), "system image bytes")?;
    positive(attachment.field("width"), "system image width")?;
    positive(attachment.field("height"), "system image height")?;
    let name = attachment.field("name");
    if name.is_present() {
        string(name, "system image name", false)?;
    }
    let original = attachment.field("originalDimensions");
    if original.is_present() {
        let original = object(original, "system image originalDimensions")?;
        positive(original.field("width"), "system image original width")?;
        positive(original.field("height"), "system image original height")?;
    }
    Ok(())
}

/// `assertV4SystemMessageFields`: interpreted fields of a `system/message` row.
fn assert_system_message_fields(event_type: &str, data: Raw<'_>) -> Check {
    if event_type != "system/message" {
        return Ok(());
    }
    let data = object(data, "system/message data")?;
    positive(data.field("turn"), "system/message turn")?;
    positive(data.field("step"), "system/message step")?;
    let message = object(data.field("message"), "system message")?;
    string(message.field("id"), "system message id", true)?;
    if !message.field("role").is_str("system") {
        return fail("format v4 system message requires system role");
    }
    let content = message.field("content");
    if !content.is_array() {
        return fail("format v4 system message requires content array");
    }
    for block in content.elements() {
        let block = object(block, "system content block")?;
        string(block.field("type"), "system content type", true)?;
        match block.field("type").as_str().as_deref() {
            Some("text" | "reasoning") => string(block.field("text"), "system content text", false)?,
            Some("tool-call") => {
                string(block.field("id"), "system tool-call id", true)?;
                string(block.field("name"), "system tool-call name", true)?;
                string(block.field("arguments"), "system tool-call arguments", false)?;
            }
            Some("image") => assert_system_image(block.field("attachment"))?,
            Some("tool-result") => return fail("format v4 system content rejects retired tool-result wrappers"),
            // Content blocks are merge-extensible; only known block fields are interpreted.
            _ => {}
        }
    }
    Ok(())
}

/// `assertV4ToolResultMessage`: a `tool/result` row carries an exact first-class tool-role message.
fn assert_tool_result_message(row: &RowFields<'_>) -> Check {
    let subject = format!("format v4 tool/result at seq {}", row.seq.0.unwrap_or("undefined"));
    let data = row.data;
    if !data.is_object() {
        return fail(format!("{subject} data must be an object"));
    }
    let message = data.field("message");
    if !message.is_object() {
        return fail(format!("{subject} message must be an object"));
    }
    if message.field("id").as_str().is_none_or(|id| id.is_empty()) {
        return fail(format!("{subject} requires a first-class message with a string id"));
    }
    if !message.field("role").is_str("tool") {
        return fail(format!("{subject} requires a tool-role message"));
    }
    let source = message.field("source");
    let tool_call_id = message.field("toolCallId").as_str();
    let matches_source = tool_call_id
        .as_deref()
        .is_some_and(|id| !id.is_empty() && source.field("callId").as_str().as_deref() == Some(id));
    if !matches_source {
        return fail(format!("{subject} requires toolCallId matching its tool source"));
    }
    if !source.field("kind").is_str("tool") {
        return fail(format!("{subject} requires a tool source"));
    }
    let content = message.field("content");
    if !content.is_array() {
        return fail(format!("{subject} requires array content"));
    }
    if content.elements().into_iter().any(is_tool_result_block) {
        return fail(format!("{subject} content must not contain a released tool-result wrapper"));
    }
    let is_error = message.field("isError").js();
    if !matches!(is_error, Js::Undefined | Js::Bool(_)) {
        return fail(format!("{subject} isError must be boolean when present"));
    }
    if data.field("error").is_present() && is_error != Js::Bool(true) {
        return fail(format!("{subject} carries error metadata for a non-error tool result"));
    }
    Ok(())
}

/// `assertV4ForkResult`: a fork-generated not-started result keeps its identity and error text.
fn assert_fork_result(row: &RowFields<'_>) -> Check {
    let data = row.data;
    let error = data.field("error");
    let message = data.field("message");
    let id = message.field("id").as_str();
    let forked = error.field("code").is_str("TOOL_NOT_STARTED")
        && message.is_object()
        && id.as_deref().is_some_and(|id| id.starts_with("forked-tool-result-"));
    if !data.is_object() || !error.is_object() || !forked {
        return Ok(());
    }
    if fork_result_is_valid(row, error, message, id.as_deref().unwrap_or_default()) {
        Ok(())
    } else {
        fail("invalid V4 not-started fork result")
    }
}

fn fork_result_is_valid(row: &RowFields<'_>, error: Raw<'_>, message: Raw<'_>, id: &str) -> bool {
    let source = message.field("source");
    let Some(call_id) = source.field("callId").as_str() else { return false };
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
    let position_valid = if replacement {
        matches!(seq, Js::Number(seq) if sequence < seq)
    } else {
        seq.is_number(sequence)
    };
    let sources = row.source_event_seqs;
    let sources_valid = if replacement {
        let members = sources.elements();
        sources.is_array() && members.len() == 1 && members[0].js().is_number(sequence)
    } else {
        !sources.is_present() && operation.is_str("append")
    };
    let content = message.field("content").elements();
    let text = if message.field("content").is_array() && content.len() == 1 { content[0] } else { Raw(None) };
    position_valid
        && error.field("name").is_str("ToolNotStartedError")
        && sources_valid
        && message.field("role").is_str("tool")
        && message.field("isError").js() == Js::Bool(true)
        && message.field("toolCallId").as_str().as_deref() == Some(call_id.as_ref())
        && source.field("kind").is_str("tool")
        && text.field("type").is_str("text")
        && text.field("text").as_str().is_some()
}

/// `decodeSeqRanges` of the released V2 codec: expand a physical `sourceEventSeqs` array, whose
/// members are seqs or inclusive `[start, end]` ranges, into the logical seq list.
/// @param value - the physical array.
/// @param max_entries - the event's own seq; every source precedes it.
/// @returns the unique earlier seqs, strictly increasing when any range was used, or the error.
pub fn decode_seq_ranges(value: Raw<'_>, max_entries: u64) -> Check<Vec<u64>> {
    if !value.is_array() {
        return fail("sourceEventSeqs must be an array");
    }
    let mut output: Vec<u64> = Vec::new();
    let mut has_range = false;
    for entry in value.elements() {
        if !entry.is_array() {
            output.push(count(entry, "sourceEventSeqs member")?);
            continue;
        }
        let bounds = entry.elements();
        if bounds.len() != 2 {
            return fail("sourceEventSeqs range must be a [start, end] pair");
        }
        let start = count(bounds[0], "sourceEventSeqs range start")?;
        let end = count(bounds[1], "sourceEventSeqs range end")?;
        if start > end || end >= max_entries || end - start + 1 > max_entries.saturating_sub(output.len() as u64) {
            return fail("sourceEventSeqs range exceeds its event seq");
        }
        output.extend(start..=end);
        has_range = true;
    }
    let mut seen = std::collections::HashSet::with_capacity(output.len());
    if output.iter().any(|source| *source >= max_entries || !seen.insert(*source)) {
        return fail("sourceEventSeqs ranges must contain unique earlier seqs");
    }
    if has_range && output.windows(2).any(|pair| pair[1] <= pair[0]) {
        return fail("sourceEventSeqs ranges must be strictly increasing");
    }
    Ok(output)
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
        assert!(admit(&valid.replace(r#"{"type":"plugin:x"}"#, r#"{"type":"image","attachment":{"attachmentId":"a","mediaType":"image/bmp","bytes":1,"width":1,"height":1}}"#)).is_err());
    }

    #[test]
    fn tool_results_are_first_class_and_fork_results_keep_identity() {
        let message = |extra: &str| {
            format!(r#"{{"type":"tool/result","seq":5,"time":0,"surfaceOp":"append","data":{{"message":{{"id":"forked-tool-result-c-5","role":"tool","source":{{"kind":"tool","callId":"c"}},"toolCallId":"c","isError":true,"content":[{{"type":"text","text":"t"}}]}}{extra}}}}}"#)
        };
        assert!(admit(&message("")).is_ok());
        let not_started = r#","error":{"code":"TOOL_NOT_STARTED","name":"ToolNotStartedError"}"#;
        assert!(admit(&message(not_started)).is_ok());
        assert!(admit(&message(not_started).replace("-c-5", "-c-4")).is_err());
        assert!(admit(&message("").replace(r#""toolCallId":"c""#, r#""toolCallId":"d""#)).is_err());
        assert!(admit(&message("").replace(r#","isError":true"#, "") .replace("}]}}", r#"}]},"error":{}}"#)).is_err());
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
        assert!(native_catalog_fact(Raw(Some(r#"{"version":3,"childId":"c","mode":"external","name":"lead","childCreatedAt":1}"#))).is_err());
        assert!(native_catalog_fact(Raw(Some(r#"{"version":2,"childId":"c","mode":"external","childCreatedAt":1}"#))).is_ok());
        assert!(native_catalog_fact(Raw(Some(r#"{"version":1,"childId":"c","mode":"external","childCreatedAt":1}"#))).is_err());
        assert!(native_catalog_fact(Raw(Some(r#"{"version":0,"childId":"c","mode":"continuable","childCreatedAt":1}"#))).is_err());
    }
}
