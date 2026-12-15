//! Port of `packages/session/session-format-v1-to-v2`: the V1 → V2 stage, which embeds the
//! top-level `assistant/chunk` events of a released V1 Session into `assistant/attempt` and
//! `assistant/message` streams, closes legacy interrupted turns, splits legacy goal changes, and
//! moves the inherited cut to a `session/end-seed` marker. The released V2 codec lives in
//! `dsh-session-format-v2-to-v3`.

use dsh_llm::accumulator::AssistantStreamAccumulator;
use dsh_session::format_error::SessionFormatError;
use dsh_session_format::value::{js_text, refuse, strict_eq, string, Check, Object};
use dsh_session_format_v0_to_v1::codec::{number, ChunkRun, Item, LegacyHeader};
use dsh_session_format_v0_to_v1::dispositions::released_v0_disposition;
use dsh_session_format_v0_to_v1::validation::assert_released_event_payload;
use serde_json::{json, Value};
use std::collections::HashMap;

const CHUNK_EVENT_REQUIRED: [&str; 4] = ["type", "seq", "time", "data"];
const CHUNK_EVENT_KEYS: [&str; 7] = ["type", "seq", "time", "data", "ignorable", "sourceEventSeqs", "surfaceOp"];

/// `migrateHeader` of the V1 → V2 migration.
/// @param header - the decoded V1 header.
/// @returns the V2 logical header fields.
pub fn migrate_header(header: &LegacyHeader) -> Object {
    let mut fields = header.fields.clone();
    fields.insert("version".into(), Value::from(2));
    fields
}

fn is_safe_integer(value: f64) -> bool {
    value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0
}

/// One stream record of an attempt with the time of its last member.
#[derive(Debug)]
struct StreamEntry {
    record: Object,
    last_time: f64,
}

/// `AttemptGroup` with its `StreamingAttempt` buffer.
#[derive(Debug)]
struct Attempt {
    turn: Option<Value>,
    step: Option<Value>,
    spans: Vec<(u64, u64)>,
    stream: Vec<StreamEntry>,
    accumulator: Option<AssistantStreamAccumulator>,
    chunk_count: u64,
    last_chunk_seq: u64,
    last_chunk_time: Value,
    terminal: bool,
    after_last_chunk: Vec<Object>,
}

impl Attempt {
    fn new(turn: Option<Value>, step: Option<Value>) -> Self {
        Self {
            turn,
            step,
            spans: Vec::new(),
            stream: Vec::new(),
            accumulator: None,
            chunk_count: 0,
            last_chunk_seq: 0,
            last_chunk_time: Value::Null,
            terminal: false,
            after_last_chunk: Vec::new(),
        }
    }

    fn same_coordinates(&self, turn: Option<&Value>, step: Option<&Value>) -> bool {
        strict_eq(self.turn.as_ref(), turn) && strict_eq(self.step.as_ref(), step)
    }

    /// `recordChunkSpan`.
    fn record_span(&mut self, first_seq: u64, event_count: u64, last_time: Value) {
        match self.spans.last_mut() {
            Some((first, count)) if *first + *count == first_seq => *count += event_count,
            _ => self.spans.push((first_seq, event_count)),
        }
        self.chunk_count += event_count;
        self.last_chunk_seq = first_seq + event_count - 1;
        self.last_chunk_time = last_time;
    }

    /// `matchesChunkSources`.
    fn matches(&self, sources: &[Value]) -> bool {
        if sources.len() as u64 != self.chunk_count {
            return false;
        }
        let mut members = sources.iter();
        self.spans
            .iter()
            .all(|(first, count)| (*first..*first + *count).all(|expected| members.next().and_then(Value::as_f64) == Some(expected as f64)))
    }

