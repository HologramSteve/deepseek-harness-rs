//! The released V3 → V4 migration stage.
//!
//! Port of `ReleasedV3ToV4Stage` and its helpers in `packages/session/session-format-v3-to-v4`
//! (`migration.ts`, `sources.ts`, `content.ts`, `extension-identities.ts`, `references.ts`,
//! `tool-role.ts`, and the V3 branch of `validateDeliveryAccepted`). Events are `serde_json`
//! values with `JSON.parse` member order; each JavaScript object spread becomes a clone whose
//! replaced members keep their position. [`V3ToV4Stage::finish`] completes the catalog from the
//! historical child evidence of [`crate::facts`].

use crate::facts::{child_catalog_fact, ChildSource};
use crate::SessionFormatError;
use dsh_session_format_v2_to_v3::value::{self, count, fail, js_text, object, quoted, refuse, string, Check, Object};
use dsh_session_format_v2_to_v3::ReleasedHeader;
use serde_json::Value;

/// First-party event names understood by the released V3 reader, independent of the installed
/// writer.
pub const RELEASED_V3_EVENT_TYPES: [&str; 58] = [
    "agent-preset/selected",
    "agent/inbox/spliced",
    "approval/asked",
    "approval/decided",
    "approval/policy",
    "assistant/attempt",
    "assistant/message",
    "command/done",
    "command/run",
    "compaction/end",
    "compaction/prune",
    "compaction/start",
    "compaction/summary",
    "deliverables/presented",
    "feedback/message-delete",
    "feedback/message-put",
    "feedback/record",
    "goal/change",
    "hook/invoked",
    "hook/result",
    "image/offload",
    "llm/retry",
    "llm/retry-started",
    "model/selection",
    "permission/preset",
    "plan/mode",
    "request/context",
    "request/header",
    "sandbox/mode",
    "schedule/change",
    "session-log-deepseek/delivery-accepted",
    "session/end-seed",
    "session/title",
    "session/title-llm-request",
    "step/end",
    "step/start",
    "subagent/catalog",
    "subagent/descriptor",
    "subagent/model-selection-policy",
    "system/message",
    "team/member",
    "team/message/delivered",
    "team/message/queued",
    "team/task",
    "todo/write",
    "tool-workflow/agent-end",
    "tool-workflow/agent-start",
    "tool-workflow/run-end",
    "tool-workflow/run-start",
    "tool/call",
    "tool/ptc-dispatch",
    "tool/ptc-dispatch-start",
    "tool/result",
    "turn/end",
    "turn/start",
    "user/message",
    "web/deepseek-search-llm-request",
    "workspace/changes",
];

/// Released V3 plugin names whose current producer kind is not the plugin string.
const RENAMED_PRODUCERS: [(&str, &str); 5] = [
    ("compact", "compact-checkpoint"),
    ("tools-code-mode", "ptc-mode"),
    ("tools-ptc", "ptc-mode"),
    ("dsh-compaction-basic", "compact-basic"),
    ("@deepseek-ai/dsh-system-prompt", "runtime-context"),
];

/// First-party V3 plugin identities that keep their current kind.
const RELEASED_SAME_NAME_PRODUCERS: [&str; 25] = [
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
    "model-selection",
    "plan-mode",
    "time-context",
    "tmux-context",
    "user-approval",
    "repeat-tool-reminder",
    "tool-cordis",
    "cordis-host-runner",
    "tool-goal",
    "tool-jobs",
    "hooks-codex",
    "hooks-claude-code",
    "schedule",
    "dsh-session-title-llm",
];

const V3_BLOCK_TYPES: [&str; 6] = ["text", "reasoning", "image", "file", "tool-call", "tool-result"];

fn event_type(event: &Object) -> &str {
    string(event.get("type")).unwrap_or_default()
}

fn data_object(event: &Object) -> Option<&Object> {
    object(event.get("data"))
}

/// `{ ...base, key: value }`.
fn with(base: &Object, key: &str, value: Value) -> Object {
    let mut copy = base.clone();
    copy.insert(key.into(), value);
    copy
}

fn subject(event: &Object) -> String {
    format!("format v3 {} at seq {}", js_text(event.get("type")), js_text(event.get("seq")))
}

