//! Released V3 Session reader rules.
//!
//! Port of the read side of `packages/session/session-format-v2-to-v3`: the V3 physical header
//! (`releasedV3SessionFormatCodec.decodeHeader` over the released V2 header codec), structural row
//! admission (`assertV3RowAdmission`), canonical event validation (`assertV3Event`), and the V3
//! decoder with its recovery policy over the released V2 row decoder, which also reads V2
//! artifacts (`releasedV2SessionFormatCodec` of `session-format-v1-to-v2`). [`migration`] holds
//! the V2 → V3 stage; [`restore`] holds the released V2 and V3 artifact restores that the
//! historical catalog runs on a child artifact.

pub use dsh_session_format::value;
pub mod migration;
pub mod restore;

use dsh_session::format_error::SessionFormatError;
use dsh_session_format_v0_to_v1::payload;
use serde_json::Value;
use value::{count, fail, keys, object, record, refuse, safe_integer, string, Check, Object};

/// Surface event types of the released V3 vocabulary.
pub const SURFACE_TYPES: [&str; 4] = ["system/message", "user/message", "assistant/message", "tool/result"];

/// Required and optional payload members of one released V2 event type
/// (`RELEASED_V2_EVENT_DISPOSITIONS`).
pub(crate) type Disposition = (&'static [&'static str], &'static [&'static str]);

/// The released V2 payload disposition of an event type: the V0 inventory without
/// `assistant/chunk`, plus `assistant/attempt`, with the V2 `assistant/message`,
/// `session-log-deepseek/delivery-accepted`, and `session/end-seed` members.
/// @param event_type - the event type.
/// @returns the disposition, or `None` for an unclassified type.
pub(crate) fn v2_disposition(event_type: &str) -> Option<Disposition> {
    Some(match event_type {
        "agent-preset/selected" => (&["agentPreset"], &[]),
        "agent/inbox/spliced" => (&["target", "start", "inserted"], &["removedCount", "outcome"]),
        "approval/asked" => (&["id", "toolName"], &["callId", "reason"]),
        "approval/decided" => (&["id", "outcome"], &[]),
        "approval/policy" => (&["policy"], &["source"]),
        "assistant/attempt" => (&["turn", "step", "stream"], &[]),
        "assistant/message" => (&["turn", "step", "message", "stream"], &["usage", "interrupted"]),
        "command/done" => (&["commandId", "kind"], &["text", "sourceEventSeq"]),
        "command/run" => (&["commandId", "name", "source"], &["args"]),
        "compaction/end" => (&["compactionId", "turn"], &["sourceCommandId", "error"]),
        "compaction/prune" => (&["shadowedRange", "shadowedSeqs", "shadowedTokenCount"], &[]),
        "compaction/start" => (&["compactionId", "turn"], &["sourceCommandId"]),
        "compaction/summary" => (
            &["compactionId", "summary", "shadowedRange", "shadowedSeqs", "shadowedTokenCount", "provider", "model"],
            &["sourceCommandId", "maxTokens", "usage", "rawOutput", "llmStreamCall"],
        ),
        "feedback/record" => (&["text"], &[]),
        "goal/change" => (&["kind", "version", "operation"], &["goal", "roundsStarted", "createdAt", "updatedAt", "cleared", "clearedAt"]),
        "hook/invoked" => (&["turn", "point", "dialect", "handlerId"], &["matcher"]),
        "hook/result" => (&["turn", "point", "handlerId", "decision", "durationMs"], &["exitCode", "stderrSummary"]),
        "llm/retry" => (&["retryId", "turn", "step", "provider", "mode", "policyKey", "retry", "delayMs", "failure"], &["maxRetries"]),
        "llm/retry-started" => (&["retryId", "turn", "step", "retry"], &[]),
        "model/selection" => (&["provider", "model"], &["reasoningEffort"]),
        "permission/preset" => (&["preset"], &[]),
        "plan/mode" => (&["active"], &[]),
        "request/context" => (&["provider", "model"], &["contextWindow"]),
        "request/header" => (&["header", "reason"], &["startsSeries"]),
        "sandbox/mode" => (&["mode"], &["source"]),
        "schedule/change" => (&["version", "operation"], &["schedule", "id", "acceptedAt"]),
        "session-log-deepseek/delivery-accepted" => (&["sessionId", "throughSeq"], &["sessionFormatVersion"]),
        "session/end-seed" => (&[], &["inherited"]),
        "session/title" => (&["title", "messageSeqs", "source"], &[]),
        "session/title-llm-request" => (&["titleProvider", "messageSeqs", "route", "system", "messages", "maxTokens"], &[]),
        "step/end" => (&["turn", "step"], &[]),
        "step/start" => (&["turn", "step"], &[]),
        "subagent/descriptor" => {
            (&["version", "provider"], &["mode", "label", "agentProvider", "agentModel", "agentReasoningEffort", "persona", "toolFilter"])
        }
        "subagent/model-selection-policy" => (&["allowedModels"], &[]),
        "team/member" => (&["version", "teamId", "member"], &[]),
        "team/message/delivered" => (&["version", "teamId", "messageId", "targetId"], &[]),
        "team/message/queued" => (&["version", "teamId", "message"], &[]),
        "team/task" => (&["version", "teamId", "task"], &[]),
        "todo/write" => (&["todos"], &[]),
        "tool-workflow/agent-end" => (&["runId", "seq", "outcome"], &[]),
        "tool-workflow/agent-start" => (&["runId", "seq", "label", "childId"], &["phase"]),
        "tool-workflow/run-end" => (&["runId", "stopReason"], &[]),
        "tool-workflow/run-start" => (&["runId", "name"], &[]),
        "tool/call" => (&["turn", "step", "callId", "name", "arguments"], &[]),
        "tool/code-dispatch" => (&["rootCallId", "parentCallId", "subCallId", "name", "arguments", "isError", "content"], &[]),
        "tool/code-dispatch-start" => (&["rootCallId", "parentCallId", "subCallId", "name", "arguments"], &[]),
        "tool/result" => (&["turn", "step", "message"], &["error", "meta"]),
        "turn/end" => (&["turn", "reason"], &[]),
        "turn/start" => (&["turn"], &[]),
        "user/message" => (&["role", "id", "content", "source"], &[]),
        "web/deepseek-search-llm-request" => (&["endpoint", "apiVersion", "body"], &[]),
        _ => return None,
    })
}