    /// `appendStreamRecord`.
    fn append(&mut self, mut source: Object, last_time: f64) {
        let kind = string(source.get("type")).unwrap_or_default().to_owned();
        let Some(previous) =
            self.stream.last_mut().filter(|previous| kind != "chunk" && string(previous.record.get("type")) == Some(&kind))
        else {
            self.stream.push(StreamEntry { record: source, last_time });
            return;
        };
        let gap = source.get("time0").and_then(Value::as_f64).unwrap_or(f64::NAN) - previous.last_time;
        let same_index = strict_eq(previous.record.get("index"), source.get("index"));
        let same_call = kind != "tool-call-chunks"
            || (strict_eq(previous.record.get("id"), source.get("id")) && strict_eq(previous.record.get("name"), source.get("name")));
        if !same_index || !is_safe_integer(gap) || !same_call {
            self.stream.push(StreamEntry { record: source, last_time });
            return;
        }
        let members = if kind == "tool-call-chunks" { "args" } else { "texts" };
        if let Some(Value::Array(gaps)) = previous.record.get_mut("dt") {
            gaps.push(number(gap));
            if let Some(Value::Array(source_gaps)) = source.get_mut("dt") {
                gaps.append(source_gaps);
            }
        }
        if let Some(Value::Array(target)) = previous.record.get_mut(members) {
            if let Some(Value::Array(source_members)) = source.get_mut(members) {
                target.append(source_members);
            }
        }
        previous.last_time = last_time;
    }

    /// `flushAccumulator`.
    fn flush_accumulator(&mut self) {
        let Some(accumulator) = self.accumulator.take() else { return };
        for record in accumulator.snapshot() {
            let Value::Object(record) = record else { continue };
            let last_time = record_last_time(&record);
            self.append(record, last_time);
        }
    }

    /// `streamOf`.
    fn stream(&mut self) -> Value {
        self.flush_accumulator();
        Value::Array(std::mem::take(&mut self.stream).into_iter().map(|entry| Value::Object(entry.record)).collect())
    }
}

/// `recordLastTime`.
fn record_last_time(record: &Object) -> f64 {
    if string(record.get("type")) == Some("chunk") {
        return record.get("time").and_then(Value::as_f64).unwrap_or_default();
    }
    let start = record.get("time0").and_then(Value::as_f64).unwrap_or_default();
    record.get("dt").and_then(Value::as_array).into_iter().flatten().fold(start, |time, gap| time + gap.as_f64().unwrap_or_default())
}

fn closes_attempt(event_type: &str) -> bool {
    matches!(event_type, "turn/end" | "step/end" | "llm/retry" | "llm/retry-started")
}

fn type_error(message: String) -> SessionFormatError {
    SessionFormatError::invalid(message)
}

/// The V1 → V2 stage over the decoded items of one V1 artifact, or over V1 events transformed
/// from V0.
#[derive(Debug)]
pub struct V1ToV2Stage {
    validate_payloads: bool,
    id: String,
    has_parent: bool,
    is_seeded: bool,
    source_cut: u64,
    mapping: HashMap<u64, u64>,
    open_turn: Option<f64>,
    open_step: Option<f64>,
    previous_splices_next_turn: bool,
    pending: Option<Attempt>,
    target_seq: u64,
    target_cut: Option<u64>,
    last_time: Value,
}

impl V1ToV2Stage {
    /// Start a stage.
    /// @param header - the V1 header.
    /// @param source_cut - the source inherited event count.
    /// @param decoded - whether the events come straight from the V1 decoder, which makes the
    /// stage validate known payloads (`DecodedReleasedV1ToV2Stage`).
    /// @returns the stage.
    pub fn new(header: &LegacyHeader, source_cut: u64, decoded: bool) -> Self {
        Self {
            validate_payloads: decoded,
            id: string(header.fields.get("id")).unwrap_or_default().to_owned(),
            has_parent: header.fields.contains_key("parentSession"),
            is_seeded: header.is_seeded,
            source_cut,
            mapping: HashMap::new(),
            open_turn: None,
            open_step: None,
            previous_splices_next_turn: false,
            pending: None,
            target_seq: 0,
            target_cut: if header.is_seeded { None } else { Some(0) },
            last_time: header.fields.get("createdAt").cloned().unwrap_or(Value::Null),
        }
    }

    /// Transform one decoded item.
    /// @param item - an event or a packed chunk run.
    /// @param emit - the consumer of V2 events; its errors propagate unchanged.
    /// @returns `Ok`, or the first failure.
    pub fn transform(&mut self, item: Item, emit: &mut impl FnMut(Value) -> Check) -> Check {
        match item {
            Item::Event(event) => self.transform_event(event, emit),
            Item::Run(run) => self.transform_run(run, emit),
        }
    }