/// `mapEventMessages`: visit only messages carried by first-party event payloads.
fn map_event_messages(event: Object, transform: &mut impl FnMut(&Object) -> Check<Option<Object>>) -> Check<Object> {
    let Some(data) = data_object(&event) else { return Ok(event) };
    let kind = event_type(&event);
    if kind == "user/message" {
        return Ok(match transform(data)? {
            Some(message) => with(&event, "data", Value::Object(message)),
            None => event,
        });
    }
    if matches!(kind, "developer/message" | "system/message" | "assistant/message" | "tool/result") {
        let Some(message) = object(data.get("message")) else { return fail(format!("{kind} requires a message")) };
        return Ok(match transform(message)? {
            Some(message) => {
                let data = with(data, "message", Value::Object(message));
                with(&event, "data", Value::Object(data))
            }
            None => event,
        });
    }
    let key = match kind {
        "agent/inbox/spliced" => "inserted",
        "session/title-llm-request" => "messages",
        _ => return Ok(event),
    };
    let Some(messages) = data.get(key).and_then(Value::as_array) else { return fail(format!("{kind} requires message array")) };
    let mut changed = false;
    let mut mapped = Vec::with_capacity(messages.len());
    for message in messages {
        let Some(message) = message.as_object() else { return fail(format!("{kind} requires message objects")) };
        match transform(message)? {
            Some(converted) => {
                changed = true;
                mapped.push(Value::Object(converted));
            }
            None => mapped.push(Value::Object(message.clone())),
        }
    }
    if !changed {
        return Ok(event);
    }
    let data = with(data, key, Value::Array(mapped));
    Ok(with(&event, "data", Value::Object(data)))
}

fn producer_kind(plugin: &str, role: Option<&Value>) -> String {
    if plugin == "@deepseek-ai/dsh-system-prompt" && string(role) == Some("system") {
        return "system-prompt".into();
    }
    if let Some((_, renamed)) = RENAMED_PRODUCERS.iter().find(|(name, _)| *name == plugin) {
        return (*renamed).into();
    }
    if RELEASED_SAME_NAME_PRODUCERS.contains(&plugin) {
        return plugin.into();
    }
    format!("plugin:{plugin}")
}

/// `rewriteV3MessageSource`: convert a released plugin wrapper into the producer's own kind.
/// @returns the converted source, or `None` when the source is unchanged.
fn rewrite_message_source(source: &Object, seq: &str, role: Option<&Value>) -> Check<Option<Object>> {
    let kind = string(source.get("kind")).filter(|kind| !kind.is_empty());
    let Some(kind) = kind else { return fail(format!("message source at seq {seq} requires a nonempty kind")) };
    if kind != "plugin" {
        return Ok(None);
    }
    let Some(plugin) = string(source.get("plugin")) else {
        return fail(format!("plugin source at seq {seq} is not canonical: plugin requires a string"));
    };
    let kind = Value::from(producer_kind(plugin, role));
    if source.len() == 2 {
        let mut only = Object::new();
        only.insert("kind".into(), kind);
        return Ok(Some(only));
    }
    let converted = source
        .iter()
        .filter(|(key, _)| key.as_str() != "plugin")
        .map(|(key, item)| (key.clone(), if key == "kind" { kind.clone() } else { item.clone() }))
        .collect();
    Ok(Some(converted))
}

fn migrate_block(value: &Value, subject: &str) -> Check<Option<Value>> {
    let Some(block) = value.as_object() else { return fail(format!("{subject} requires content blocks with string type tags")) };
    let Some(kind) = string(block.get("type")) else { return fail(format!("{subject} requires content blocks with string type tags")) };
    if V3_BLOCK_TYPES.contains(&kind) {
        return Ok(None);
    }
    Ok(Some(Value::Object(with(block, "type", Value::from(format!("plugin:{kind}"))))))
}