fn is_surface(event_type: &str) -> bool {
    SURFACE_TYPES.contains(&event_type)
}

fn has_v2_disposition(event_type: &str) -> bool {
    v2_disposition(event_type).is_some()
}

/// A decoded V2 or V3 header, before promotion to V4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasedHeader {
    /// The logical header fields: `version` and the released optional fields that are present.
    pub fields: Object,
    /// `isSeeded`.
    pub is_seeded: bool,
}

/// `releasedV3SessionFormatCodec.decodeHeader`: the released V2 physical header rules with
/// version 3.
/// @param value - the parsed physical header line.
/// @returns the logical header, or the violation.
pub fn decode_v3_header(value: &Value) -> Check<ReleasedHeader> {
    if !value.as_object().is_some_and(|header| value::number(header.get("version")) == Some(3.0)) {
        return fail("expected format v3 physical Session header");
    }
    decode_released_header(value, 3)
}

/// `releasedV2SessionFormatCodec.decodeHeader`.
/// @param value - the parsed physical header line.
/// @returns the logical header, or the violation.
pub fn decode_v2_header(value: &Value) -> Check<ReleasedHeader> {
    decode_released_header(value, 2)
}

/// The released V2 physical header rules; `version` is the generation the header must name.
fn decode_released_header(value: &Value, version: u32) -> Check<ReleasedHeader> {
    let label = "released v2 physical header";
    if !value::is_lossless_json(value) {
        return fail(format!("{label} is not lossless JSON"));
    }
    let Some(header) = value.as_object() else { return fail(format!("{label} must be an object")) };
    let required = ["type", "version", "id", "createdAt", "isSeeded", "delegationDepth"];
    let optional = ["cwd", "parentSession", "origin", "agentPreset"];
    if let Some(missing) = required.iter().find(|key| !header.contains_key(**key)) {
        return fail(format!("{label} lacks {missing}"));
    }
    if let Some(unexpected) = header.keys().find(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str())) {
        return fail(format!("{label} has unexpected field {unexpected}"));
    }
    if string(header.get("type")) != Some("session") || value::number(header.get("version")) != Some(f64::from(version)) {
        return fail("expected released v2 physical Session header");
    }
    if string(header.get("id")).is_none() {
        return fail("released v2 header id must be a string");
    }
    count(header.get("createdAt"), "released v2 header createdAt")?;
    count(header.get("delegationDepth"), "released v2 header delegationDepth")?;
    let Some(is_seeded) = header.get("isSeeded").and_then(Value::as_bool) else {
        return fail("released v2 header isSeeded must be boolean");
    };
    for key in ["cwd", "parentSession", "agentPreset"] {
        if header.get(key).is_some_and(|value| !value.is_string()) {
            return fail(format!("released v2 header {key} must be a string"));
        }
    }
    if header.get("origin").is_some_and(|origin| origin.as_str() != Some("subagent")) {
        return fail("released v2 header origin must be \"subagent\"");
    }
    if string(header.get("cwd")).is_some_and(|cwd| !std::path::Path::new(cwd).is_absolute()) {
        return fail("format v2 header cwd must be absolute");
    }
    let mut fields = Object::new();
    fields.insert("version".into(), Value::from(version));
    for key in ["id", "createdAt", "cwd", "parentSession", "isSeeded", "origin", "delegationDepth", "agentPreset"] {
        if let Some(field) = header.get(key) {
            fields.insert(key.into(), field.clone());
        }
    }
    Ok(ReleasedHeader { fields, is_seeded })
}

