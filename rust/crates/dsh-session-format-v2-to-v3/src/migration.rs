//! The released V2 → V3 stage. Port of `ReleasedV2ToV3Stage` and `renamePtcEvent` in
//! `packages/session/session-format-v2-to-v3/src/migration.ts`, `remapEvent` in `references.ts`,
//! and `assertEvent(event, 2)` and `canonicalizeTransformedEvent` in `payload.ts`: request prompts
//! become `system/message` heads, audited references move to target seqs, and retired code-mode
//! names become PTC names.

use crate::{assert_v3_event, is_surface, v2_disposition, ReleasedHeader};
use dsh_session::format_error::SessionFormatError;
use dsh_session_format::value::{count, fail, is_str, keys, object, record, refuse, safe_integer, string, Check, Object};
use dsh_session_format_v0_to_v1::payload;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

const SOURCE_KINDS: [&str; 15] = [
    "user",
    "plugin",
    "model",
    "tool",
    "agent-instructions",
    "session-reference",
    "team-message",
    "goal",
    "skill-invocation",
    "skill-catalog",
    "coordinator",
    "subagent-report",
    "subagent-settled",
    "webhook",
    "agent-message",
];

const CONTENT_KINDS: [&str; 6] = ["text", "reasoning", "image", "file", "tool-call", "tool-result"];

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `migrateHeader` of the V2 → V3 migration: version 3, and the `code` preset renamed `ptc`.
/// @param header - the decoded V2 header.
/// @returns the V3 header.
pub fn migrate_header(header: &ReleasedHeader) -> ReleasedHeader {
    let mut fields = header.fields.clone();
    fields.insert("version".into(), Value::from(3));
    if is_str(fields.get("agentPreset"), "code") {
        fields.insert("agentPreset".into(), Value::from("ptc"));
    }
    ReleasedHeader { fields, is_seeded: header.is_seeded }
}

/// `String(error)` of a thrown format error.
fn error_text(error: &SessionFormatError) -> String {
    let name = if error.unsupported { "SessionFormatUnsupportedMigrationError" } else { "SessionFormatError" };
    format!("{name}: {}", error.message)
}

/// `JSON.stringify` of a diagnostic value; `undefined` prints as `undefined`.
fn stringify(value: Option<&Value>) -> String {
    value.map_or_else(|| "undefined".into(), Value::to_string)
}

/// `assertEvent(event, 2)`: admission of one decoded V2 event before transformation.
fn assert_event(event: &Object) -> Check {
    let event_type = string(event.get("type")).unwrap_or_default();
    let feedback = matches!(event_type, "feedback/message-put" | "feedback/message-delete");
    let disposition = v2_disposition(event_type);
    if disposition.is_none() && !feedback {
        return refuse(format!("format v2 to v3 cannot safely transform unclassified event {event_type}"));
    }
    let surface = is_surface(event_type);
    let optional: &[&str] = if surface { &["ignorable", "sourceEventSeqs", "surfaceOp"] } else { &["ignorable"] };
    keys(event, &["type", "seq", "time", "data"], optional, event_type)?;
    let seq = count(event.get("seq"), "event seq")?;
    safe_integer(event.get("time"), "event time")?;
    if event.get("ignorable").is_some_and(|ignorable| ignorable != &Value::Bool(true)) {
        return fail("ignorable must be true");
    }
    if surface {
        payload::assert_released_surface_metadata(event, seq, event_type, true)?;
        if !event.contains_key("surfaceOp") {
            return fail(format!("{event_type} requires surfaceOp"));
        }
    }
    let data = record(event.get("data"), format!("{event_type} data"))?;
    let Some((required, optional)) = disposition else { return assert_feedback(event_type, data) };
    keys(data, required, optional, format!("{event_type} data"))?;
    assert_owned_content(event_type, seq, data)?;
    if event_type != "assistant/attempt" {
        payload::assert_released_payload_semantics(event_type, seq, event.get("data"), 2)?;
    }
    if matches!(event_type, "assistant/message" | "assistant/attempt") {
        for coordinate in ["turn", "step"] {
            if count(data.get(coordinate), coordinate)? == 0 {
                return fail(format!("{coordinate} must be positive"));
            }
        }
    }
    if event_type == "session/end-seed" && data.get("inherited").is_some_and(|inherited| inherited != &Value::Bool(true)) {
        return fail("session/end-seed inherited must be true");
    }
    match event_type {
        "user/message" => assert_source(data)?,
        "assistant/message" | "tool/result" => assert_source(record(data.get("message"), "message")?)?,
        _ => {}
    }
    if event_type == "tool/result" && object(data.get("error")).is_some_and(|error| is_str(error.get("code"), "TOOL_NOT_STARTED")) {
        let message = record(data.get("message"), "tool result message")?;
        let source = record(message.get("source"), "tool result source")?;
        if !is_repair_identity(message.get("id"), source.get("callId")) {
            return fail("TOOL_NOT_STARTED repair requires its canonical historical message id");
        }
    }
    if let Some(field) = message_list_field(event_type) {
        for message in data.get(field).and_then(Value::as_array).into_iter().flatten() {
            let source = record(message.as_object().and_then(|message| message.get("source")), "message source")?;
            assert_message_source(source)?;
        }
    }
    Ok(())
}