    /// Transform one V1 event.
    /// @param event - the event.
    /// @param emit - the consumer of V2 events.
    /// @returns `Ok`, or the first failure.
    pub fn transform_event(&mut self, event: Value, emit: &mut impl FnMut(Value) -> Check) -> Check {
        let Value::Object(event) = event else { return refuse("format v1 event must be an object") };
        let event_type = string(event.get("type")).unwrap_or_default().to_owned();
        let seq = event.get("seq").and_then(Value::as_f64).map_or(0, |seq| seq as u64);
        let known = released_v0_disposition(&event_type).is_some();
        if self.validate_payloads && event_type != "assistant/chunk" && known {
            assert_released_event_payload(&event_type, seq, event.get("data"), 1)?;
        }
        if event_type == "assistant/chunk" {
            assert_chunk_envelope(&event, seq)?;
        }
        if !known || !event.get("type").is_some_and(Value::is_string) {
            return refuse(format!("format v1 contains unknown event type {} at seq {seq}", Value::from(event_type)));
        }
        let data = event.get("data").and_then(Value::as_object);
        let interrupted = self.interrupted_turn(&event_type, seq, &event, data);
        if event_type == "turn/start" && self.open_turn.is_some() && interrupted.is_none() {
            let turn = data.and_then(|data| data.get("turn")).map_or_else(|| "undefined".into(), Value::to_string);
            return refuse(format!("turn/start {turn} does not close the prior turn"));
        }
        if event_type == "session-log-deepseek/delivery-accepted" {
            let data = data.cloned().unwrap_or_default();
            let inherited = self.has_parent && seq < self.source_cut;
            if data.get("sessionFormatVersion").and_then(Value::as_f64) == Some(1.0)
                && !inherited
                && string(data.get("sessionId")) != Some(&self.id)
            {
                return refuse("current-generation delivery marker names the wrong Session");
            }
        }
        self.observe_turn(&event_type, data);
        self.last_time = event.get("time").cloned().unwrap_or(Value::Null);
        if let Some(interrupted) = interrupted {
            self.finish_attempt(emit)?;
            self.emit_generated(seq, interrupted, emit)?;
        }
        if let Some((change, message)) = split_goal_change(&event_type, &event) {
            self.emit_generated(seq, change, emit)?;
            return self.emit_source(message, emit);
        }
        match event_type.as_str() {
            "assistant/chunk" => self.transform_chunk(event, seq, emit),
            "assistant/message" => self.transform_message(event, seq, emit),
            kind if closes_attempt(kind) => {
                self.finish_attempt(emit)?;
                self.emit_source(event, emit)
            }
            _ => {
                if let Some(pending) = &mut self.pending {
                    pending.after_last_chunk.push(event);
                    return Ok(());
                }
                self.emit_source(event, emit)
            }
        }
    }

    /// `legacyInterruptedTurn`.
    fn interrupted_turn(&self, event_type: &str, seq: u64, event: &Object, data: Option<&Object>) -> Option<Object> {
        let open_turn = self.open_turn?;
        let next = data.and_then(|data| data.get("turn")).and_then(Value::as_f64);
        if event_type != "turn/start" || self.open_step.is_some() || next != Some(open_turn + 1.0) || !self.previous_splices_next_turn {
            return None;
        }
        let Value::Object(closer) = json!({
            "type": "turn/end",
            "seq": seq,
            "time": event.get("time"),
            "data": {"turn": number(open_turn), "reason": {"kind": "interrupted"}},
        }) else {
            return None;
        };
        Some(closer)
    }

    /// `observeLegacyTurn`.
    fn observe_turn(&mut self, event_type: &str, data: Option<&Object>) {
        let field = |key: &str| data.and_then(|data| data.get(key)).and_then(Value::as_f64);
        match event_type {
            "turn/start" => {
                self.open_turn = field("turn");
                self.open_step = None;
            }
            "turn/end" => {
                self.open_turn = None;
                self.open_step = None;
            }
            "step/start" => self.open_step = field("step"),
            "step/end" => self.open_step = None,
            _ => {}
        }
        self.previous_splices_next_turn = event_type == "agent/inbox/spliced"
            && data.is_some_and(|data| {
                data.get("target") == Some(&Value::from("next-turn"))
                    && data.get("inserted").and_then(Value::as_array).is_some_and(|inserted| !inserted.is_empty())
            });
    }