/// `assertV3EventAdmission`: refuse a required retired code-dispatch event.
fn assert_event_admission(row: &Object) -> Check {
    let event_type = string(row.get("type"));
    if matches!(event_type, Some("tool/code-dispatch-start" | "tool/code-dispatch")) && row.get("ignorable") != Some(&Value::Bool(true)) {
        let seq = value::js_text(row.get("seq"));
        return refuse(format!("format v3 contains unknown event type {} at seq {seq}", value::quoted(row.get("type"))));
    }
    Ok(())
}

fn assert_system(data: &Object) -> Check {
    keys(data, &["turn", "step", "message"], &[], "system/message data")?;
    for coordinate in ["turn", "step"] {
        if count(data.get(coordinate), coordinate)? == 0 {
            return fail(format!("{coordinate} must be positive"));
        }
    }
    let message = record(data.get("message"), "system message")?;
    keys(message, &["id", "role", "source", "content"], &[], "system message")?;
    if string(message.get("id")).is_none_or(str::is_empty) || string(message.get("role")) != Some("system") {
        return fail("system message requires an id and system role");
    }
    let source = record(message.get("source"), "system source")?;
    if string(source.get("kind")) != Some("plugin") || string(source.get("plugin")).is_none_or(str::is_empty) {
        return fail("system message requires plugin source");
    }
    let mut user = message.clone();
    user.insert("role".into(), Value::from("user"));
    payload::assert_released_payload_semantics("user/message", 0, Some(&Value::Object(user)), 3)
}

/// `assertV3StructuralRow`: structural payload rules checked even beyond a recoverable row failure.
fn assert_structural_row(row: &Object) -> Check {
    match string(row.get("type")) {
        Some("request/header") => {
            let data = record(row.get("data"), "request/header data")?;
            if record(data.get("header"), "request header")?.contains_key("system") {
                return refuse("format v3 request/header rejects retired header.system");
            }
            Ok(())
        }
        Some("system/message") => assert_system(record(row.get("data"), "system/message data")?),
        _ => Ok(()),
    }
}

/// `assertV3RowAdmission`: structural and admission rules on a parsed physical row, before
/// framing and source-range decoding.
/// @param row - the parsed row.
/// @returns `Ok`, or the refusal.
pub fn assert_v3_row_admission(row: &Value) -> Check {
    let Some(row) = row.as_object() else { return Ok(()) };
    assert_structural_row(row)?;
    assert_event_admission(row)
}