/// The member holding a message list, for the two event types that carry one.
fn message_list_field(event_type: &str) -> Option<&'static str> {
    match event_type {
        "agent/inbox/spliced" => Some("inserted"),
        "session/title-llm-request" => Some("messages"),
        _ => None,
    }
}

/// `isRepairIdentity`: the canonical historical `TOOL_NOT_STARTED` repair message id.
pub(crate) fn is_repair_identity(id: Option<&Value>, call_id: Option<&Value>) -> bool {
    let (Some(call_id), Some(id)) = (string(call_id), string(id)) else { return false };
    let Some(suffix) = id.strip_prefix(&format!("interrupted-tool-result-{call_id}-")) else { return false };
    let canonical = suffix == "0"
        || (suffix.starts_with(|first: char| ('1'..='9').contains(&first)) && suffix.bytes().all(|byte| byte.is_ascii_digit()));
    canonical && suffix.parse::<f64>().is_ok_and(|number| number <= MAX_SAFE_INTEGER)
}

/// `assertSource` of a message.
fn assert_source(message: &Object) -> Check {
    assert_message_source(record(message.get("source"), "message source")?)
}

fn assert_message_source(source: &Object) -> Check {
    let kind = string(source.get("kind"));
    if !kind.is_some_and(|kind| SOURCE_KINDS.contains(&kind)) {
        return refuse("cannot safely transform unclassified message source");
    }
    if kind == Some("agent-message") {
        keys(source, &["kind", "form", "senderSessionId"], &[], "agent-message source")?;
        if !is_str(source.get("form"), "relay") || string(source.get("senderSessionId")).is_none_or(str::is_empty) {
            return fail("agent-message source requires relay form and senderSessionId");
        }
    }
    Ok(())
}

fn assert_feedback(event_type: &str, data: &Object) -> Check {
    let required: &[&str] = if event_type == "feedback/message-put" { &["sessionId", "item"] } else { &["sessionId", "messageId"] };
    keys(data, required, &[], event_type)?;
    if string(data.get("sessionId")).is_none() {
        return fail("feedback sessionId must be a string");
    }
    if event_type == "feedback/message-delete" {
        if string(data.get("messageId")).is_none() {
            return fail("feedback messageId must be a string");
        }
        return Ok(());
    }
    let item = record(data.get("item"), "feedback item")?;
    keys(item, &["messageId", "rating", "version", "createdAt", "updatedAt"], &["note"], "feedback item")?;
    for key in ["messageId", "version"] {
        if string(item.get(key)).is_none() {
            return fail(format!("feedback {key} must be a string"));
        }
    }
    if !is_str(item.get("rating"), "positive") && !is_str(item.get("rating"), "negative") {
        return fail("invalid feedback rating");
    }
    if item.get("note").is_some_and(|note| !note.is_string()) {
        return fail("feedback note must be a string");
    }
    count(item.get("createdAt"), "feedback createdAt")?;
    count(item.get("updatedAt"), "feedback updatedAt")?;
    Ok(())
}

fn content_array<'a>(value: Option<&'a Value>, label: &str) -> Check<&'a Vec<Value>> {
    value.and_then(Value::as_array).map_or_else(|| fail(format!("{label}: content must be an array")), Ok)
}