    fn transform_run(&mut self, run: ChunkRun, emit: &mut impl FnMut(Value) -> Check) -> Check {
        self.previous_splices_next_turn = false;
        self.last_time = number(run.last_time);
        let (turn, step) = (Value::from(run.turn), Value::from(run.step));
        self.rotate_attempt(Some(&turn), Some(&step), emit)?;
        let cut = self.source_cut;
        let pending = self.pending.get_or_insert_with(|| Attempt::new(Some(turn), Some(step)));
        if (run.first_seq < cut) != (run.last_seq < cut) {
            return refuse(format!("inherited Session cut {cut} splits one Assistant attempt"));
        }
        pending.flush_accumulator();
        pending.append(run.stream, run.last_time);
        pending.record_span(run.first_seq, run.event_count, number(run.last_time));
        Ok(())
    }

    /// Close a pending attempt that cannot take a chunk at `turn`/`step`, or flush its buffer.
    fn rotate_attempt(&mut self, turn: Option<&Value>, step: Option<&Value>, emit: &mut impl FnMut(Value) -> Check) -> Check {
        let Some(pending) = &self.pending else { return Ok(()) };
        if pending.terminal || !pending.same_coordinates(turn, step) {
            return self.finish_attempt(emit);
        }
        self.flush_buffered(emit)
    }

    fn transform_chunk(&mut self, mut event: Object, seq: u64, emit: &mut impl FnMut(Value) -> Check) -> Check {
        let data = match event.get_mut("data") {
            Some(Value::Object(data)) => std::mem::take(data),
            Some(Value::Null) => return Err(type_error("Cannot read properties of null (reading 'turn')".into())),
            _ => Object::new(),
        };
        let (turn, step) = (data.get("turn").cloned(), data.get("step").cloned());
        self.rotate_attempt(turn.as_ref(), step.as_ref(), emit)?;
        let cut = self.source_cut;
        let pending = self.pending.get_or_insert_with(|| Attempt::new(turn, step));
        let first = pending.spans.first().map_or(seq, |(first, _)| *first);
        if (first < cut) != (seq < cut) {
            return refuse(format!("inherited Session cut {cut} splits one Assistant attempt"));
        }
        let time = event.get("time").cloned();
        pending
            .accumulator
            .get_or_insert_with(AssistantStreamAccumulator::new)
            .push(time.as_ref(), data.get("chunk"))
            .map_err(type_error)?;
        pending.record_span(seq, 1, time.unwrap_or(Value::Null));
        if data.get("chunk").and_then(|chunk| chunk.get("type")) == Some(&Value::from("finish")) {
            pending.terminal = true;
        }
        Ok(())
    }

    fn transform_message(&mut self, event: Object, seq: u64, emit: &mut impl FnMut(Value) -> Check) -> Check {
        let data = event.get("data").and_then(Value::as_object);
        let (turn, step) = (data.and_then(|data| data.get("turn")).cloned(), data.and_then(|data| data.get("step")).cloned());
        let sources = event.get("sourceEventSeqs").cloned();
        if self.pending.as_ref().is_some_and(|pending| !pending.same_coordinates(turn.as_ref(), step.as_ref())) {
            self.finish_attempt(emit)?;
            let message = message_event(event, &mut Attempt::new(turn, step));
            return self.emit_source(message, emit);
        }
        let Some(Value::Array(sources)) = sources else {
            if self.pending.is_some() {
                return refuse(format!("assistant/message {seq} does not cite its complete v1 chunk attempt"));
            }
            let message = message_event(event, &mut Attempt::new(turn, step));
            return self.emit_source(message, emit);
        };
        if sources.is_empty() {
            self.finish_attempt(emit)?;
            let message = message_event(event, &mut Attempt::new(turn, step));
            return self.emit_source(message, emit);
        }
        let cut = self.source_cut;
        let Some(mut pending) = self.pending.take().filter(|pending| pending.matches(&sources)) else {
            return refuse(format!("assistant/message {seq} chunk references are not one complete ordered attempt"));
        };
        let first = pending.spans.first().map_or(seq, |(first, _)| *first);
        if (first < cut) != (seq < cut) {
            return refuse(format!("inherited Session cut {cut} splits one Assistant attempt"));
        }
        pending.terminal = true;
        for buffered in std::mem::take(&mut pending.after_last_chunk) {
            self.emit_source(buffered, emit)?;
        }
        let message = message_event(event, &mut pending);
        self.emit_source(message, emit)
    }