/// `assertV3Event` without installed extra vocabulary: envelope, surface metadata, structural,
/// and canonical payload rules of one decoded event.
/// @param event - the logical event, `sourceEventSeqs` already decoded.
/// @returns `Ok`, or the violation.
pub fn assert_v3_event(event: &Object) -> Check {
    assert_v3_event_known(event, &[])
}

/// `assertV3Event` with installed vocabulary: an event type in `known_event_types` is a
/// log event, which admits only `ignorable` beyond the envelope.
/// @param event - the logical event, `sourceEventSeqs` already decoded.
/// @param known_event_types - event types understood by the installed Session package.
/// @returns `Ok`, or the violation.
pub fn assert_v3_event_known(event: &Object, known_event_types: &[&str]) -> Check {
    let event_type = string(event.get("type")).unwrap_or_default();
    let subject = format!("format v3 {} at seq {}", value::js_text(event.get("type")), value::js_text(event.get("seq")));
    let obsolete = matches!(event_type, "tool/code-dispatch-start" | "tool/code-dispatch");
    let known = !obsolete
        && (is_surface(event_type)
            || has_v2_disposition(event_type)
            || matches!(event_type, "tool/ptc-dispatch-start" | "tool/ptc-dispatch" | "feedback/message-put" | "feedback/message-delete")
            || known_event_types.contains(&event_type));
    let surface_fields: &[&str] =
        if is_surface(event_type) || !known { &["ignorable", "surfaceOp", "sourceEventSeqs"] } else { &["ignorable"] };
    keys(event, &["type", "seq", "time", "data"], surface_fields, &subject)?;
    if !event.get("type").is_some_and(Value::is_string) {
        return fail(format!("{subject} type must be a string"));
    }
    let seq = count(event.get("seq"), format!("{subject} seq"))?;
    safe_integer(event.get("time"), format!("{subject} time"))?;
    if event.get("ignorable").is_some_and(|ignorable| ignorable != &Value::Bool(true)) {
        return fail(format!("{subject} ignorable must be true when present"));
    }
    if is_surface(event_type) {
        let Some(operation) = event.get("surfaceOp") else { return fail(format!("{subject} requires a surfaceOp marker")) };
        if operation.as_str() != Some("append") {
            let replace = record(Some(operation), format!("{subject} surfaceOp"))?;
            if replace.len() != 3
                || string(replace.get("op")) != Some("replace")
                || !replace.contains_key("startSeq")
                || !replace.contains_key("endSeq")
            {
                return fail(format!("{subject} requires exact replace fields op/startSeq/endSeq"));
            }
            for key in ["startSeq", "endSeq"] {
                if count(replace.get(key), format!("{subject} surfaceOp {key}"))? >= seq {
                    return fail(format!("{subject} replacement endpoints must reference earlier events"));
                }
            }
        }
        let sources = event.get("sourceEventSeqs");
        if event_type == "assistant/message" && sources.is_some() {
            return fail(format!("{subject} embeds its stream and cannot carry sourceEventSeqs"));
        }
        if let Some(sources) = sources {
            let Some(sources) = sources.as_array().filter(|sources| !sources.is_empty()) else {
                return fail(format!("{subject} sourceEventSeqs must be a non-empty array"));
            };
            let mut seen = Vec::with_capacity(sources.len());
            for source in sources {
                let source = count(Some(source), format!("{subject} sourceEventSeqs member"))?;
                if source >= seq || seen.contains(&source) {
                    return fail(format!("{subject} sourceEventSeqs must be unique earlier seqs"));
                }
                seen.push(source);
            }
        }
    }
    assert_structural_row(event)?;
    assert_canonical_payload(event, event_type, &subject)
}