/// `assertOwnedContent`: every content block a V2 payload owns has a classified kind.
fn assert_owned_content(event_type: &str, seq: u64, data: &Object) -> Check {
    let label = format!("format v2 {event_type} at seq {seq} data");
    match event_type {
        "user/message" | "tool/code-dispatch" => content_kinds(data.get("content"), &format!("{label}.content"))?,
        "assistant/message" | "tool/result" | "team/message/queued" => {
            let message = record(data.get("message"), format!("{label}.message"))?;
            content_kinds(message.get("content"), &format!("{label}.message.content"))?;
        }
        "agent/inbox/spliced" | "session/title-llm-request" => {
            let field = message_list_field(event_type).unwrap_or_default();
            for (index, value) in content_array(data.get(field), &format!("{label}.{field}"))?.iter().enumerate() {
                let path = format!("{label}.{field}[{index}]");
                content_kinds(record(Some(value), &path)?.get("content"), &format!("{path}.content"))?;
            }
        }
        "compaction/summary" => {
            content_kinds(data.get("summary"), &format!("{label}.summary"))?;
            if data.contains_key("rawOutput") {
                content_kinds(data.get("rawOutput"), &format!("{label}.rawOutput"))?;
            }
        }
        _ => {}
    }
    if matches!(event_type, "assistant/message" | "assistant/attempt") {
        for (index, value) in content_array(data.get("stream"), &format!("{label}.stream"))?.iter().enumerate() {
            let path = format!("{label}.stream[{index}]");
            let entry = record(Some(value), &path)?;
            if !is_str(entry.get("type"), "chunk") {
                continue;
            }
            let chunk = record(entry.get("chunk"), format!("{path}.chunk"))?;
            match string(chunk.get("type")) {
                Some("block-end") => content_block(chunk.get("block"), &format!("{path}.chunk.block"))?,
                Some("block-start") => content_kind(chunk.get("blockType"), &format!("{path}.chunk.blockType"))?,
                _ => {}
            }
        }
    }
    Ok(())
}

fn content_kind(kind: Option<&Value>, label: &str) -> Check {
    if !string(kind).is_some_and(|kind| CONTENT_KINDS.contains(&kind)) {
        return refuse(format!("{label}: cannot safely transform unclassified message content kind {}", stringify(kind)));
    }
    Ok(())
}

fn content_kinds(content: Option<&Value>, label: &str) -> Check {
    for (index, value) in content_array(content, label)?.iter().enumerate() {
        content_block(Some(value), &format!("{label}[{index}]"))?;
    }
    Ok(())
}

fn content_block(value: Option<&Value>, label: &str) -> Check {
    let block = record(value, label)?;
    content_kind(block.get("type"), label)?;
    let kind = string(block.get("type")).unwrap_or_default();
    if kind == "tool-result" {
        if !block.get("content").is_some_and(Value::is_array) {
            return fail(format!("{label}.content: invalid message content kind \"tool-result\": content must be an array"));
        }
        content_kinds(block.get("content"), &format!("{label}.content"))?;
    }
    if kind == "file" {
        let file = format!("{label} kind \"file\"");
        keys(block, &["type", "attachment"], &[], &file)?;
        let attachment = record(block.get("attachment"), format!("{file} attachment"))?;
        keys(attachment, &["attachmentId", "name", "bytes"], &[], format!("{file} attachment"))?;
        if string(attachment.get("attachmentId")).is_none_or(str::is_empty) || string(attachment.get("name")).is_none() {
            return fail(format!("{file}: file attachment requires attachmentId and name"));
        }
        count(attachment.get("bytes"), format!("{file} attachment bytes"))?;
        return Ok(());
    }
    let mut leaf = block.clone();
    if kind == "tool-result" {
        leaf.insert("content".into(), json!([]));
    }
    let probe = json!({"id": "content-admission", "role": "user", "source": {"kind": "user"}, "content": [leaf]});
    payload::assert_released_payload_semantics("user/message", 0, Some(&probe), 2).map_err(|error| {
        SessionFormatError::invalid(format!(
            "{label}: invalid message content kind {}: {}",
            stringify(block.get("type")),
            error_text(&error)
        ))
    })
}

