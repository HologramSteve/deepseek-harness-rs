//! The released V0 and V1 physical codec. Port of `releasedV0SessionFormatCodec` and
//! `releasedV1SessionFormatCodec` in `packages/session/session-format-v0-to-v1/src/codec.ts`:
//! the physical header with its `seedLength` cut, ordinary event rows, and packed Assistant chunk
//! rows, which decode to [`ChunkRun`]s.

use crate::payload::{keys, record};
use crate::validation::assert_released_header;
use dsh_session::format_error::SessionFormatError;
use dsh_session_format::value::{count, fail, is_lossless_json, safe_integer, string, Check, Object};
use serde_json::{json, Value};

const PACKED_TAGS: [&str; 3] = ["text-chunks", "reasoning-chunks", "tool-call-chunks"];

/// A decoded released V0 or V1 header.
#[derive(Debug, Clone, PartialEq)]
pub struct LegacyHeader {
    /// The logical header: `version`, `id`, `createdAt`, the optional fields present, `isSeeded`,
    /// and `delegationDepth`.
    pub fields: Object,
    /// `isSeeded`: whether the physical header names a `seedLength`.
    pub is_seeded: bool,
    /// `seedLength`, or 0: the inherited event count.
    pub inherited_event_count: u64,
}

/// `decodePhysicalHeader` of the released V0 or V1 codec.
/// @param value - the parsed physical header line.
/// @param version - the generation, 0 or 1.
/// @returns the header, or the violation.
pub fn decode_legacy_header(value: &Value, version: u32) -> Check<LegacyHeader> {
    let label = format!("released v{version} physical header");
    if !is_lossless_json(value) {
        return fail(format!("{label} is not lossless JSON"));
    }
    let header = record(Some(value), &label)?;
    keys(
        header,
        &["type", "version", "id", "createdAt", "delegationDepth"],
        &["cwd", "parentSession", "seedLength", "origin", "agentPreset"],
        &label,
    )?;
    if string(header.get("type")) != Some("session") || header.get("version").and_then(Value::as_f64) != Some(f64::from(version)) {
        return fail(format!("expected released v{version} physical Session header"));
    }
    if string(header.get("id")).is_none() {
        return fail(format!("released v{version} header id must be a string"));
    }
    let created_at = count(header.get("createdAt"), format!("released v{version} header createdAt"))?;
    let delegation_depth = count(header.get("delegationDepth"), format!("released v{version} header delegationDepth"))?;
    let seed_length = match header.get("seedLength") {
        None => 0,
        Some(seed) => count(Some(seed), format!("released v{version} header seedLength"))?,
    };
    for key in ["cwd", "parentSession", "agentPreset"] {
        if header.get(key).is_some_and(|field| !field.is_string()) {
            return fail(format!("released v{version} header {key} must be a string"));
        }
    }
    if header.get("origin").is_some_and(|origin| origin != "subagent") {
        return fail(format!("released v{version} header origin must be \"subagent\""));
    }
    let is_seeded = header.contains_key("seedLength");
    let mut fields = Object::new();
    fields.insert("version".into(), Value::from(version));
    fields.insert("id".into(), header["id"].clone());
    fields.insert("createdAt".into(), Value::from(created_at));
    for key in ["cwd", "parentSession"] {
        if let Some(field) = header.get(key) {
            fields.insert(key.into(), field.clone());
        }
    }
    fields.insert("isSeeded".into(), Value::Bool(is_seeded));
    if let Some(origin) = header.get("origin") {
        fields.insert("origin".into(), origin.clone());
    }
    fields.insert("delegationDepth".into(), Value::from(delegation_depth));
    if let Some(preset) = header.get("agentPreset") {
        fields.insert("agentPreset".into(), preset.clone());
    }
    assert_released_header(&fields, version)?;
    Ok(LegacyHeader { fields, is_seeded, inherited_event_count: seed_length })
}