fn assert_canonical_payload(event: &Object, event_type: &str, subject: &str) -> Check {
    if event_type == "request/header" {
        let data = record(event.get("data"), format!("{subject} data"))?;
        let header = record(data.get("header"), format!("{subject} header"))?;
        let empty_tools = header.get("tools").and_then(Value::as_array).is_some_and(Vec::is_empty);
        let empty_defaults = object(header.get("adapterDefaults")).is_some_and(Object::is_empty);
        if empty_tools || empty_defaults {
            return fail(format!("{subject} empty optional header fields must be omitted"));
        }
    }
    if event_type != "tool/result" {
        return Ok(());
    }
    let data = record(event.get("data"), format!("{subject} data"))?;
    if !data.contains_key("error") {
        return Ok(());
    }
    let message = record(data.get("message"), format!("{subject} message"))?;
    let content = message.get("content").and_then(Value::as_array);
    let wrapper = content.filter(|content| content.len() == 1).and_then(|content| content[0].as_object());
    let valid = wrapper
        .is_some_and(|wrapper| string(wrapper.get("type")) == Some("tool-result") && wrapper.get("isError") == Some(&Value::Bool(true)));
    if !valid {
        return fail(format!("{subject} carries error metadata for a non-error tool result"));
    }
    Ok(())
}

/// `decodeEvent` of the released V2 codec: envelope keys, type, time, `ignorable`, and the
/// logical `sourceEventSeqs`.
fn decode_v2_event(row: Value, row_index: usize) -> Check<Value> {
    let Value::Object(mut record) = row else { return fail(format!("released v2 row {row_index} must be an object")) };
    for key in ["type", "seq", "time", "data"] {
        if !record.contains_key(key) {
            return fail(format!("released v2 row {row_index} lacks required field {key}"));
        }
    }
    let allowed = ["type", "seq", "time", "data", "ignorable", "sourceEventSeqs", "surfaceOp"];
    if let Some(unexpected) = record.keys().find(|key| !allowed.contains(&key.as_str())) {
        return fail(format!("released v2 row {row_index} has unexpected field {unexpected}"));
    }
    if !record.get("type").is_some_and(Value::is_string) {
        return fail(format!("released v2 row {row_index} type must be a string"));
    }
    safe_integer(record.get("time"), format!("released v2 row {row_index} time"))?;
    if record.get("ignorable").is_some_and(|ignorable| ignorable != &Value::Bool(true)) {
        return fail(format!("released v2 row {row_index} ignorable must be true when present"));
    }
    if let Some(physical) = record.get("sourceEventSeqs") {
        let seq = count(record.get("seq"), format!("released v2 row {row_index} seq"))?;
        let logical = decode_seq_ranges(physical, seq)?;
        record.insert("sourceEventSeqs".into(), Value::from(logical));
    }
    Ok(Value::Object(record))
}