/// `remapEvent`: move the audited same-artifact references of `event` to target seqs.
fn remap_event(mut event: Object, source_seq: u64, seq: u64, mapping: &[u64]) -> Check<Object> {
    let one = |value: Option<&Value>| -> Check<Value> {
        let source = count(value, "source event reference")?;
        match mapping.get(source as usize) {
            Some(target) if source < source_seq => Ok(Value::from(*target)),
            _ => fail("reference must name an earlier source event"),
        }
    };
    let list = |value: Option<&Value>| -> Check<Value> {
        let Some(members) = value.and_then(Value::as_array) else { return fail("sequence references must be an array") };
        members.iter().map(|member| one(Some(member))).collect::<Check<Vec<_>>>().map(Value::Array)
    };
    let range = |value: Option<&Value>| -> Check<Value> {
        let source = record(value, "sequence range")?;
        let (start, end) = (one(source.get("start"))?, one(source.get("end"))?);
        let mut target = source.clone();
        target.insert("start".into(), start);
        target.insert("end".into(), end);
        Ok(Value::Object(target))
    };
    let event_type = string(event.get("type")).unwrap_or_default().to_owned();
    record(event.get("data"), &event_type)?;
    let mut data = match event.get_mut("data") {
        Some(Value::Object(data)) => std::mem::take(data),
        _ => Object::new(),
    };
    match event_type.as_str() {
        "command/done" if data.contains_key("sourceEventSeq") => {
            let target = one(data.get("sourceEventSeq"))?;
            data.insert("sourceEventSeq".into(), target);
        }
        "compaction/summary" | "compaction/prune" => {
            let shadowed_range = range(data.get("shadowedRange"))?;
            let shadowed_seqs = list(data.get("shadowedSeqs"))?;
            data.insert("shadowedRange".into(), shadowed_range);
            data.insert("shadowedSeqs".into(), shadowed_seqs);
        }
        "session/title" | "session/title-llm-request" => {
            let message_seqs = list(data.get("messageSeqs"))?;
            data.insert("messageSeqs".into(), message_seqs);
        }
        _ => {}
    }
    event.insert("seq".into(), Value::from(seq));
    event.insert("data".into(), Value::Object(data));
    if event.contains_key("sourceEventSeqs") {
        let sources = list(event.get("sourceEventSeqs"))?;
        event.insert("sourceEventSeqs".into(), sources);
    }
    if event.get("surfaceOp").is_some_and(|operation| operation != "append") {
        let operation = range(event.get("surfaceOp"))?;
        event.insert("surfaceOp".into(), operation);
    }
    Ok(event)
}

/// `renamePtcEvent`: retired code-mode names in the audited attribution slots become PTC names.
fn rename_ptc_event(event: &mut Object) {
    let event_type = string(event.get("type")).unwrap_or_default().to_owned();
    let Some(Value::Object(data)) = event.get_mut("data") else { return };
    match event_type.as_str() {
        "agent-preset/selected" => {
            if is_str(data.get("agentPreset"), "code") {
                data.insert("agentPreset".into(), Value::from("ptc"));
            }
        }
        "tool/code-dispatch-start" => {
            event.insert("type".into(), Value::from("tool/ptc-dispatch-start"));
        }
        "tool/code-dispatch" => {
            event.insert("type".into(), Value::from("tool/ptc-dispatch"));
        }
        "user/message" => rename_message_source(data),
        "agent/inbox/spliced" | "session/title-llm-request" => {
            let field = message_list_field(&event_type).unwrap_or_default();
            for message in data.get_mut(field).and_then(Value::as_array_mut).into_iter().flatten() {
                if let Value::Object(message) = message {
                    rename_message_source(message);
                }
            }
        }
        _ => {}
    }
}

fn rename_message_source(message: &mut Object) {
    let Some(Value::Object(source)) = message.get_mut("source") else { return };
    if is_str(source.get("kind"), "plugin") && is_str(source.get("plugin"), "tools-code-mode") {
        source.insert("plugin".into(), Value::from("tools-ptc"));
    }
}