    /// `finishAttempt`.
    fn finish_attempt(&mut self, emit: &mut impl FnMut(Value) -> Check) -> Check {
        let Some(mut pending) = self.pending.take() else { return Ok(()) };
        let mut data = Object::new();
        if let Some(turn) = &pending.turn {
            data.insert("turn".into(), turn.clone());
        }
        if let Some(step) = &pending.step {
            data.insert("step".into(), step.clone());
        }
        data.insert("stream".into(), pending.stream());
        let mut attempt = Object::new();
        attempt.insert("type".into(), Value::from("assistant/attempt"));
        attempt.insert("seq".into(), Value::from(pending.last_chunk_seq));
        attempt.insert("time".into(), pending.last_chunk_time.clone());
        attempt.insert("data".into(), Value::Object(data));
        self.emit_generated(pending.last_chunk_seq, attempt, emit)?;
        for buffered in pending.after_last_chunk {
            self.emit_source(buffered, emit)?;
        }
        Ok(())
    }

    /// `flushBuffered` of the pending attempt.
    fn flush_buffered(&mut self, emit: &mut impl FnMut(Value) -> Check) -> Check {
        let buffered = self.pending.as_mut().map(|pending| std::mem::take(&mut pending.after_last_chunk)).unwrap_or_default();
        for event in buffered {
            self.emit_source(event, emit)?;
        }
        Ok(())
    }

    fn emit_source(&mut self, mut event: Object, emit: &mut impl FnMut(Value) -> Check) -> Check {
        let seq = event.get("seq").and_then(Value::as_f64).map_or(0, |seq| seq as u64);
        let event_type = string(event.get("type")).unwrap_or_default().to_owned();
        if self.is_seeded && seq == self.source_cut && event_type == "session/end-seed" {
            event.insert("data".into(), json!({"inherited": true}));
        }
        let time = event.get("time").cloned().unwrap_or(Value::Null);
        self.ensure_target_cut(seq, &time, &event_type, emit)?;
        self.mapping.insert(seq, self.target_seq);
        let target = self.remap(event, self.target_seq)?;
        emit(Value::Object(target))?;
        self.target_seq += 1;
        Ok(())
    }

    fn emit_generated(&mut self, origin: u64, event: Object, emit: &mut impl FnMut(Value) -> Check) -> Check {
        let time = event.get("time").cloned().unwrap_or(Value::Null);
        let event_type = string(event.get("type")).unwrap_or_default().to_owned();
        self.ensure_target_cut(origin, &time, &event_type, emit)?;
        let target = self.remap(event, self.target_seq)?;
        emit(Value::Object(target))?;
        self.target_seq += 1;
        Ok(())
    }

    /// `ensureTargetCut`.
    fn ensure_target_cut(&mut self, origin: u64, time: &Value, event_type: &str, emit: &mut impl FnMut(Value) -> Check) -> Check {
        if !self.is_seeded || self.target_cut.is_some() || origin < self.source_cut {
            return Ok(());
        }
        self.target_cut = Some(self.target_seq);
        if origin == self.source_cut && event_type == "session/end-seed" {
            return Ok(());
        }
        emit(json!({"type": "session/end-seed", "seq": self.target_seq, "time": time, "data": {"inherited": true}}))?;
        self.target_seq += 1;
        Ok(())
    }

    fn map_one(&self, value: Option<&Value>, label: &str) -> Check<Value> {
        let mapped =
            value.and_then(Value::as_f64).filter(|seq| seq.fract() == 0.0 && *seq >= 0.0).and_then(|seq| self.mapping.get(&(seq as u64)));
        match mapped {
            Some(target) => Ok(Value::from(*target)),
            None => refuse(format!("{label} targets consumed assistant/chunk {}", js_text(value))),
        }
    }

    fn map_list(&self, value: Option<&Value>, label: &str) -> Check<Value> {
        let Some(members) = value.and_then(Value::as_array) else { return refuse(format!("{label} must be an array")) };
        members.iter().map(|member| self.map_one(Some(member), label)).collect::<Check<Vec<_>>>().map(Value::Array)
    }