/// `decodeSeqRanges` of the released V2 codec: expand `[start, end]` ranges of earlier seqs.
fn decode_seq_ranges(value: &Value, max_entries: u64) -> Check<Vec<u64>> {
    let Some(entries) = value.as_array() else { return fail("sourceEventSeqs must be an array") };
    let mut output: Vec<u64> = Vec::new();
    let mut has_range = false;
    for entry in entries {
        let Some(range) = entry.as_array() else {
            output.push(count(Some(entry), "sourceEventSeqs member")?);
            continue;
        };
        if range.len() != 2 {
            return fail("sourceEventSeqs range must be a [start, end] pair");
        }
        let start = count(range.first(), "sourceEventSeqs range start")?;
        let end = count(range.get(1), "sourceEventSeqs range end")?;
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

/// How a decoder treats an invalid row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// Every invalid row fails the read.
    Strict,
    /// An invalid row ends the readable prefix unless a later `turn/end` follows it.
    Recoverable,
}

/// The released row decoder: `releasedV2SessionFormatCodec.createDecoder`, and for a V3 artifact
/// `releasedV3SessionFormatCodec.createDecoder`, which adds V3 admission and its own recovery layer.
#[derive(Debug)]
pub struct ReleasedDecoder {
    recovery: Recovery,
    v3: bool,
    is_seeded: bool,
    row_index: usize,
    event_count: u64,
    v2_inherited: Option<u64>,
    v2_issue: Option<SessionFormatError>,
    v3_issue: Option<SessionFormatError>,
    accepted_inherited: Option<u64>,
}

impl ReleasedDecoder {
    /// Start decoding the rows after a header.
    /// @param header - the decoded header; its version selects the V2 or V3 rules.
    /// @param recovery - row recovery policy.
    /// @returns the decoder.
    pub fn new(header: &ReleasedHeader, recovery: Recovery) -> Self {
        Self {
            recovery,
            v3: value::number(header.fields.get("version")) == Some(3.0),
            is_seeded: header.is_seeded,
            row_index: 0,
            event_count: 0,
            v2_inherited: None,
            v2_issue: None,
            v3_issue: None,
            accepted_inherited: None,
        }
    }

    /// Decode one parsed physical row and pass each accepted event to `emit`.
    /// @param row - the parsed row.
    /// @param emit - the consumer of accepted logical events; its errors propagate unchanged.
    /// @returns `Ok`, or the error that fails the read.
    pub fn decode_row(&mut self, mut row: Value, emit: &mut impl FnMut(Value) -> Check) -> Check {
        value::normalize(&mut row);
        if self.v3 {
            assert_v3_row_admission(&row)?;
        }
        let index = self.row_index;
        self.row_index += 1;
        let event = match decode_v2_event(row, index) {
            Ok(event) => event,
            Err(error) => {
                if self.recovery == Recovery::Strict {
                    return Err(error);
                }
                self.v2_issue.get_or_insert(error);
                return Ok(());
            }
        };
        let is_turn_end = event.get("type").and_then(Value::as_str) == Some("turn/end");
        if let Some(issue) = &self.v2_issue {
            return if is_turn_end { Err(issue.clone()) } else { Ok(()) };
        }
        if !event.get("seq").is_some_and(|seq| value::number(Some(seq)) == Some(self.event_count as f64)) {
            let seq = value::js_text(event.get("seq"));
            let gap =
                SessionFormatError::invalid(format!("released v2 row {index} has seq gap (expected {}, got {seq})", self.event_count));
            if self.recovery == Recovery::Strict || is_turn_end {
                return Err(gap);
            }
            self.v2_issue = Some(gap);
            return Ok(());
        }
        self.event_count += 1;
        let seq = self.event_count - 1;
        let end_seed = event.get("type").and_then(Value::as_str) == Some("session/end-seed");
        if end_seed {
            let data = record(event.get("data"), format!("session/end-seed {seq} data"))?;
            if data.get("inherited") == Some(&Value::Bool(true)) {
                self.v2_inherited = Some(seq);
            }
        }
        if !self.v3 {
            return emit(event);
        }
        let Value::Object(event) = event else { unreachable!("decode_v2_event returns an object") };
        assert_event_admission(&event)?;
        if self.v3_issue.is_none() {
            if let Err(invalid) = assert_v3_event(&event) {
                if self.recovery == Recovery::Strict {
                    return Err(invalid);
                }
                self.v3_issue = Some(invalid);
            }
        }
        if let Some(issue) = &self.v3_issue {
            return if is_turn_end { Err(issue.clone()) } else { Ok(()) };
        }
        if end_seed && object(event.get("data")).is_some_and(|data| data.get("inherited") == Some(&Value::Bool(true))) {
            self.accepted_inherited = Some(seq);
        }
        emit(Value::Object(event))
    }

    /// Finish decoding.
    /// @returns the inherited event count, or the seeded-marker violation.
    pub fn finish(&self) -> Check<u64> {
        let (inherited, label) = match self.v3_issue {
            None => (self.v2_inherited, "released v2"),
            Some(_) => (self.accepted_inherited, "format v3"),
        };
        match (self.is_seeded, inherited) {
            (true, None) if self.v3_issue.is_none() => fail("released v2 seeded Session lacks an inherited end-seed marker"),
            (true, None) => fail("format v3 seeded Session lacks an accepted inherited end-seed marker"),
            (false, Some(_)) => fail(format!("{label} unseeded Session contains an inherited end-seed marker")),
            (_, cut) => Ok(cut.unwrap_or(0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    fn header(seeded: bool) -> ReleasedHeader {
        decode_v3_header(&parse(&format!(
            r#"{{"type":"session","version":3,"id":"s","createdAt":1,"cwd":"/w","isSeeded":{seeded},"delegationDepth":0}}"#
        )))
        .unwrap()
    }

    fn decode(rows: &[&str], recovery: Recovery) -> Check<(Vec<Value>, u64)> {
        let mut decoder = ReleasedDecoder::new(&header(false), recovery);
        let mut events = Vec::new();
        for row in rows {
            decoder.decode_row(parse(row), &mut |event| {
                events.push(event);
                Ok(())
            })?;
        }
        Ok((events, decoder.finish()?))
    }

    const USER: &str = r#"{"type":"user/message","seq":1,"time":2,"surfaceOp":"append","data":{"id":"u","role":"user","source":{"kind":"user"},"content":[]}}"#;

    #[test]
    fn headers_follow_the_released_v2_rules() {
        assert!(header(true).is_seeded);
        assert!(decode_v3_header(&parse(
            r#"{"type":"session","version":3,"id":"s","createdAt":1,"isSeeded":false,"delegationDepth":0,"origin":"side"}"#
        ))
        .is_err());
        assert!(decode_v3_header(&parse(r#"{"type":"session","version":4,"id":"s","createdAt":1,"isSeeded":false,"delegationDepth":0}"#))
            .is_err());
    }

    #[test]
    fn decodes_dense_rows_and_ranges() {
        let rows = [r#"{"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}"#, USER];
        let (events, cut) = decode(&rows, Recovery::Recoverable).unwrap();
        assert_eq!((events.len(), cut), (2, 0));
        let ranged = r#"{"type":"user/message","seq":3,"time":2,"surfaceOp":"append","sourceEventSeqs":[[0,2]],"data":{}}"#;
        let decoded = decode_v2_event(parse(ranged), 3).unwrap();
        assert_eq!(decoded["sourceEventSeqs"], parse("[0,1,2]"));
    }

    #[test]
    fn a_later_turn_end_fails_a_recoverable_issue() {
        let bad = r#"{"type":"turn/start","seq":5,"time":1,"data":{"turn":1}}"#;
        let end = r#"{"type":"turn/end","seq":1,"time":1,"data":{"turn":1,"reason":{"kind":"done"}}}"#;
        assert_eq!(decode(&[bad], Recovery::Recoverable).unwrap().0.len(), 0);
        assert!(decode(&[bad, end], Recovery::Recoverable).is_err());
        assert!(decode(&[bad], Recovery::Strict).is_err());
    }

    #[test]
    fn admission_refuses_retired_syntax() {
        let header_system = r#"{"type":"request/header","seq":0,"time":1,"data":{"header":{"system":"x"}}}"#;
        assert!(decode(&[header_system], Recovery::Recoverable).unwrap_err().unsupported);
        let dispatch = r#"{"type":"tool/code-dispatch","seq":0,"time":1,"data":{}}"#;
        assert!(decode(&[dispatch], Recovery::Recoverable).unwrap_err().unsupported);
    }

    #[test]
    fn v3_events_need_surface_markers_and_canonical_payloads() {
        let without_op = USER.replace(r#""surfaceOp":"append","#, "");
        assert_eq!(decode(&[&without_op], Recovery::Recoverable).unwrap().0.len(), 0);
        let event = parse(
            r#"{"type":"tool/result","seq":3,"time":1,"surfaceOp":"append","data":{"error":{},"message":{"content":[{"type":"text","text":""}]}}}"#,
        );
        assert!(assert_v3_event(event.as_object().unwrap()).is_err());
        let system = parse(
            r#"{"type":"system/message","seq":0,"time":1,"surfaceOp":"append","data":{"turn":1,"step":1,"message":{"id":"m","role":"system","source":{"kind":"plugin","plugin":"@deepseek-ai/dsh-system-prompt"},"content":[{"type":"text","text":"x"}]}}}"#,
        );
        assert_eq!(assert_v3_event(system.as_object().unwrap()), Ok(()));
    }
}