/// `canonicalizeTransformedEvent`: V3 replacement fields, empty optional request-header fields
/// omitted, then `assertV3Event`.
fn canonicalize_transformed_event(mut event: Object) -> Check<Object> {
    let event_type = string(event.get("type")).unwrap_or_default().to_owned();
    let subject = format!("format v2 {event_type} at seq {}", dsh_session_format::value::js_text(event.get("seq")));
    if let Some(operation) = event.get("surfaceOp").filter(|operation| *operation != "append") {
        let replace = record(Some(operation), format!("{subject} surfaceOp"))?;
        if replace.len() != 3 || !is_str(replace.get("op"), "replace") || !replace.contains_key("start") || !replace.contains_key("end") {
            return fail(format!("{subject} requires exact replace fields op/start/end"));
        }
        let start = count(replace.get("start"), format!("{subject} replace start"))?;
        let end = count(replace.get("end"), format!("{subject} replace end"))?;
        event.insert("surfaceOp".into(), json!({"op": "replace", "startSeq": start, "endSeq": end}));
    }
    if event_type == "request/header" {
        let seq = dsh_session_format::value::js_text(event.get("seq"));
        let data = record(event.get("data"), format!("format v2 request/header at seq {seq} data"))?;
        let header = record(data.get("header"), format!("format v2 request/header at seq {seq} header"))?;
        let empty = |key: &str, value: &Value| match key {
            "tools" => value.as_array().is_some_and(Vec::is_empty),
            "adapterDefaults" => value.as_object().is_some_and(Object::is_empty),
            _ => false,
        };
        if header.iter().any(|(key, value)| empty(key, value)) {
            let canonical: Object =
                header.iter().filter(|(key, value)| !empty(key, value)).map(|(key, value)| (key.clone(), value.clone())).collect();
            let mut data = data.clone();
            data.insert("header".into(), Value::Object(canonical));
            event.insert("data".into(), Value::Object(data));
        }
    }
    assert_v3_event(&event)?;
    Ok(event)
}

/// The V2 → V3 stage over the decoded events of one V2 artifact.
#[derive(Debug)]
pub struct V2ToV3Stage {
    header_id: String,
    is_seeded: bool,
    has_parent: bool,
    mapping: Vec<u64>,
    original_ids: HashSet<String>,
    generated_ids: HashSet<String>,
    target_seq: u64,
    source_cut: Option<u64>,
    target_cut: Option<u64>,
    last_foreign_delivery_seq: Option<u64>,
    step: Option<(Value, Value)>,
    head: Option<u64>,
    prompt: String,
}

impl V2ToV3Stage {
    /// Start a stage for one decoded V2 header.
    /// @param header - the source header.
    /// @returns the stage.
    pub fn new(header: &ReleasedHeader) -> Self {
        let cut = if header.is_seeded { None } else { Some(0) };
        Self {
            header_id: string(header.fields.get("id")).unwrap_or_default().to_owned(),
            is_seeded: header.is_seeded,
            has_parent: header.fields.contains_key("parentSession"),
            mapping: Vec::new(),
            original_ids: HashSet::new(),
            generated_ids: HashSet::new(),
            target_seq: 0,
            source_cut: cut,
            target_cut: cut,
            last_foreign_delivery_seq: None,
            step: None,
            head: None,
            prompt: String::new(),
        }
    }

    /// Transform one decoded V2 event and pass the V3 events it becomes to `emit`.
    /// @param event - a logical V2 event accepted by the V2 decoder.
    /// @param emit - the consumer of target events; its errors propagate unchanged.
    /// @returns `Ok`, or the first failure.
    pub fn transform_event(&mut self, event: Value, emit: &mut impl FnMut(Value) -> Check) -> Check {
        let Value::Object(mut event) = event else { return fail("format v2 source event must be an object") };
        if dsh_session_format::value::number(event.get("seq")) != Some(self.mapping.len() as f64) {
            return fail("format v2 source events must be dense");
        }
        let seq = self.mapping.len() as u64;
        assert_event(&event)?;
        self.observe_message_ids(&event)?;
        let event_type = string(event.get("type")).unwrap_or_default().to_owned();
        let time = event.get("time").cloned().unwrap_or(Value::Null);
        let data = record(event.get("data"), &event_type)?;
        let mut step_start = None;
        if event_type == "request/header" {
            let mut header = record(data.get("header"), "request header")?.clone();
            let system = header.shift_remove("system");
            let prompt = system.as_ref().and_then(Value::as_str).unwrap_or_default().to_owned();
            let mut data = data.clone();
            data.insert("header".into(), Value::Object(header));
            event.insert("data".into(), Value::Object(data));
            if prompt != self.prompt {
                self.emit_system(prompt, seq, &time, &event_type, emit)?;
            }
        } else if event_type == "step/start" {
            step_start = Some((data.get("turn").cloned().unwrap_or(Value::Null), data.get("step").cloned().unwrap_or(Value::Null)));
        }
        let data = record(event.get("data"), &event_type)?;
        if is_surface(&event_type) && self.head.is_none() {
            return refuse("format v2 surface before first step cannot acquire a system head without changing chronology");
        }
        if event_type == "session/end-seed" && data.get("inherited") == Some(&Value::Bool(true)) {
            if !self.is_seeded {
                return fail("format v2 unseeded Session contains an inherited end-seed marker");
            }
            self.source_cut = Some(seq);
            self.target_cut = Some(self.target_seq);
        }
        if event_type == "session-log-deepseek/delivery-accepted" {
            let version = dsh_session_format::value::number(data.get("sessionFormatVersion"));
            if version == Some(3.0) {
                return fail("format v2 delivery marker claims target format v3");
            }
            if version == Some(2.0) && string(data.get("sessionId")) != Some(self.header_id.as_str()) {
                self.last_foreign_delivery_seq = Some(seq);
            }
        }
        let mut target = remap_event(event, seq, self.target_seq, &self.mapping)?;
        self.mapping.push(self.target_seq);
        self.target_seq += 1;
        rename_ptc_event(&mut target);
        emit(Value::Object(canonicalize_transformed_event(target)?))?;
        if let Some(step) = step_start {
            self.step = Some(step);
            if self.head.is_none() {
                self.emit_system(String::new(), seq, &time, &event_type, emit)?;
            }
        } else if matches!(event_type.as_str(), "step/end" | "turn/end") {
            self.step = None;
        }
        Ok(())
    }