/// `migrateV3Content`: namespace undeclared content tags.
/// @returns the converted content, or `None` when every block is unchanged.
fn migrate_content(value: Option<&Value>, subject: &str) -> Check<Option<Value>> {
    let Some(blocks) = value.and_then(Value::as_array) else { return fail(format!("{subject} content must be an array")) };
    let mut mapped: Option<Vec<Value>> = None;
    for (index, block) in blocks.iter().enumerate() {
        if let Some(converted) = migrate_block(block, &format!("{subject}[{index}]"))? {
            mapped.get_or_insert_with(|| blocks[..index].to_vec()).push(converted);
        } else if let Some(mapped) = &mut mapped {
            mapped.push(block.clone());
        }
    }
    Ok(mapped.map(Value::Array))
}

fn migrate_message(message: &Object, subject: &str) -> Check<Option<Object>> {
    Ok(migrate_content(message.get("content"), subject)?.map(|content| with(message, "content", content)))
}

fn migrate_chunk(value: Option<&Value>, subject: &str) -> Check<Option<Value>> {
    let Some(chunk) = object(value) else { return Ok(None) };
    match string(chunk.get("type")) {
        Some("block-end") => {
            let block = migrate_block(chunk.get("block").unwrap_or(&Value::Null), &format!("{subject}.block"))?;
            Ok(block.map(|block| Value::Object(with(chunk, "block", block))))
        }
        Some("block-start") => {
            let Some(original) = string(chunk.get("blockType")) else { return fail(format!("{subject} blockType must be a string")) };
            if V3_BLOCK_TYPES.contains(&original) {
                return Ok(None);
            }
            Ok(Some(Value::Object(with(chunk, "blockType", Value::from(format!("plugin:{original}"))))))
        }
        _ => Ok(None),
    }
}

/// `migrateV3EventContent`: namespace declared extension content and stream tags.
fn migrate_event_content(event: Object) -> Check<Object> {
    let subject = subject(&event);
    let kind = event_type(&event).to_owned();
    let mapped = map_event_messages(event, &mut |message| migrate_message(message, &subject))?;
    let Some(original) = data_object(&mapped) else { return Ok(mapped) };
    let mut data = original.clone();
    let mut changed = false;
    let mut content_field = |data: &mut Object, key: &str| -> Check {
        if let Some(content) = migrate_content(data.get(key), &format!("{subject}.{key}"))? {
            data.insert(key.into(), content);
            changed = true;
        }
        Ok(())
    };
    match kind.as_str() {
        "compaction/summary" => {
            content_field(&mut data, "summary")?;
            if data.contains_key("rawOutput") {
                content_field(&mut data, "rawOutput")?;
            }
        }
        "tool/ptc-dispatch" => content_field(&mut data, "content")?,
        "team/message/queued" => {
            if let Some(message) = object(data.get("message")) {
                if let Some(message) = migrate_message(message, &subject)? {
                    data.insert("message".into(), Value::Object(message));
                    changed = true;
                }
            }
        }
        _ => {}
    }
    if kind == "request/header" {
        let tools = object(data.get("header")).and_then(|header| header.get("tools")).and_then(Value::as_array);
        for (index, tool) in tools.into_iter().flatten().enumerate() {
            if tool.as_object().is_some_and(|tool| tool.contains_key("deferLoading")) {
                return refuse(format!("{subject}.header.tools[{index}] contains deferLoading, which is only defined in V4"));
            }
        }
    }
    if matches!(kind.as_str(), "assistant/message" | "assistant/attempt") {
        if let Some(stream) = data.get("stream").and_then(Value::as_array) {
            let mut converted: Option<Vec<Value>> = None;
            for (index, entry) in stream.iter().enumerate() {
                let replaced = match object(Some(entry)).filter(|entry| string(entry.get("type")) == Some("chunk")) {
                    Some(chunk_entry) => migrate_chunk(chunk_entry.get("chunk"), &format!("{subject}.stream[{index}]"))?
                        .map(|chunk| Value::Object(with(chunk_entry, "chunk", chunk))),
                    None => None,
                };
                match replaced {
                    Some(entry) => converted.get_or_insert_with(|| stream[..index].to_vec()).push(entry),
                    None => {
                        if let Some(converted) = &mut converted {
                            converted.push(entry.clone());
                        }
                    }
                }
            }
            if let Some(converted) = converted {
                data.insert("stream".into(), Value::Array(converted));
                changed = true;
            }
        }
    }
    Ok(if changed { with(&mapped, "data", Value::Object(data)) } else { mapped })
}

