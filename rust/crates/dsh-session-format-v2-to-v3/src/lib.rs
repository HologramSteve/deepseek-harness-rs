//! Released V3 Session reader rules.
//!
//! Port of the read side of `packages/session/session-format-v2-to-v3`: the V3 physical header
//! (`releasedV3SessionFormatCodec.decodeHeader` over the released V2 header codec), structural row
//! admission (`assertV3RowAdmission`), canonical event validation (`assertV3Event`), and the V3
//! decoder with its recovery policy over the released V2 row decoder. The V2 → V3 migration and
//! V3 artifact restoration are not ported: a V3 log is read only to migrate it to V4.

mod frozen;
pub mod value;

use dsh_session::format_error::SessionFormatError;
use serde_json::Value;
use value::{count, fail, keys, object, record, refuse, safe_integer, string, Check, Object};

/// Surface event types of the released V3 vocabulary.
pub const SURFACE_TYPES: [&str; 4] = ["system/message", "user/message", "assistant/message", "tool/result"];

/// Event types with a released V2 payload disposition: the V0 inventory without
/// `assistant/chunk`, plus `assistant/attempt`.
const RELEASED_V2_TYPES: [&str; 51] = [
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
    "feedback/record",
    "goal/change",
    "hook/invoked",
    "hook/result",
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
    "subagent/descriptor",
    "subagent/model-selection-policy",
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
    "tool/code-dispatch",
    "tool/code-dispatch-start",
    "tool/result",
    "turn/end",
    "turn/start",
    "user/message",
    "web/deepseek-search-llm-request",
];

fn is_surface(event_type: &str) -> bool {
    SURFACE_TYPES.contains(&event_type)
}

fn has_v2_disposition(event_type: &str) -> bool {
    RELEASED_V2_TYPES.contains(&event_type)
}

/// A decoded V3 header, before promotion to V4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V3Header {
    /// The logical header fields: `version` 3 and the released optional fields that are present.
    pub fields: Object,
    /// `isSeeded`.
    pub is_seeded: bool,
}