    /// `remapReferences`: move every same-artifact reference to target seqs.
    fn remap(&self, mut event: Object, target_seq: u64) -> Check<Object> {
        let event_type = string(event.get("type")).unwrap_or_default().to_owned();
        let seq = js_text(event.get("seq"));
        let sources = event.shift_remove("sourceEventSeqs");
        let operation = event.shift_remove("surfaceOp");
        let sources = match sources {
            Some(sources) => Some(self.map_list(Some(&sources), &format!("{event_type} {seq} sources"))?),
            None => None,
        };
        let operation = match operation {
            Some(Value::String(append)) if append == "append" => Some(Value::from(append)),
            Some(replacement) => Some(json!({
                "op": "replace",
                "start": self.map_one(replacement.get("start"), &format!("{event_type} {seq} surface start"))?,
                "end": self.map_one(replacement.get("end"), &format!("{event_type} {seq} surface end"))?,
            })),
            None => None,
        };
        event.insert("seq".into(), Value::from(target_seq));
        if let Some(Value::Object(data)) = event.get_mut("data") {
            *data = self.remap_payload(&event_type, &seq, std::mem::take(data))?;
        }
        if let Some(sources) = sources {
            event.insert("sourceEventSeqs".into(), sources);
        }
        if let Some(operation) = operation {
            event.insert("surfaceOp".into(), operation);
        }
        Ok(event)
    }

    fn remap_payload(&self, event_type: &str, seq: &str, mut data: Object) -> Check<Object> {
        match event_type {
            "command/done" if data.contains_key("sourceEventSeq") => {
                let target = self.map_one(data.get("sourceEventSeq"), &format!("command/done {seq} sourceEventSeq"))?;
                data.insert("sourceEventSeq".into(), target);
            }
            "compaction/prune" | "compaction/summary" => {
                let range = data.get("shadowedRange").and_then(Value::as_object);
                let field = |key: &str| range.and_then(|range| range.get(key));
                let start = self.map_one(field("start"), &format!("{event_type} {seq} shadowedRange start"))?;
                let end = self.map_one(field("end"), &format!("{event_type} {seq} shadowedRange end"))?;
                let shadowed = self.map_list(data.get("shadowedSeqs"), &format!("{event_type} {seq} shadowedSeqs"))?;
                data.insert("shadowedRange".into(), json!({"start": start, "end": end}));
                data.insert("shadowedSeqs".into(), shadowed);
            }
            "session/title" | "session/title-llm-request" => {
                let seqs = self.map_list(data.get("messageSeqs"), &format!("{event_type} {seq} messageSeqs"))?;
                data.insert("messageSeqs".into(), seqs);
            }
            _ => {}
        }
        Ok(data)
    }

    /// Finish the stage.
    /// @param emit - the consumer of V2 events.
    /// @returns the V2 inherited event count, or the first failure.
    pub fn finish(&mut self, emit: &mut impl FnMut(Value) -> Check) -> Check<u64> {
        self.finish_attempt(emit)?;
        if self.is_seeded && self.target_cut.is_none() {
            self.target_cut = Some(self.target_seq);
            emit(json!({"type": "session/end-seed", "seq": self.target_seq, "time": self.last_time, "data": {"inherited": true}}))?;
            self.target_seq += 1;
        }
        Ok(self.target_cut.unwrap_or_default())
    }
}

/// `assertChunkEnvelope`.
fn assert_chunk_envelope(event: &Object, seq: u64) -> Check {
    if let Some(unexpected) = event.keys().find(|key| !CHUNK_EVENT_KEYS.contains(&key.as_str())) {
        return refuse(format!("assistant/chunk {seq} has unexpected member {unexpected}"));
    }
    if let Some(missing) = CHUNK_EVENT_REQUIRED.iter().find(|key| !event.contains_key(**key)) {
        return refuse(format!("assistant/chunk {seq} lacks required member {missing}"));
    }
    if event.get("ignorable").is_some_and(|ignorable| ignorable != &Value::Bool(true)) {
        return refuse(format!("assistant/chunk {seq} ignorable must be true when present"));
    }
    Ok(())
}