/// `liftToolResult`: lift one released-V3 wrapper tool/result row into the first-class V4 message.
fn lift_tool_result(event: Object) -> Check<Object> {
    if event_type(&event) != "tool/result" {
        return Ok(event);
    }
    let Some(data) = data_object(&event) else { return Ok(event) };
    let Some(message) = object(data.get("message")).filter(|message| string(message.get("role")) == Some("user")) else {
        return Ok(event);
    };
    let subject = subject(&event);
    let source = object(message.get("source"));
    let call_id = source.and_then(|source| string(source.get("callId"))).filter(|id| !id.is_empty());
    let content = message.get("content").and_then(Value::as_array).filter(|content| content.len() == 1);
    let wrapper = content.and_then(|content| content[0].as_object());
    let id = string(message.get("id")).filter(|id| !id.is_empty());
    let valid = id.is_some()
        && source.is_some_and(|source| string(source.get("kind")) == Some("tool"))
        && call_id.is_some()
        && wrapper
            .is_some_and(|wrapper| string(wrapper.get("type")) == Some("tool-result") && string(wrapper.get("toolCallId")) == call_id);
    let (Some(source), Some(call_id), Some(wrapper), true) = (source, call_id, wrapper, valid) else {
        return fail(format!("{subject} requires exactly one tool-result wrapper matching its tool source"));
    };
    let is_error = wrapper.get("isError");
    if is_error.is_some_and(|flag| !flag.is_boolean()) {
        return fail(format!("{subject} tool-result isError must be boolean"));
    }
    let Some(result) = wrapper.get("content").and_then(Value::as_array) else {
        return fail(format!("{subject} tool-result content must be an array"));
    };
    if result.iter().any(|block| object(Some(block)).is_some_and(|block| string(block.get("type")) == Some("tool-result"))) {
        return refuse(format!("{subject} contains a nested tool-result unsupported by this converter"));
    }
    let mut target = Object::new();
    target.insert("role".into(), Value::from("tool"));
    target.insert("source".into(), Value::Object(source.clone()));
    target.insert("toolCallId".into(), Value::from(call_id));
    target.insert("content".into(), Value::Array(result.clone()));
    if let Some(flag) = is_error {
        target.insert("isError".into(), flag.clone());
    }
    target.insert("id".into(), message["id"].clone());
    for (owner, fields, members) in [
        ("message", &["id", "role", "source", "content"][..], message),
        ("result", &["type", "toolCallId", "content", "isError"][..], wrapper),
    ] {
        for (key, field) in members.iter().filter(|(key, _)| !fields.contains(&key.as_str())) {
            target.insert(format!("plugin:{owner}:{key}"), field.clone());
        }
    }
    let data = with(data, "message", Value::Object(target));
    Ok(with(&event, "data", Value::Object(data)))
}

/// `catalogFact`: validate the historical fields used for catalog membership.
pub(crate) fn catalog_fact<'a>(value: Option<&'a Value>, subject: &str) -> Check<&'a Object> {
    let fact = object(value);
    let valid = fact.is_some_and(|fact| {
        let version = value::number(fact.get("version"));
        let mode = string(fact.get("mode"));
        let label = fact.get("label");
        matches!(version, Some(0.0 | 1.0 | 2.0))
            && fact.get("childId").is_some_and(Value::is_string)
            && matches!(mode, Some("continuable" | "one-shot" | "external" | "unknown"))
            && (version == Some(2.0)) == (mode == Some("external"))
            && !(version == Some(0.0) && mode == Some("unknown"))
            && !(mode == Some("continuable") && !label.is_some_and(Value::is_string))
            && label.is_none_or(Value::is_string)
    });
    let Some(fact) = fact.filter(|_| valid) else { return fail(format!("{subject} requires a supported versioned catalog fact")) };
    count(fact.get("childCreatedAt"), "catalog child creation time")?;
    Ok(fact)
}