    fn observe_message_ids(&mut self, event: &Object) -> Check {
        let data = record(event.get("data"), string(event.get("type")).unwrap_or_default())?;
        let messages: Vec<&Value> = match string(event.get("type")).unwrap_or_default() {
            "user/message" => event.get("data").into_iter().collect(),
            "assistant/message" | "tool/result" => {
                record(data.get("message"), "message")?;
                data.get("message").into_iter().collect()
            }
            "agent/inbox/spliced" => data.get("inserted").and_then(Value::as_array).into_iter().flatten().collect(),
            "session/title-llm-request" => data.get("messages").and_then(Value::as_array).into_iter().flatten().collect(),
            _ => Vec::new(),
        };
        for message in messages {
            let id = string(message.get("id")).unwrap_or_default();
            if self.generated_ids.contains(id) {
                return refuse("source message id collides with a generated system message id");
            }
            self.original_ids.insert(id.to_owned());
        }
        Ok(())
    }

    fn emit_system(
        &mut self,
        prompt: String,
        anchor_seq: u64,
        time: &Value,
        anchor_type: &str,
        emit: &mut impl FnMut(Value) -> Check,
    ) -> Check {
        let Some((turn, step)) = &self.step else {
            return refuse("format v2 changed request prompt outside an open step cannot retain source chronology");
        };
        let identity = json!(["session-format-v2-to-v3", self.header_id, anchor_seq, anchor_type]).to_string();
        let digest = Sha256::digest(identity.as_bytes());
        let mut id = String::with_capacity(16 + 64);
        id.push_str("v2-to-v3-system-");
        for byte in digest {
            id.push_str(&format!("{byte:02x}"));
        }
        if self.original_ids.contains(&id) || self.generated_ids.contains(&id) {
            return refuse("generated system message id collides with an existing message id");
        }
        let content = if prompt.is_empty() { json!([]) } else { json!([{"type": "text", "text": prompt}]) };
        let mut event = json!({
            "type": "system/message",
            "seq": self.target_seq,
            "time": time,
            "data": {
                "turn": turn,
                "step": step,
                "message": {
                    "id": id,
                    "role": "system",
                    "source": {"kind": "plugin", "plugin": "@deepseek-ai/dsh-system-prompt"},
                    "content": content,
                },
            },
        });
        if let Value::Object(event) = &mut event {
            match self.head {
                None => {
                    event.insert("surfaceOp".into(), Value::from("append"));
                }
                Some(head) => {
                    event.insert("surfaceOp".into(), json!({"op": "replace", "start": head, "end": head}));
                    event.insert("sourceEventSeqs".into(), json!([head]));
                }
            }
        }
        self.generated_ids.insert(id);
        let seq = self.target_seq;
        self.target_seq += 1;
        let Value::Object(event) = event else { unreachable!("the system event is an object literal") };
        emit(Value::Object(canonicalize_transformed_event(event)?))?;
        self.head = Some(seq);
        self.prompt = prompt;
        Ok(())
    }