/// `splitLegacyGoalChange`: a legacy goal message becomes a `goal/change` and a plugin message.
fn split_goal_change(event_type: &str, event: &Object) -> Option<(Object, Object)> {
    if event_type != "user/message" {
        return None;
    }
    let data = event.get("data")?.as_object()?;
    let source = data.get("source")?.as_object()?;
    if source.get("kind") != Some(&Value::from("goal")) || !source.contains_key("change") {
        return None;
    }
    let Value::Object(change) =
        json!({"type": "goal/change", "seq": event.get("seq"), "time": event.get("time"), "data": source["change"]})
    else {
        return None;
    };
    let mut message = event.clone();
    let mut message_data = data.clone();
    message_data.insert("source".into(), json!({"kind": "plugin", "plugin": "goal"}));
    message.insert("data".into(), Value::Object(message_data));
    Some((change, message))
}

/// `messageEvent`: the message without chunk references, its stream embedded.
fn message_event(mut event: Object, attempt: &mut Attempt) -> Object {
    event.shift_remove("sourceEventSeqs");
    let mut data = match event.get_mut("data") {
        Some(Value::Object(data)) => std::mem::take(data),
        _ => Object::new(),
    };
    data.insert("stream".into(), attempt.stream());
    event.insert("data".into(), Value::Object(data));
    event
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsh_session_format_v0_to_v1::codec::decode_legacy_header;

    fn run(events: &[Value]) -> Check<Vec<Value>> {
        let header = decode_legacy_header(&json!({"type":"session","version":1,"id":"s","createdAt":1,"cwd":"/w","delegationDepth":0}), 1)?;
        let mut stage = V1ToV2Stage::new(&header, 0, false);
        let mut out = Vec::new();
        let mut emit = |event| {
            out.push(event);
            Ok(())
        };
        for event in events {
            stage.transform_event(event.clone(), &mut emit)?;
        }
        stage.finish(&mut emit)?;
        Ok(out)
    }

    fn chunk(seq: u64, time: u64, chunk: Value) -> Value {
        json!({"type":"assistant/chunk","seq":seq,"time":time,"data":{"turn":1,"step":1,"chunk":chunk}})
    }

    #[test]
    fn embeds_cited_chunks_into_the_message_stream() {
        let events = [
            json!({"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}),
            json!({"type":"step/start","seq":1,"time":2,"data":{"turn":1,"step":1}}),
            chunk(2, 3, json!({"type":"text-delta","index":0,"text":"a"})),
            chunk(3, 4, json!({"type":"text-delta","index":0,"text":"b"})),
            json!({"type":"assistant/message","seq":4,"time":5,"sourceEventSeqs":[2,3],"surfaceOp":"append","data":{"turn":1,"step":1,"message":{}}}),
            json!({"type":"step/end","seq":5,"time":6,"data":{"turn":1,"step":1}}),
        ];
        let out = run(&events).unwrap();
        assert_eq!(out.len(), 4);
        assert_eq!(out[2]["seq"], 2);
        assert!(out[2].get("sourceEventSeqs").is_none());
        assert_eq!(out[2]["data"]["stream"], json!([{"type":"text-chunks","time0":3,"index":0,"dt":[1],"texts":["a","b"]}]));
        assert_eq!(out[3]["seq"], 3);
    }

    #[test]
    fn closes_an_unanswered_attempt_and_refuses_partial_citations() {
        let events = [
            json!({"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}),
            chunk(1, 3, json!({"type":"text-delta","index":0,"text":"a"})),
            json!({"type":"turn/end","seq":2,"time":5,"data":{"turn":1,"reason":{"kind":"done"}}}),
        ];
        let out = run(&events).unwrap();
        assert_eq!(out[1]["type"], "assistant/attempt");
        assert_eq!(out[2]["type"], "turn/end");
        let partial = [
            chunk(0, 3, json!({"type":"text-delta","index":0,"text":"a"})),
            chunk(1, 4, json!({"type":"text-delta","index":0,"text":"b"})),
            json!({"type":"assistant/message","seq":2,"time":5,"sourceEventSeqs":[1],"surfaceOp":"append","data":{"turn":1,"step":1,"message":{}}}),
        ];
        assert!(run(&partial).unwrap_err().message.contains("not one complete ordered attempt"));
    }
}