/// `validateDeliveryAccepted(event, 3)`.
fn validate_delivery_accepted(event: &Object, seq: u64) -> Check<Option<String>> {
    if event_type(event) != "session-log-deepseek/delivery-accepted" {
        return Ok(None);
    }
    let Some(data) = data_object(event) else { return fail("delivery-accepted data must be an object") };
    let version = match data.get("sessionFormatVersion") {
        None => 0,
        version => count(version, "delivery sessionFormatVersion")?,
    };
    if version != 3 {
        return Ok(None);
    }
    if count(data.get("throughSeq"), "delivery throughSeq")? >= seq {
        return fail("delivery throughSeq must precede its marker");
    }
    match string(data.get("sessionId")).filter(|id| !id.is_empty()) {
        Some(id) => Ok(Some(id.to_owned())),
        None => fail("delivery requires a nonempty Session id"),
    }
}

/// One parent's V3 → V4 stage: dense renumbering around inserted interrupted-turn closers,
/// reference remapping, producer and content renames, tool-role lifting, and catalog checks.
#[derive(Debug)]
pub struct V3ToV4Stage {
    source_id: String,
    is_seeded: bool,
    has_parent: bool,
    catalogs: Vec<Value>,
    cut: Option<u64>,
    source_cut: Option<u64>,
    mapping: Vec<u64>,
    turn: Option<Value>,
    step_open: bool,
    next_turn_spliced: bool,
    next_seq: u64,
    /// Time of the latest source event, or the header's `createdAt`; generated catalog entries
    /// carry it.
    time: Value,
    foreign_delivery_seq: Option<u64>,
}

impl V3ToV4Stage {
    /// Start a stage for one decoded V3 header.
    /// @param header - the source header.
    /// @returns the stage.
    pub fn new(header: &ReleasedHeader) -> Self {
        let cut = if header.is_seeded { None } else { Some(0) };
        Self {
            source_id: string(header.fields.get("id")).unwrap_or_default().to_owned(),
            is_seeded: header.is_seeded,
            has_parent: header.fields.contains_key("parentSession"),
            catalogs: Vec::new(),
            cut,
            source_cut: cut,
            mapping: Vec::new(),
            turn: None,
            step_open: false,
            next_turn_spliced: false,
            next_seq: 0,
            time: header.fields.get("createdAt").cloned().unwrap_or(Value::Null),
            foreign_delivery_seq: None,
        }
    }

    /// Transform one decoded V3 event and pass the V4 events it becomes to `emit`.
    /// @param event - a logical V3 event accepted by the V3 decoder.
    /// @param emit - the consumer of target events.
    /// @returns `Ok`, or the stage failure.
    pub fn transform_event(&mut self, event: Value, emit: &mut impl FnMut(Value)) -> Check {
        let Value::Object(event) = event else { return fail("V3 source event must be an object") };
        let seq = value::number(event.get("seq"));
        if seq != Some(self.mapping.len() as f64) {
            return fail("V3 source events must be dense");
        }
        let source_seq = self.mapping.len() as u64;
        let kind = event_type(&event).to_owned();
        if let Some(interrupted) = self.observe_restart(&event) {
            let mut data = Object::new();
            data.insert("turn".into(), interrupted);
            data.insert("reason".into(), serde_json::json!({ "kind": "interrupted" }));
            let mut closer = Object::new();
            closer.insert("type".into(), Value::from("turn/end"));
            closer.insert("seq".into(), Value::from(self.next_seq));
            closer.insert("time".into(), event.get("time").cloned().unwrap_or(Value::Null));
            closer.insert("data".into(), Value::Object(data));
            self.next_seq += 1;
            emit(Value::Object(closer));
        }
        let target_seq = self.next_seq;
        self.next_seq += 1;
        self.time = event.get("time").cloned().unwrap_or(Value::Null);
        let data = data_object(&event);
        if kind == "session/end-seed" && data.is_some_and(|data| data.get("inherited") == Some(&Value::Bool(true))) {
            if !self.is_seeded {
                return fail("unseeded format v3 Session contains an inherited end-seed marker");
            }
            self.source_cut = Some(source_seq);
            self.cut = Some(target_seq);
            self.catalogs.clear();
        } else if kind == "subagent/catalog" {
            self.catalogs.push(event.get("data").cloned().unwrap_or(Value::Null));
        }
        let delivery_id = validate_delivery_accepted(&event, source_seq)?;
        if kind == "session-log-deepseek/delivery-accepted" {
            if data.and_then(|data| value::number(data.get("sessionFormatVersion"))) == Some(4.0) {
                return refuse("format v3 delivery marker claims target format v4");
            }
            if delivery_id.is_some_and(|id| id != self.source_id) {
                self.foreign_delivery_seq = Some(source_seq);
            }
        }
        if event.get("ignorable") == Some(&Value::Bool(true)) && !RELEASED_V3_EVENT_TYPES.contains(&kind.as_str()) {
            // Unknown ignorable events keep their unvalidated envelope references; only `seq` moves.
            let mut opaque = with(&event, "type", Value::from(format!("plugin:{kind}")));
            opaque.insert("ignorable".into(), Value::Bool(true));
            opaque.insert("seq".into(), Value::from(target_seq));
            self.mapping.push(target_seq);
            emit(Value::Object(opaque));
            return Ok(());
        }
        if !RELEASED_V3_EVENT_TYPES.contains(&kind.as_str()) {
            return refuse(format!("format v3 contains unknown event type {} at seq {source_seq}", quoted(event.get("type"))));
        }
        let remapped = self.remap_references(event, target_seq)?;
        self.mapping.push(target_seq);
        let source_seq_text = source_seq.to_string();
        let rewritten = map_event_messages(remapped, &mut |message| match object(message.get("source")) {
            Some(source) => Ok(rewrite_message_source(source, &source_seq_text, message.get("role"))?
                .map(|source| with(message, "source", Value::Object(source)))),
            None => Ok(None),
        })?;
        emit(Value::Object(migrate_event_content(lift_tool_result(rewritten)?)?));
        Ok(())
    }