    /// Finish the stage.
    /// @returns the V3 inherited event count, or the stage failure.
    pub fn finish(&self) -> Check<u64> {
        let cut = count(self.source_cut.map(Value::from).as_ref(), "format v2 inherited end-seed marker")?;
        if self.last_foreign_delivery_seq.is_some_and(|seq| !self.has_parent || seq >= cut) {
            return fail("current-generation delivery marker names the wrong Session");
        }
        count(self.target_cut.map(Value::from).as_ref(), "format v3 inherited event count")
    }

    /// `headerInheritedEventCount`: the target cut an unseeded source fixes in advance.
    /// @returns `Some(0)` for an unseeded source.
    pub fn header_inherited_event_count(&self) -> Option<u64> {
        (!self.is_seeded).then_some(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode_v2_header;

    fn stage(seeded: bool) -> V2ToV3Stage {
        let header = json!({"type":"session","version":2,"id":"s","createdAt":1,"cwd":"/w","isSeeded":seeded,"delegationDepth":0});
        V2ToV3Stage::new(&decode_v2_header(&header).unwrap())
    }

    fn run(events: &[Value]) -> Check<Vec<Value>> {
        let mut stage = stage(false);
        let mut out = Vec::new();
        for event in events {
            stage.transform_event(event.clone(), &mut |event| {
                out.push(event);
                Ok(())
            })?;
        }
        stage.finish()?;
        Ok(out)
    }

    fn header_event(seq: u64, system: &str) -> Value {
        json!({"type":"request/header","seq":seq,"time":3,"data":{"header":{"config":{"provider":"p","model":"m"},"system":system,"tools":[]},"reason":"initial"}})
    }

    #[test]
    fn promotes_request_prompts_to_system_heads() {
        let events = [
            json!({"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}),
            json!({"type":"step/start","seq":1,"time":2,"data":{"turn":1,"step":1}}),
            header_event(2, "be brief"),
        ];
        let out = run(&events).unwrap();
        let types: Vec<&str> = out.iter().map(|event| event["type"].as_str().unwrap()).collect();
        assert_eq!(types, ["turn/start", "step/start", "system/message", "system/message", "request/header"]);
        assert_eq!(out[2]["surfaceOp"], "append");
        assert_eq!(out[2]["data"]["message"]["content"], json!([]));
        assert_eq!(out[3]["surfaceOp"], json!({"op":"replace","startSeq":2,"endSeq":2}));
        assert_eq!(out[3]["sourceEventSeqs"], json!([2]));
        assert_eq!(out[3]["data"]["message"]["content"], json!([{"type":"text","text":"be brief"}]));
        assert_eq!(out[4]["data"]["header"], json!({"config":{"provider":"p","model":"m"}}));
        assert_eq!(out[4]["seq"], 4);
        assert!(out[2]["data"]["message"]["id"].as_str().unwrap().starts_with("v2-to-v3-system-"));
    }

    #[test]
    fn refuses_unclassified_content_and_surfaces_before_a_step() {
        let user = json!({"type":"user/message","seq":0,"time":1,"surfaceOp":"append","data":{"id":"u","role":"user","source":{"kind":"user"},"content":[]}});
        let error = run(&[user]).unwrap_err();
        assert!(error.unsupported);
        assert!(error.message.contains("surface before first step"), "{error}");
        let user = json!({"type":"user/message","seq":0,"time":1,"surfaceOp":"append","data":{"id":"u","role":"user","source":{"kind":"user"},"content":[{"type":"video"}]}});
        let error = run(&[user]).unwrap_err();
        assert!(error.unsupported);
        assert!(error.message.ends_with("content[0]: cannot safely transform unclassified message content kind \"video\""), "{error}");
    }

    #[test]
    fn recognizes_canonical_repair_ids() {
        let call = Value::from("c");
        assert!(is_repair_identity(Some(&Value::from("interrupted-tool-result-c-12")), Some(&call)));
        assert!(!is_repair_identity(Some(&Value::from("interrupted-tool-result-c-012")), Some(&call)));
        assert!(!is_repair_identity(Some(&Value::from("interrupted-tool-result-c-9007199254740993")), Some(&call)));
    }
}