/// `releasedV3SessionFormatCodec.decodeHeader`: the released V2 physical header rules with
/// version 3.
/// @param value - the parsed physical header line.
/// @returns the logical header, or the violation.
pub fn decode_v3_header(value: &Value) -> Check<V3Header> {
    let Some(header) = value.as_object().filter(|header| value::number(header.get("version")) == Some(3.0)) else {
        return fail("expected format v3 physical Session header");
    };
    let label = "released v2 physical header";
    let required = ["type", "version", "id", "createdAt", "isSeeded", "delegationDepth"];
    let optional = ["cwd", "parentSession", "origin", "agentPreset"];
    if let Some(missing) = required.iter().find(|key| !header.contains_key(**key)) {
        return fail(format!("{label} lacks {missing}"));
    }
    if let Some(unexpected) = header.keys().find(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str())) {
        return fail(format!("{label} has unexpected field {unexpected}"));
    }
    if string(header.get("type")) != Some("session") {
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
    fields.insert("version".into(), Value::from(3));
    for key in ["id", "createdAt", "cwd", "parentSession", "isSeeded", "origin", "delegationDepth", "agentPreset"] {
        if let Some(field) = header.get(key) {
            fields.insert(key.into(), field.clone());
        }
    }
    Ok(V3Header { fields, is_seeded })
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
    frozen::plugin_user_message(&user, "user/message 0 data")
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
    let event_type = string(event.get("type")).unwrap_or_default();
    let subject = format!("format v3 {} at seq {}", value::js_text(event.get("type")), value::js_text(event.get("seq")));
    let obsolete = matches!(event_type, "tool/code-dispatch-start" | "tool/code-dispatch");
    let known = !obsolete
        && (is_surface(event_type)
            || has_v2_disposition(event_type)
            || matches!(event_type, "tool/ptc-dispatch-start" | "tool/ptc-dispatch" | "feedback/message-put" | "feedback/message-delete"));
    let surface_fields: &[&str] =
        if is_surface(event_type) || !known { &["ignorable", "surfaceOp", "sourceEventSeqs"] } else { &["ignorable"] };
    keys(event, &["type", "seq", "time", "data"], surface_fields, &subject)?;
    if !event.get("type").is_some_and(Value::is_string) {
        return fail(format!("{subject} type must be a string"));
    }
    let seq = count(event.get("seq"), &format!("{subject} seq"))?;
    safe_integer(event.get("time"), &format!("{subject} time"))?;
    if event.get("ignorable").is_some_and(|ignorable| ignorable != &Value::Bool(true)) {
        return fail(format!("{subject} ignorable must be true when present"));
    }
    if is_surface(event_type) {
        let Some(operation) = event.get("surfaceOp") else { return fail(format!("{subject} requires a surfaceOp marker")) };
        if operation.as_str() != Some("append") {
            let replace = record(Some(operation), &format!("{subject} surfaceOp"))?;
            if replace.len() != 3
                || string(replace.get("op")) != Some("replace")
                || !replace.contains_key("startSeq")
                || !replace.contains_key("endSeq")
            {
                return fail(format!("{subject} requires exact replace fields op/startSeq/endSeq"));
            }
            for key in ["startSeq", "endSeq"] {
                if count(replace.get(key), &format!("{subject} surfaceOp {key}"))? >= seq {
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
                let source = count(Some(source), &format!("{subject} sourceEventSeqs member"))?;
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
        let data = record(event.get("data"), &format!("{subject} data"))?;
        let header = record(data.get("header"), &format!("{subject} header"))?;
        let empty_tools = header.get("tools").and_then(Value::as_array).is_some_and(Vec::is_empty);
        let empty_defaults = object(header.get("adapterDefaults")).is_some_and(Object::is_empty);
        if empty_tools || empty_defaults {
            return fail(format!("{subject} empty optional header fields must be omitted"));
        }
    }
    if event_type != "tool/result" {
        return Ok(());
    }
    let data = record(event.get("data"), &format!("{subject} data"))?;
    if !data.contains_key("error") {
        return Ok(());
    }
    let message = record(data.get("message"), &format!("{subject} message"))?;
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
    safe_integer(record.get("time"), &format!("released v2 row {row_index} time"))?;
    if record.get("ignorable").is_some_and(|ignorable| ignorable != &Value::Bool(true)) {
        return fail(format!("released v2 row {row_index} ignorable must be true when present"));
    }
    if let Some(physical) = record.get("sourceEventSeqs") {
        let seq = count(record.get("seq"), &format!("released v2 row {row_index} seq"))?;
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

/// The released V3 decoder: V3 admission over the released V2 row decoder, with both recovery
/// layers. Port of `releasedV3SessionFormatCodec.createDecoder`.
#[derive(Debug)]
pub struct V3Decoder {
    recovery: Recovery,
    is_seeded: bool,
    row_index: usize,
    event_count: u64,
    v2_inherited: Option<u64>,
    v2_issue: Option<SessionFormatError>,
    v3_issue: Option<SessionFormatError>,
    accepted_inherited: Option<u64>,
}

impl V3Decoder {
    /// Start decoding the rows after a header.
    /// @param header - the decoded header.
    /// @param recovery - row recovery policy.
    /// @returns the decoder.
    pub fn new(header: &V3Header, recovery: Recovery) -> Self {
        Self {
            recovery,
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
        assert_v3_row_admission(&row)?;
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
            let data = record(event.get("data"), &format!("session/end-seed {seq} data"))?;
            if data.get("inherited") == Some(&Value::Bool(true)) {
                self.v2_inherited = Some(seq);
            }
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

    fn header(seeded: bool) -> V3Header {
        decode_v3_header(&parse(&format!(
            r#"{{"type":"session","version":3,"id":"s","createdAt":1,"cwd":"/w","isSeeded":{seeded},"delegationDepth":0}}"#
        )))
        .unwrap()
    }

    fn decode(rows: &[&str], recovery: Recovery) -> Check<(Vec<Value>, u64)> {
        let mut decoder = V3Decoder::new(&header(false), recovery);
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