/// A packed Assistant chunk row: `ReleasedAssistantChunkRun`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChunkRun {
    /// Seq of the first chunk.
    pub first_seq: u64,
    /// Number of chunks.
    pub event_count: u64,
    /// Turn coordinate.
    pub turn: u64,
    /// Step coordinate.
    pub step: u64,
    /// Seq of the last chunk.
    pub last_seq: u64,
    /// Time of the last chunk.
    pub last_time: f64,
    /// The compact stream record: `text-chunks`, `reasoning-chunks`, or `tool-call-chunks`.
    pub stream: Object,
}

impl ChunkRun {
    /// `expandAssistantChunkRun`: the `assistant/chunk` events the run packs.
    /// @returns one event per member.
    pub fn expand(&self) -> Vec<Value> {
        let kind = string(self.stream.get("type")).unwrap_or_default();
        let tool = kind == "tool-call-chunks";
        let members = self.stream.get(if tool { "args" } else { "texts" }).and_then(Value::as_array).cloned().unwrap_or_default();
        let gaps = self.stream.get("dt").and_then(Value::as_array).cloned().unwrap_or_default();
        let index = self.stream.get("index").cloned().unwrap_or(Value::Null);
        let mut time = self.stream.get("time0").and_then(Value::as_f64).unwrap_or_default();
        let mut events = Vec::with_capacity(members.len());
        for (offset, member) in members.into_iter().enumerate() {
            if offset > 0 {
                time += gaps.get(offset - 1).and_then(Value::as_f64).unwrap_or_default();
            }
            let chunk = match kind {
                "text-chunks" => json!({"type": "text-delta", "index": index, "text": member}),
                "reasoning-chunks" => json!({"type": "reasoning-delta", "index": index, "text": member}),
                _ => {
                    let mut chunk = json!({"type": "tool-call-delta", "index": index, "id": self.stream.get("id")});
                    if let (Some(name), Value::Object(chunk)) = (self.stream.get("name"), &mut chunk) {
                        chunk.insert("name".into(), name.clone());
                    }
                    if let Value::Object(chunk) = &mut chunk {
                        chunk.insert("argumentsDelta".into(), member);
                    }
                    chunk
                }
            };
            events.push(json!({
                "type": "assistant/chunk",
                "seq": self.first_seq + offset as u64,
                "time": number(time),
                "data": {"turn": self.turn, "step": self.step, "chunk": chunk},
            }));
        }
        events
    }
}

/// A JavaScript number as a JSON value: integral values as integers.
/// @param value - the number.
/// @returns the value.
pub fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.2e18 && !(value == 0.0 && value.is_sign_negative()) {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// One decoded row: an event or a packed chunk run.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// An ordinary event row, `sourceEventSeqs` decoded.
    Event(Value),
    /// A packed Assistant chunk row.
    Run(ChunkRun),
}