    fn observe_restart(&mut self, event: &Object) -> Option<Value> {
        let kind = event_type(event);
        let data = data_object(event);
        let turn = data.and_then(|data| data.get("turn"));
        let previous = self.turn.as_ref().and_then(|turn| turn.as_f64());
        let interrupted = (kind == "turn/start"
            && !self.step_open
            && self.next_turn_spliced
            && previous.is_some_and(|previous| value::number(turn) == Some(previous + 1.0)))
        .then(|| self.turn.clone())
        .flatten();
        self.next_turn_spliced = kind == "agent/inbox/spliced"
            && data.is_some_and(|data| string(data.get("target")) == Some("next-turn"))
            && data.and_then(|data| data.get("inserted")).and_then(Value::as_array).is_some_and(|inserted| !inserted.is_empty());
        match kind {
            "turn/start" if turn.is_some_and(Value::is_number) => self.turn = turn.cloned(),
            "turn/end" => self.turn = None,
            "step/start" => self.step_open = true,
            "step/end" => self.step_open = false,
            _ => {}
        }
        interrupted
    }

    /// `remapV3References`: rewrite first-party local references to target positions.
    fn remap_references(&self, mut event: Object, seq: u64) -> Check<Object> {
        let source_seq = self.mapping.len() as u64;
        if seq == source_seq {
            return Ok(event);
        }
        let reference = |value: Option<&Value>| -> Check<Value> {
            let source = count(value, "V3 source event reference")?;
            match self.mapping.get(source as usize) {
                Some(target) if source < source_seq => Ok(Value::from(*target)),
                _ => fail("V3 reference must name an earlier source event"),
            }
        };
        let references = |value: Option<&Value>| -> Check<Value> {
            let Some(items) = value.and_then(Value::as_array) else { return fail("V3 event references must be an array") };
            items.iter().map(|item| reference(Some(item))).collect::<Check<Vec<_>>>().map(Value::Array)
        };
        let container = |value: Option<&Value>| -> Check<Object> {
            object(value).cloned().ok_or_else(|| SessionFormatError::invalid("V3 event reference container must be an object"))
        };
        let kind = event_type(&event).to_owned();
        let mut data = event.get("data").cloned();
        match kind.as_str() {
            "command/done" => {
                let mut source = container(data.as_ref())?;
                if source.contains_key("sourceEventSeq") {
                    let target = reference(source.get("sourceEventSeq"))?;
                    source.insert("sourceEventSeq".into(), target);
                }
                data = Some(Value::Object(source));
            }
            "compaction/summary" | "compaction/prune" => {
                let mut source = container(data.as_ref())?;
                let mut range = container(source.get("shadowedRange"))?;
                let start = reference(range.get("start"))?;
                let end = reference(range.get("end"))?;
                range.insert("start".into(), start);
                range.insert("end".into(), end);
                source.insert("shadowedRange".into(), Value::Object(range));
                let seqs = references(source.get("shadowedSeqs"))?;
                source.insert("shadowedSeqs".into(), seqs);
                data = Some(Value::Object(source));
            }
            "session/title" | "session/title-llm-request" => {
                let mut source = container(data.as_ref())?;
                let seqs = references(source.get("messageSeqs"))?;
                source.insert("messageSeqs".into(), seqs);
                data = Some(Value::Object(source));
            }
            "image/offload" => {
                let mut source = container(data.as_ref())?;
                let Some(targets) = source.get("targets").and_then(Value::as_array) else {
                    return fail("V3 image offload targets must be an array");
                };
                let mut mapped = Vec::with_capacity(targets.len());
                for target in targets {
                    let target = container(Some(target))?;
                    let seq = reference(target.get("seq"))?;
                    mapped.push(Value::Object(with(&target, "seq", seq)));
                }
                source.insert("targets".into(), Value::Array(mapped));
                data = Some(Value::Object(source));
            }
            _ => {}
        }
        let surface = event.get("surfaceOp").filter(|operation| operation.as_str() != Some("append"));
        let range = surface.map(|surface| container(Some(surface))).transpose()?;
        event.insert("seq".into(), Value::from(seq));
        if let Some(data) = data {
            event.insert("data".into(), data);
        }
        if event.contains_key("sourceEventSeqs") {
            let sources = references(event.get("sourceEventSeqs"))?;
            event.insert("sourceEventSeqs".into(), sources);
        }
        if let Some(mut range) = range {
            let start = reference(range.get("startSeq"))?;
            let end = reference(range.get("endSeq"))?;
            range.insert("startSeq".into(), start);
            range.insert("endSeq".into(), end);
            event.insert("surfaceOp".into(), Value::Object(range));
        }
        Ok(event)
    }