fn is_safe(value: f64) -> bool {
    value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

fn decode_packed_run(row: &Object, kind: &str, row_index: usize) -> Check<ChunkRun> {
    let label = format!("released {kind} row {row_index}");
    keys(row, &["type", "seq0", "time0", "data"], &[], &label)?;
    let seq0 = count(row.get("seq0"), format_args!("{label} seq0"))?;
    let time0 = safe_integer(row.get("time0"), format_args!("{label} time0"))?;
    let data = record(row.get("data"), format_args!("{label} data"))?;
    let tool = kind == "tool-call-chunks";
    let (required, optional): (&[&str], &[&str]) =
        if tool { (&["turn", "step", "index", "id", "dt", "args"], &["name"]) } else { (&["turn", "step", "index", "dt", "texts"], &[]) };
    keys(data, required, optional, format_args!("{label} data"))?;
    let payload = data.get(if tool { "args" } else { "texts" }).and_then(Value::as_array);
    let Some(payload) = payload.filter(|payload| !payload.is_empty() && payload.iter().all(Value::is_string)) else {
        return fail(format!("{label} payload must be a non-empty string array"));
    };
    let Some(gaps) = data.get("dt").and_then(Value::as_array).filter(|gaps| gaps.len() == payload.len() - 1) else {
        return fail(format!("{label} dt length must match its payload"));
    };
    let mut last_time = time0;
    for gap in gaps {
        let gap = safe_integer(Some(gap), format_args!("{label} dt member"))?;
        last_time += gap;
        if !is_safe(last_time) || last_time == 0.0 && last_time.is_sign_negative() {
            return fail(format!("{label} member time must be a safe integer"));
        }
    }
    let turn = count(data.get("turn"), format_args!("{label} turn"))?;
    let step = count(data.get("step"), format_args!("{label} step"))?;
    let index = count(data.get("index"), format_args!("{label} index"))?;
    if tool && (string(data.get("id")).is_none_or(str::is_empty) || data.get("name").is_some_and(|name| !name.is_string())) {
        return fail(format!("{label} id and optional name must be strings"));
    }
    let last_seq = seq0 + payload.len() as u64 - 1;
    count(Some(&Value::from(last_seq)), format_args!("{label} final seq"))?;
    let mut stream = Object::new();
    stream.insert("type".into(), Value::from(kind));
    stream.insert("time0".into(), number(time0));
    stream.insert("index".into(), Value::from(index));
    stream.insert("dt".into(), Value::Array(gaps.clone()));
    if tool {
        stream.insert("id".into(), data["id"].clone());
        if let Some(name) = data.get("name") {
            stream.insert("name".into(), name.clone());
        }
        stream.insert("args".into(), Value::Array(payload.clone()));
    } else {
        stream.insert("texts".into(), Value::Array(payload.clone()));
    }
    Ok(ChunkRun { first_seq: seq0, event_count: payload.len() as u64, turn, step, last_seq, last_time, stream })
}

/// `decodeSeqRanges` of the released V0 and V1 codec.
fn decode_seq_ranges(value: &Value, max_entries: u64) -> Check<Vec<Value>> {
    let Some(entries) = value.as_array() else { return fail("sourceEventSeqs must be an array") };
    let mut output: Vec<u64> = Vec::new();
    let mut has_range = false;
    for entry in entries {
        if entry.is_number() {
            if output.len() as u64 >= max_entries {
                return fail("sourceEventSeqs exceeds its event seq");
            }
            output.push(count(Some(entry), "sourceEventSeqs member")?);
            continue;
        }
        let Some(range) = entry.as_array().filter(|range| range.len() == 2) else {
            return fail("sourceEventSeqs range must be a [start, end] pair");
        };
        let start = count(range.first(), "sourceEventSeqs range start")?;
        let end = count(range.get(1), "sourceEventSeqs range end")?;
        if end < start || end - start + 1 > max_entries.saturating_sub(output.len() as u64) {
            return fail("sourceEventSeqs range exceeds its event seq");
        }
        output.extend(start..=end);
        has_range = true;
    }
    if has_range && output.windows(2).any(|pair| pair[1] <= pair[0]) {
        return fail("sourceEventSeqs ranges must be strictly increasing");
    }
    Ok(output.into_iter().map(Value::from).collect())
}

fn decode_item(row: Value, row_index: usize) -> Check<Item> {
    let Value::Object(mut row) = row else { return fail(format!("released Session row {row_index} must be a JSON object")) };
    if let Some(kind) = string(row.get("type")).filter(|kind| PACKED_TAGS.contains(kind)) {
        let kind = kind.to_owned();
        return decode_packed_run(&row, &kind, row_index).map(Item::Run);
    }
    if let Some(physical) = row.get("sourceEventSeqs") {
        let seq = count(row.get("seq"), format!("released Session row {row_index} seq"))?;
        let logical = decode_seq_ranges(physical, seq)?;
        row.insert("sourceEventSeqs".into(), Value::Array(logical));
    }
    Ok(Item::Event(Value::Object(row)))
}

/// The released V0 and V1 row decoder with recoverable rows.
#[derive(Debug)]
pub struct LegacyDecoder {
    recoverable: bool,
    row_index: usize,
    event_count: u64,
    issue: Option<SessionFormatError>,
}

impl LegacyDecoder {
    /// Start decoding rows.
    /// @param recoverable - whether an invalid row ends the readable prefix instead of failing.
    /// @returns the decoder.
    pub fn new(recoverable: bool) -> Self {
        Self { recoverable, row_index: 0, event_count: 0, issue: None }
    }

    /// Decode one parsed physical row and pass the accepted item to `emit`.
    /// @param row - the parsed row, numbers normalized.
    /// @param emit - the consumer of accepted items; its errors propagate unchanged.
    /// @returns `Ok`, or the error that fails the read.
    pub fn decode_row(&mut self, row: Value, emit: &mut impl FnMut(Item) -> Check) -> Check {
        let index = self.row_index;
        self.row_index += 1;
        let item = match decode_item(row, index) {
            Ok(item) => item,
            Err(error) => {
                if !self.recoverable {
                    return Err(error);
                }
                self.issue.get_or_insert(error);
                return Ok(());
            }
        };
        let turn_end = matches!(&item, Item::Event(event) if event.get("type").and_then(Value::as_str) == Some("turn/end"));
        if let Some(issue) = &self.issue {
            return if turn_end { Err(issue.clone()) } else { Ok(()) };
        }
        let (seq, events) = match &item {
            Item::Run(run) => (Some(run.first_seq as f64), run.event_count),
            Item::Event(event) => (event.get("seq").and_then(Value::as_f64), 1),
        };
        if seq != Some(self.event_count as f64) {
            let got = match &item {
                Item::Run(run) => run.first_seq.to_string(),
                Item::Event(event) => dsh_session_format::value::js_text(event.get("seq")),
            };
            let gap =
                SessionFormatError::invalid(format!("released Session row {index} has seq gap (expected {}, got {got})", self.event_count));
            if !self.recoverable || turn_end {
                return Err(gap);
            }
            self.issue = Some(gap);
            return Ok(());
        }
        self.event_count += events;
        emit(item)
    }

    /// Finish decoding.
    /// @param inherited_event_count - the header's `seedLength`.
    /// @returns `Ok`, or the cut violation.
    pub fn finish(&self, inherited_event_count: u64) -> Check {
        if inherited_event_count > self.event_count {
            return fail("Session inheritedEventCount exceeds its event count");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_packed_row_and_expands_it() {
        let row = json!({"type":"text-chunks","seq0":3,"time0":10,"data":{"turn":1,"step":1,"index":0,"dt":[2],"texts":["a","b"]}});
        let mut decoder = LegacyDecoder::new(true);
        decoder.event_count = 3;
        let mut items = Vec::new();
        decoder
            .decode_row(row, &mut |item| {
                items.push(item);
                Ok(())
            })
            .unwrap();
        let Item::Run(run) = &items[0] else { panic!("expected a run") };
        assert_eq!((run.last_seq, run.last_time), (4, 12.0));
        let events = run.expand();
        assert_eq!(
            events[1],
            json!({"type":"assistant/chunk","seq":4,"time":12,"data":{"turn":1,"step":1,"chunk":{"type":"text-delta","index":0,"text":"b"}}})
        );
    }

    #[test]
    fn decodes_the_seed_length_header() {
        let header = json!({"type":"session","version":1,"id":"s","createdAt":1,"cwd":"/w","delegationDepth":0,"seedLength":2});
        let header = decode_legacy_header(&header, 1).unwrap();
        assert!(header.is_seeded);
        assert_eq!(header.inherited_event_count, 2);
        let relative = json!({"type":"session","version":1,"id":"s","createdAt":1,"cwd":"w","delegationDepth":0});
        assert_eq!(decode_legacy_header(&relative, 1).unwrap_err().message, "format v1 header cwd must be absolute");
    }
}