    /// Finish the stage: check the catalog and the delivery markers, then add a catalog entry
    /// for each historical child the parent's catalog lacks.
    /// @param children - the evidence of every child artifact whose header names this Session.
    /// @param emit - the consumer of generated catalog events.
    /// @returns the target inherited event count, or the stage failure.
    pub fn finish(&mut self, children: &[ChildSource], emit: &mut impl FnMut(Value)) -> Check<u64> {
        let cut = count(self.cut.map(Value::from).as_ref(), "V3 inherited event count")?;
        let source_cut = count(self.source_cut.map(Value::from).as_ref(), "V3 source inherited event count")?;
        // Catalog payloads belong to this Session only after the final inherited cut.
        let mut existing: Vec<Object> = Vec::with_capacity(self.catalogs.len());
        for data in &self.catalogs {
            let fact = catalog_fact(Some(data), "subagent/catalog")?;
            let id = string(fact.get("childId")).unwrap_or_default();
            if existing.iter().any(|known| string(known.get("childId")) == Some(id)) {
                return refuse(format!("duplicate catalog child {id}"));
            }
            existing.push(fact.clone());
        }
        if self.foreign_delivery_seq.is_some_and(|seq| !self.has_parent || seq >= source_cut) {
            return fail("current-generation delivery marker names the wrong Session");
        }
        let mut candidates: Vec<&ChildSource> = children.iter().collect();
        candidates.sort_by(|left, right| {
            left.child_created_at.cmp(&right.child_created_at).then_with(|| left.child_id.encode_utf16().cmp(right.child_id.encode_utf16()))
        });
        for source in candidates {
            let fact = child_catalog_fact(source)?;
            if let Some(known) = existing.iter().find(|known| string(known.get("childId")) == Some(source.child_id.as_str())) {
                let conflict = known.get("childCreatedAt").and_then(Value::as_f64) != Some(source.child_created_at as f64)
                    || fact
                        .as_ref()
                        .is_some_and(|fact| ["mode", "label"].iter().any(|key| !value::strict_eq(known.get(*key), fact.get(*key))));
                if conflict {
                    return refuse(format!("{} conflicts with its parent catalog", source.subject()));
                }
                continue;
            }
            let entry = fact.unwrap_or_else(|| {
                let mut entry = Object::new();
                entry.insert("version".into(), Value::from(1));
                entry.insert("childId".into(), Value::from(source.child_id.clone()));
                entry.insert("childCreatedAt".into(), Value::from(source.child_created_at));
                entry.insert("mode".into(), Value::from("unknown"));
                entry
            });
            existing.push(entry.clone());
            let mut event = Object::new();
            event.insert("type".into(), Value::from("subagent/catalog"));
            event.insert("seq".into(), Value::from(self.next_seq));
            event.insert("time".into(), self.time.clone());
            event.insert("data".into(), Value::Object(entry));
            self.next_seq += 1;
            emit(Value::Object(event));
        }
        Ok(cut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsh_session_format_v2_to_v3::decode_v3_header;
    use serde_json::json;

    fn stage() -> V3ToV4Stage {
        let header = json!({"type":"session","version":3,"id":"s","createdAt":1,"cwd":"/w","isSeeded":false,"delegationDepth":0});
        V3ToV4Stage::new(&decode_v3_header(&header).unwrap())
    }

    fn run(events: &[Value]) -> Check<Vec<Value>> {
        let mut stage = stage();
        let mut out = Vec::new();
        for event in events {
            stage.transform_event(event.clone(), &mut |event| out.push(event))?;
        }
        stage.finish(&[], &mut |event| out.push(event))?;
        Ok(out)
    }

    #[test]
    fn inserts_an_interrupted_closer_and_remaps_later_references() {
        let events = [
            json!({"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}),
            json!({"type":"agent/inbox/spliced","seq":1,"time":2,"data":{"target":"next-turn","inserted":[{"id":"u","role":"user","source":{"kind":"user"},"content":[]}]}}),
            json!({"type":"turn/start","seq":2,"time":3,"data":{"turn":2}}),
            json!({"type":"session/title","seq":3,"time":4,"data":{"title":"t","messageSeqs":[1],"source":"x"}}),
        ];
        let out = run(&events).unwrap();
        assert_eq!(out.len(), 5);
        assert_eq!(out[2], json!({"type":"turn/end","seq":2,"time":3,"data":{"turn":1,"reason":{"kind":"interrupted"}}}));
        assert_eq!(out[4]["seq"], 4);
        assert_eq!(out[4]["data"]["messageSeqs"], json!([1]));
    }

    #[test]
    fn lifts_tool_results_and_renames_plugin_sources() {
        let result = json!({"type":"tool/result","seq":0,"time":1,"surfaceOp":"append","data":{"message":{
            "id":"r","role":"user","source":{"kind":"tool","callId":"c"},
            "content":[{"type":"tool-result","toolCallId":"c","content":[{"type":"widget"}],"isError":false,"extra":1}]}}});
        let system = json!({"type":"system/message","seq":1,"time":1,"surfaceOp":"append","data":{"turn":1,"step":1,"message":{
            "id":"m","role":"system","source":{"kind":"plugin","plugin":"@deepseek-ai/dsh-system-prompt"},"content":[]}}});
        let out = run(&[result, system]).unwrap();
        assert_eq!(
            out[0]["data"]["message"],
            json!({"role":"tool","source":{"kind":"tool","callId":"c"},"toolCallId":"c","content":[{"type":"plugin:widget"}],"isError":false,"id":"r","plugin:result:extra":1})
        );
        assert_eq!(out[1]["data"]["message"]["source"], json!({"kind":"system-prompt"}));
    }

    #[test]
    fn namespaces_opaque_events_and_refuses_unknown_required_ones() {
        let opaque = json!({"type":"vendor/thing","seq":0,"time":1,"ignorable":true,"data":{}});
        assert_eq!(run(&[opaque]).unwrap()[0]["type"], "plugin:vendor/thing");
        let required = json!({"type":"vendor/thing","seq":0,"time":1,"data":{}});
        assert!(run(&[required]).unwrap_err().unsupported);
    }
}
