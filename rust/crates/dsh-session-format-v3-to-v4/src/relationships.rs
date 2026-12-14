//! Generation-wide V4 relationships. Port of `relationships.ts` (`assertV4LifecycleRelationships`)
//! and the inheritance and delivery checks of `validation.ts`.
//!
//! One pass folds known events through a state machine that checks turn and step nesting, the
//! advertised → started → resolved Tool lifecycle, message-surface replacement ranges and the
//! protected system head, PTC dispatch pairing, retry policy chains, compaction ownership and
//! spans, command pairing, title sources, and that a tool addition names exactly one complete
//! definition in its referenced request header. Comparisons follow JavaScript semantics: `===`
//! on primitives, objects never strictly equal, and `Map` keys by `SameValueZero`.

use crate::admission::{assert_v4_message_sources, decode_seq_ranges, native_catalog_fact};
use crate::json::{Js, JsKey, Raw};
use crate::SessionFormatError;
use dsh_session::{is_known_event_type, SessionEvent, SessionHeader};
use std::collections::{HashMap, HashSet};

type Check<T = ()> = Result<T, SessionFormatError>;

fn fail<T>(message: impl Into<String>) -> Check<T> {
    Err(SessionFormatError::invalid(message))
}

const SURFACE_TYPES: [&str; 5] = ["system/message", "user/message", "developer/message", "assistant/message", "tool/result"];
const STEP_EVENT_TYPES: [&str; 3] = ["system/message", "developer/message", "assistant/attempt"];
const OTHER_RELATIONSHIP_TYPES: [&str; 22] = [
    "turn/start",
    "turn/end",
    "step/start",
    "step/end",
    "tool/call",
    "request/header",
    "request/context",
    "tool/ptc-dispatch-start",
    "tool/ptc-dispatch",
    "llm/retry",
    "llm/retry-started",
    "session/title",
    "session/title-llm-request",
    "command/run",
    "command/done",
    "compaction/start",
    "compaction/summary",
    "compaction/end",
    "compaction/prune",
    "session/end-seed",
    "assistant/attempt",
    "developer/message",
];
const NOT_STARTED_TEXT: &str = "The tool call was interrupted before the Harness recorded it as started. Retry it if it is still needed.";

fn is_relationship_type(event_type: &str) -> bool {
    SURFACE_TYPES.contains(&event_type) || OTHER_RELATIONSHIP_TYPES.contains(&event_type)
}

fn record<'a>(value: Raw<'a>, subject: &str) -> Check<Raw<'a>> {
    if value.is_object() {
        Ok(value)
    } else {
        fail(format!("{subject} requires an object"))
    }
}

fn text(value: Raw<'_>, subject: &str) -> Check<String> {
    match value.as_str() {
        Some(text) if !text.is_empty() => Ok(text.into_owned()),
        _ => fail(format!("{subject} requires a nonempty string")),
    }
}

fn array<'a>(value: Raw<'a>, subject: &str) -> Check<Vec<Raw<'a>>> {
    if value.is_array() {
        Ok(value.elements())
    } else {
        fail(format!("{subject} requires an array"))
    }
}

fn count(value: Raw<'_>, subject: &str) -> Check<u64> {
    value.as_count().map_or_else(|| fail(format!("{subject} must be a non-negative safe integer")), Ok)
}

fn earlier(value: Raw<'_>, seq: u64, subject: &str) -> Check<u64> {
    let coordinate = count(value, subject)?;
    if coordinate >= seq {
        return fail(format!("{subject} must name an earlier event"));
    }
    Ok(coordinate)
}

/// `Array.prototype.includes` of a number among raw elements.
fn includes_number(values: &[Raw<'_>], expected: u64) -> bool {
    values.iter().any(|value| value.js().is_number(expected as f64))
}

/// One event as the relationship pass reads it.
struct Row<'a> {
    event_type: &'a str,
    seq: u64,
    known: bool,
    surface_op: Raw<'a>,
    source_event_seqs: Raw<'a>,
    data: Raw<'a>,
}

impl<'a> Row<'a> {
    fn new(event: &'a SessionEvent<'a>) -> Self {
        Row {
            event_type: event.event_type.as_ref(),
            seq: event.seq,
            known: is_known_event_type(&event.event_type),
            surface_op: Raw(event.surface_op),
            source_event_seqs: Raw(event.source_event_seqs),
            data: Raw(event.data),
        }
    }

    fn surface_op(&self) -> Raw<'a> {
        self.surface_op
    }

    fn appends(&self) -> bool {
        self.surface_op().is_str("append")
    }
}

struct ToolState<'a> {
    name: Js<'a>,
    arguments: Js<'a>,
    started: bool,
}

struct Compaction<'a> {
    id: String,
    command: Js<'a>,
    turn: Option<f64>,
    seq: u64,
    summarized: bool,
}

struct ScheduledRetry<'a> {
    retry_id: String,
    retry: u64,
    turn: Js<'a>,
    step: Js<'a>,
    started: bool,
}

struct Dispatch<'a> {
    data: Raw<'a>,
    settled: bool,
}

struct Relationships<'a> {
    rows: &'a [Row<'a>],
    turn: Option<f64>,
    step: Option<f64>,
    next_turn: f64,
    next_step: f64,
    provider: Js<'a>,
    surface: Vec<u64>,
    protected_head: Option<u64>,
    compaction: Option<Compaction<'a>>,
    tools: Vec<(String, ToolState<'a>)>,
    dispatches: HashMap<String, Dispatch<'a>>,
    retry_chains: HashMap<JsKey, HashMap<JsKey, (String, u64)>>,
    scheduled_retries: HashMap<(String, u64), ScheduledRetry<'a>>,
    retry_ids: HashSet<String>,
    commands: HashSet<String>,
    orphan_compactions: HashSet<u64>,
    next_reference: usize,
}

impl<'a> Relationships<'a> {
    fn new(rows: &'a [Row<'a>]) -> Self {
        let mut orphan_compactions = HashSet::new();
        let mut start = None;
        for row in rows.iter().filter(|row| row.known) {
            match row.event_type {
                "compaction/start" => start = Some(row.seq),
                "compaction/end" => start = None,
                "session/end-seed" => {
                    if let Some(open) = start.take() {
                        orphan_compactions.insert(open);
                    }
                }
                _ => {}
            }
        }
        Relationships {
            rows,
            turn: None,
            step: None,
            next_turn: 1.0,
            next_step: 1.0,
            provider: Js::Undefined,
            surface: Vec::new(),
            protected_head: None,
            compaction: None,
            tools: Vec::new(),
            dispatches: HashMap::new(),
            retry_chains: HashMap::new(),
            scheduled_retries: HashMap::new(),
            retry_ids: HashSet::new(),
            commands: HashSet::new(),
            orphan_compactions,
            next_reference: 0,
        }
    }

    fn key(&mut self, value: Js<'_>) -> JsKey {
        match value {
            Js::Undefined => JsKey::Undefined,
            Js::Null => JsKey::Null,
            Js::Bool(value) => JsKey::Bool(value),
            Js::Number(value) => JsKey::Number(if value == 0.0 { 0 } else { value.to_bits() }),
            Js::String(value) => JsKey::String(value.into_owned()),
            Js::Object(_) | Js::Array(_) => {
                self.next_reference += 1;
                JsKey::Reference(self.next_reference)
            }
        }
    }

    fn require_turn(&self, event_type: &str) -> Check {
        if self.turn.is_none() {
            return fail(format!("{event_type} is outside an open turn"));
        }
        Ok(())
    }

    fn require_step(&self, event_type: &str, data: Raw<'_>) -> Check {
        let matches = match (self.turn, self.step) {
            (Some(turn), Some(step)) => data.field("turn").js().is_number(turn) && data.field("step").js().is_number(step),
            _ => false,
        };
        if !matches {
            return fail(format!("{event_type} does not match an open turn and step"));
        }
        Ok(())
    }

    fn close_tools(&mut self, event_type: &str) -> Check {
        if let Some((id, _)) = self.tools.first() {
            return fail(format!("{event_type} leaves unresolved tool call {id}"));
        }
        Ok(())
    }

    fn developer(&self, row: &Row<'a>, data: Raw<'a>) -> Check {
        let header_seq = data.field("headerSeq");
        if !header_seq.is_present() {
            return Ok(());
        }
        let header_seq = earlier(header_seq, row.seq, "developer/message headerSeq")?;
        let header = &self.rows[header_seq as usize];
        if header.event_type != "request/header" {
            return fail("developer/message headerSeq must reference an earlier request/header");
        }
        if !header.known {
            return fail("developer/message headerSeq must reference a known request/header");
        }
        let tools = record(record(header.data, "request/header data")?.field("header"), "request header")?.field("tools");
        let message = record(data.field("message"), "developer message")?;
        for value in array(message.field("content"), "developer content")? {
            if !value.is_object() || !value.field("type").is_str("tool-addition") {
                continue;
            }
            let tool_name = value.field("toolName").js();
            let definitions: Vec<Raw<'_>> = if tools.is_array() {
                tools.elements().into_iter().filter(|tool| tool.is_object() && tool.field("name").js().strict_eq(&tool_name)).collect()
            } else {
                Vec::new()
            };
            let name = match &tool_name {
                Js::String(name) => name.to_string(),
                _ => "undefined".to_owned(),
            };
            if definitions.len() != 1 {
                return fail(format!("developer/message tool-addition \"{name}\" must name exactly one tool in headerSeq {header_seq}"));
            }
            let definition = definitions[0];
            if definition.field("description").as_str().is_none() || !definition.field("parameters").is_object() {
                return fail(format!(
                    "developer/message tool-addition \"{name}\" requires a complete tool definition in headerSeq {header_seq}"
                ));
            }
        }
        Ok(())
    }

    fn fold_surface(&mut self, row: &Row<'a>) -> Check {
        if !SURFACE_TYPES.contains(&row.event_type) {
            return Ok(());
        }
        let system = row.event_type == "system/message";
        if system && !self.surface.is_empty() && self.protected_head.is_none() {
            return fail("system/message requires a protected first surface head");
        }
        if row.appends() {
            if system && self.surface.is_empty() {
                self.protected_head = Some(row.seq);
            }
            self.surface.push(row.seq);
            return Ok(());
        }
        let operation = record(row.surface_op(), &format!("{} surfaceOp", row.event_type))?;
        let start = earlier(operation.field("startSeq"), row.seq, "replacement start")?;
        let first = self.surface.iter().position(|seq| *seq == start);
        let end = earlier(operation.field("endSeq"), row.seq, "replacement end")?;
        let last = self.surface.iter().position(|seq| *seq == end);
        let (Some(first), Some(last)) = (first, last) else {
            return fail(format!("{} replacement range is not on the current surface", row.event_type));
        };
        if last < first {
            return fail(format!("{} replacement range is not on the current surface", row.event_type));
        }
        let sources = row.source_event_seqs;
        array(sources, "replacement sourceEventSeqs")?;
        let sources = decode_seq_ranges(sources, row.seq)?;
        let removed: Vec<u64> = self.surface[first..=last].to_vec();
        if removed.iter().any(|seq| !sources.contains(seq)) {
            return fail("replacement sourceEventSeqs omit a shadowed surface node");
        }
        if let Some(head) = self.protected_head {
            if removed.contains(&head) {
                if !system || removed.len() != 1 {
                    return fail("surface replacement cannot shadow the protected system head");
                }
                self.protected_head = Some(row.seq);
            }
        }
        self.surface.splice(first..=last, [row.seq]);
        Ok(())
    }

    fn tool(&mut self, row: &Row<'a>, data: Raw<'a>) -> Check {
        if row.event_type == "tool/result" && !row.appends() {
            return self.require_turn(row.event_type);
        }
        self.require_step(row.event_type, data)?;
        if row.event_type == "assistant/message" {
            let message = record(data.field("message"), "assistant message")?;
            for value in array(message.field("content"), "assistant content")? {
                let block = record(value, "assistant content block")?;
                if !block.field("type").is_str("tool-call") {
                    continue;
                }
                let id = text(block.field("id"), "tool call id")?;
                if self.tools.iter().any(|(existing, _)| *existing == id) {
                    return fail(format!("assistant/message repeats advertised tool call {id}"));
                }
                let state = ToolState { name: block.field("name").js(), arguments: block.field("arguments").js(), started: false };
                self.tools.push((id, state));
            }
            return Ok(());
        }
        let message = if row.event_type == "tool/result" { Some(record(data.field("message"), "tool result message")?) } else { None };
        let id_value = match message {
            None => data.field("callId"),
            Some(message) => message.field("toolCallId"),
        };
        let id = text(id_value, "tool call id")?;
        let Some(index) = self.tools.iter().position(|(existing, _)| *existing == id) else {
            return fail(format!("{} {id} has no advertised tool lifecycle", row.event_type));
        };
        match message {
            None => {
                let pending = &mut self.tools[index].1;
                if pending.started
                    || !pending.name.strict_eq(&data.field("name").js())
                    || !pending.arguments.strict_eq(&data.field("arguments").js())
                {
                    return fail(format!("tool/call {id} does not match one advertised tool call"));
                }
                pending.started = true;
            }
            Some(message) => {
                if !self.tools[index].1.started && !not_started_repair(row, data, message, &id)? {
                    return fail(format!("tool/result {id} is not the exact TOOL_NOT_STARTED repair"));
                }
                self.tools.remove(index);
            }
        }
        Ok(())
    }

    fn dispatch(&mut self, row: &Row<'a>, data: Raw<'a>) -> Check {
        self.require_turn(row.event_type)?;
        let id = text(data.field("subCallId"), "PTC subCallId")?;
        let root = text(data.field("rootCallId"), "PTC rootCallId")?;
        let parent = text(data.field("parentCallId"), "PTC parentCallId")?;
        let root_js = Js::String(root.as_str().into());
        let existing_root = self.dispatches.get(&id).map(|existing| existing.data.field("rootCallId").js());
        if existing_root.as_ref().is_some_and(|value| !value.strict_eq(&root_js)) {
            return fail("PTC dispatch changes its rootCallId");
        }
        if parent != root {
            let parent_root = self.dispatches.get(&parent).map_or(Js::Undefined, |dispatch| dispatch.data.field("rootCallId").js());
            if !parent_root.strict_eq(&root_js) {
                return fail("PTC parentCallId does not belong to rootCallId");
            }
        }
        if row.event_type == "tool/ptc-dispatch-start" {
            if self.dispatches.contains_key(&id) {
                return fail("PTC dispatch repeats subCallId");
            }
            self.dispatches.insert(id, Dispatch { data, settled: false });
            return Ok(());
        }
        let Some(existing) = self.dispatches.get_mut(&id).filter(|existing| !existing.settled) else {
            return fail("PTC dispatch has no unique start");
        };
        if ["rootCallId", "parentCallId", "name", "arguments"].iter().any(|key| !existing.data.field(key).deep_eq(data.field(key))) {
            return fail("PTC dispatch does not match its start");
        }
        existing.settled = true;
        Ok(())
    }

    fn retry(&mut self, row: &Row<'a>, data: Raw<'a>) -> Check {
        let id = text(data.field("retryId"), "retryId")?;
        let attempt = count(data.field("retry"), "retry")?;
        let key = (id.clone(), attempt);
        let turn = data.field("turn").js();
        let step = data.field("step").js();
        if row.event_type == "llm/retry-started" {
            let Some(scheduled) = self.scheduled_retries.get_mut(&key) else {
                return fail("llm/retry-started pairs no prior scheduled attempt");
            };
            if !scheduled.turn.strict_eq(&turn) || !scheduled.step.strict_eq(&step) {
                return fail("llm/retry-started changes scheduled coordinates");
            }
            if scheduled.started {
                return fail("llm/retry-started repeats one scheduled attempt");
            }
            scheduled.started = true;
            return Ok(());
        }
        let expected_step = self.step.unwrap_or(self.next_step - 1.0);
        let at_current = self.turn.is_some_and(|open| turn.is_number(open)) && step.is_number(expected_step);
        if !at_current {
            return fail("llm/retry does not match the current turn and step");
        }
        let provider = data.field("provider").js();
        if !provider.strict_eq(&self.provider) {
            return fail("llm/retry provider does not match the open request/header");
        }
        let provider_key = self.key(provider);
        let policy_key = self.key(data.field("policyKey").js());
        let latest = self.retry_chains.get(&provider_key).and_then(|chains| chains.get(&policy_key));
        let prior = latest
            .and_then(|latest| self.scheduled_retries.get(latest))
            .filter(|latest| latest.turn.strict_eq(&turn) && latest.step.strict_eq(&step));
        let expected = prior.map_or(1, |prior| prior.retry + 1);
        if attempt != expected {
            return fail("llm/retry skips its policy attempt sequence");
        }
        let foreign_id = match prior {
            None => self.retry_ids.contains(&id),
            Some(prior) => prior.retry_id != id,
        };
        if foreign_id {
            return fail("llm/retry must keep one retryId per policy chain");
        }
        self.retry_chains.entry(provider_key).or_default().insert(policy_key, key.clone());
        self.scheduled_retries.insert(key, ScheduledRetry { retry_id: id.clone(), retry: attempt, turn, step, started: false });
        self.retry_ids.insert(id);
        Ok(())
    }

    fn compaction_owner(&mut self, data: Raw<'_>, subject: &str) -> Check<&mut Compaction<'a>> {
        let id = data.field("compactionId").js();
        let command = data.field("sourceCommandId").js();
        match self.compaction.as_mut() {
            Some(current) if Js::String(current.id.as_str().into()).strict_eq(&id) && current.command.strict_eq(&command) => Ok(current),
            _ => fail(format!("{subject} has no matching compaction/start")),
        }
    }

    fn span(&self, row: &Row<'a>, data: Raw<'a>) -> Check {
        let range = record(data.field("shadowedRange"), "compaction shadowedRange")?;
        let start_seq = earlier(range.field("start"), row.seq, "compaction range start")?;
        let start = self.surface.iter().position(|seq| *seq == start_seq);
        let end_seq = earlier(range.field("end"), row.seq, "compaction range end")?;
        let end = self.surface.iter().position(|seq| *seq == end_seq);
        let seqs = array(data.field("shadowedSeqs"), "compaction shadowedSeqs")?;
        let exact = match (start, end) {
            (Some(start), Some(end)) if end >= start => {
                let span = &self.surface[start..=end];
                span.len() == seqs.len() && span.iter().zip(&seqs).all(|(seq, value)| value.js().is_number(*seq as f64))
            }
            _ => false,
        };
        if !exact {
            return fail(format!("{} shadowedSeqs do not name an exact current surface span", row.event_type));
        }
        if self.protected_head.is_some_and(|head| includes_number(&seqs, head)) {
            return fail("compaction cannot shadow the protected system head");
        }
        Ok(())
    }

    fn compact(&mut self, row: &Row<'a>, data: Raw<'a>) -> Check {
        if row.event_type == "compaction/prune" || row.event_type == "compaction/summary" {
            self.span(row, data)?;
        }
        if row.event_type == "compaction/prune" {
            return Ok(());
        }
        if row.event_type == "compaction/start" {
            if self.compaction.is_some() {
                return fail("compaction/start overlaps an open compaction");
            }
            let turn = data.field("turn");
            let owner = if turn.js() == Js::Null { None } else { Some(count(turn, "compaction turn")? as f64) };
            if owner != self.turn {
                return fail("compaction/start does not match the open turn");
            }
            let id = text(data.field("compactionId"), "compactionId")?;
            self.compaction =
                Some(Compaction { id, command: data.field("sourceCommandId").js(), turn: owner, seq: row.seq, summarized: false });
            return Ok(());
        }
        let open_turn = self.turn;
        let current = self.compaction_owner(data, row.event_type)?;
        if current.turn != open_turn {
            return fail(format!("{} does not match the open turn", row.event_type));
        }
        if row.event_type == "compaction/summary" {
            if current.summarized {
                return fail("compaction/summary repeats");
            }
            current.summarized = true;
        } else {
            let owner = match current.turn {
                Some(turn) => data.field("turn").js().is_number(turn),
                None => data.field("turn").js() == Js::Null,
            };
            if !owner {
                return fail("compaction/end changes its owner turn");
            }
            if !data.field("error").is_present() && !current.summarized {
                return fail("successful compaction/end requires one summary");
            }
            self.compaction = None;
        }
        Ok(())
    }

    fn command_done(&self, row: &Row<'a>, data: Raw<'a>) -> Check {
        if !self.commands.contains(&text(data.field("commandId"), "commandId")?) {
            return fail("command/done has no prior command/run");
        }
        let source_seq = data.field("sourceEventSeq");
        if source_seq.is_present() {
            let source = &self.rows[earlier(source_seq, row.seq, "command sourceEventSeq")? as usize];
            if !data.field("kind").is_str("success") || source.event_type == "command/run" || source.event_type == "command/done" {
                return fail("command/done has invalid sourceEventSeq");
            }
        }
        Ok(())
    }

    fn accept(&mut self, row: &Row<'a>) -> Check {
        if !row.known || !is_relationship_type(row.event_type) {
            return Ok(());
        }
        let data = record(row.data, row.event_type)?;
        if STEP_EVENT_TYPES.contains(&row.event_type) {
            self.require_step(row.event_type, data)?;
        }
        if row.event_type.starts_with("turn/") {
            if let Some(compaction) = &self.compaction {
                if !self.orphan_compactions.contains(&compaction.seq) {
                    return fail(format!("{} crosses an open compaction", row.event_type));
                }
            }
        }
        self.fold_surface(row)?;
        let turn = data.field("turn").js();
        match row.event_type {
            "turn/start" => {
                if self.turn.is_some() || !turn.is_number(self.next_turn) {
                    return fail("turn/start does not open the expected turn");
                }
                self.turn = Some(self.next_turn);
                self.next_step = 1.0;
                self.tools.clear();
            }
            "turn/end" => {
                if self.turn.is_none_or(|open| !turn.is_number(open)) || self.step.is_some() {
                    return fail("turn/end does not match the open turn with no open step");
                }
                self.close_tools(row.event_type)?;
                self.turn = None;
                self.next_turn += 1.0;
            }
            "step/start" => {
                let opens = self.turn.is_some_and(|open| turn.is_number(open))
                    && self.step.is_none()
                    && data.field("step").js().is_number(self.next_step);
                if !opens {
                    return fail("step/start does not match the open turn and next step");
                }
                self.step = Some(self.next_step);
            }
            "step/end" => {
                self.require_step(row.event_type, data)?;
                self.close_tools(row.event_type)?;
                self.step = None;
                self.next_step += 1.0;
            }
            "assistant/message" | "tool/call" | "tool/result" => self.tool(row, data)?,
            "developer/message" => self.developer(row, data)?,
            "request/header" => {
                self.require_turn(row.event_type)?;
                let config = record(record(data.field("header"), "request header")?.field("config"), "request config")?;
                self.provider = config.field("provider").js();
            }
            "request/context" => self.require_turn(row.event_type)?,
            "tool/ptc-dispatch-start" | "tool/ptc-dispatch" => self.dispatch(row, data)?,
            "llm/retry" | "llm/retry-started" => self.retry(row, data)?,
            "session/title" | "session/title-llm-request" => title_sources(self.rows, row, data)?,
            "command/run" => {
                let id = text(data.field("commandId"), "commandId")?;
                if !self.commands.insert(id.clone()) {
                    return fail(format!("command/run repeats commandId {id}"));
                }
            }
            "command/done" => self.command_done(row, data)?,
            "compaction/start" | "compaction/summary" | "compaction/end" | "compaction/prune" => self.compact(row, data)?,
            "user/message" => {
                let source = record(data.field("source"), "user message source")?;
                if !row.appends() && source.field("kind").is_str("compact-checkpoint") {
                    self.compaction_owner(source, "compaction checkpoint")?;
                }
            }
            "session/end-seed" => self.compaction = None,
            _ => {}
        }
        Ok(())
    }
}

fn not_started_repair(row: &Row<'_>, data: Raw<'_>, message: Raw<'_>, call_id: &str) -> Check<bool> {
    let error = record(data.field("error"), "not-started error")?;
    if !error.field("name").is_str("ToolNotStartedError")
        || !error.field("code").is_str("TOOL_NOT_STARTED")
        || message.field("isError").js() != Js::Bool(true)
        || row.source_event_seqs.is_present()
    {
        return Ok(false);
    }
    let id = text(message.field("id"), "not-started message id")?;
    if id.starts_with(&format!("forked-tool-result-{call_id}-")) {
        return Ok(true);
    }
    let prefix = format!("interrupted-tool-result-{call_id}-");
    let content = array(message.field("content"), "not-started content")?;
    let Some(suffix) = id.strip_prefix(&prefix) else { return Ok(false) };
    let canonical = suffix == "0" || (!suffix.is_empty() && !suffix.starts_with('0') && suffix.bytes().all(|byte| byte.is_ascii_digit()));
    let safe = suffix.parse::<f64>().is_ok_and(|value| value <= 9_007_199_254_740_991.0);
    let block = content.first().copied().unwrap_or_default();
    Ok(canonical
        && safe
        && content.len() == 1
        && block.is_object()
        && block.field("type").is_str("text")
        && block.field("text").is_str(NOT_STARTED_TEXT))
}

fn title_sources(rows: &[Row<'_>], row: &Row<'_>, data: Raw<'_>) -> Check {
    let references = array(data.field("messageSeqs"), "title messageSeqs")?;
    if row.event_type == "session/title" {
        let user_title = record(data.field("source"), "title source")?.field("kind").is_str("user");
        if references.is_empty() != user_title {
            return fail("session/title messageSeqs must be empty exactly for a user title");
        }
    }
    let mut seen = HashSet::new();
    for value in &references {
        let seq = earlier(*value, row.seq, "title messageSeqs")?;
        let source = &rows[seq as usize];
        let human = !seen.contains(&seq)
            && source.event_type == "user/message"
            && source.known
            && record(record(source.data, "title input")?.field("source"), "title input source")?.field("kind").is_str("user");
        if !human {
            return fail(format!("{} messageSeqs must cite distinct earlier human user/message events", row.event_type));
        }
        seen.insert(seq);
    }
    if row.event_type != "session/title-llm-request" {
        return Ok(());
    }
    let messages = array(data.field("messages"), "title messages")?;
    let message = record(messages.first().copied().unwrap_or_default(), "title message")?;
    let content = array(message.field("content"), "title content")?;
    let block = content.first().copied().unwrap_or_default();
    let represents = !references.is_empty()
        && messages.len() == 1
        && message.field("role").is_str("user")
        && record(message.field("source"), "title source")?.field("kind").is_str("dsh-session-title-llm")
        && content.len() == 1
        && block.is_object()
        && block.field("type").is_str("text");
    if !represents {
        return fail("session/title-llm-request messages do not represent messageSeqs");
    }
    Ok(())
}

/// Validate delivery-marker coordinates, per `validateDeliveryAccepted` for the current generation.
fn delivery_session_id(row: &Row<'_>) -> Check<Option<String>> {
    if row.event_type != "session-log-deepseek/delivery-accepted" {
        return Ok(None);
    }
    let data = row.data;
    if !data.is_object() {
        return fail("delivery-accepted data must be an object");
    }
    let version = data.field("sessionFormatVersion");
    let version = if version.is_present() { count(version, "delivery sessionFormatVersion")? } else { 0 };
    if version != 4 {
        return Ok(None);
    }
    if count(data.field("throughSeq"), "delivery throughSeq")? >= row.seq {
        return fail("delivery throughSeq must precede its marker");
    }
    match data.field("sessionId").as_str() {
        Some(id) if !id.is_empty() => Ok(Some(id.into_owned())),
        _ => fail("delivery requires a nonempty Session id"),
    }
}

/// Validate the generation-wide relationships of a complete current-generation artifact: the
/// inherited end-seed cut agrees with the header, current-generation delivery markers name this
/// Session, and the lifecycle state machine accepts every known event.
/// @param header - the artifact header.
/// @param events - every committed event in log order.
/// @returns the inherited event count, or the first violation.
pub fn assert_released_v4_relationships(header: &SessionHeader, events: &[SessionEvent<'_>]) -> Check<u64> {
    let rows: Vec<Row<'_>> = events.iter().map(Row::new).collect();
    let mut last_inherited_marker = None;
    for row in rows.iter().filter(|row| row.known && row.event_type == "session/end-seed") {
        if row.data.field("inherited").js() == Js::Bool(true) {
            last_inherited_marker = Some(row.seq);
        }
    }
    let cut = match (header.is_seeded, last_inherited_marker) {
        (true, Some(cut)) => cut,
        (false, None) => 0,
        (true, None) => return fail("format v4 seeded header disagrees with its last inherited end-seed marker"),
        (false, Some(_)) => return fail("format v4 unseeded Session contains an inherited end-seed marker"),
    };
    let mut child_ids = HashSet::new();
    let mut child_names = HashSet::new();
    for row in rows.iter().filter(|row| row.known) {
        assert_v4_message_sources(row.event_type, row.data)?;
        if let Some(id) = delivery_session_id(row)? {
            if row.seq >= cut && id != header.id {
                return fail("current-generation delivery marker names the wrong Session");
            }
        }
        if row.event_type == "subagent/catalog" && row.seq >= cut {
            let fact = native_catalog_fact(row.data)?;
            if !child_ids.insert(fact.child_id.clone()) {
                return fail(format!("duplicate catalog child {}", fact.child_id));
            }
            // Sibling names are unique by construction, so a repeated name makes name lookup ambiguous.
            if let Some(name) = fact.name {
                if !child_names.insert(name.clone()) {
                    return fail(format!("duplicate catalog child name {name}"));
                }
            }
        }
    }
    let mut state = Relationships::new(&rows);
    for row in &rows {
        state.accept(row)?;
    }
    Ok(cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(seeded: bool) -> SessionHeader {
        SessionHeader {
            version: 4,
            id: "s".into(),
            created_at: 0,
            cwd: None,
            parent_session: None,
            is_seeded: seeded,
            origin: None,
            delegation_depth: 0,
            agent_preset: None,
        }
    }

    fn check(rows: &[&'static str]) -> Check<u64> {
        let events: Vec<SessionEvent<'static>> = rows.iter().map(|row| SessionEvent::from_row(row).unwrap()).collect();
        assert_released_v4_relationships(&header(false), &events)
    }

    const TURN: [&str; 7] = [
        r#"{"type":"turn/start","seq":0,"time":0,"data":{"turn":1}}"#,
        r#"{"type":"step/start","seq":1,"time":0,"data":{"turn":1,"step":1}}"#,
        r#"{"type":"assistant/message","seq":2,"time":0,"surfaceOp":"append","data":{"turn":1,"step":1,"message":{"role":"assistant","source":{"kind":"llm"},"content":[{"type":"tool-call","id":"c1","name":"read","arguments":"{}"}]}}}"#,
        r#"{"type":"tool/call","seq":3,"time":0,"data":{"turn":1,"step":1,"callId":"c1","name":"read","arguments":"{}"}}"#,
        r#"{"type":"tool/result","seq":4,"time":0,"surfaceOp":"append","data":{"turn":1,"step":1,"message":{"toolCallId":"c1","source":{"kind":"tool","callId":"c1"}}}}"#,
        r#"{"type":"step/end","seq":5,"time":0,"data":{"turn":1,"step":1}}"#,
        r#"{"type":"turn/end","seq":6,"time":0,"data":{"turn":1}}"#,
    ];

    #[test]
    fn accepts_a_complete_tool_turn() {
        assert_eq!(check(&TURN), Ok(0));
    }

    #[test]
    fn rejects_lifecycle_violations() {
        let mut unresolved = TURN.to_vec();
        unresolved.remove(4);
        assert!(check(&unresolved[..4]).is_ok());
        let ended: Vec<_> =
            TURN[..4].iter().copied().chain([r#"{"type":"step/end","seq":4,"time":0,"data":{"turn":1,"step":1}}"#]).collect();
        assert!(check(&ended).unwrap_err().message.contains("unresolved tool call c1"));
        assert!(check(&[r#"{"type":"turn/start","seq":0,"time":0,"data":{"turn":2}}"#]).is_err());
        assert!(check(&[r#"{"type":"step/start","seq":0,"time":0,"data":{"turn":1,"step":1}}"#]).is_err());
        let mismatched = TURN[..3]
            .iter()
            .copied()
            .chain([r#"{"type":"tool/call","seq":3,"time":0,"data":{"turn":1,"step":1,"callId":"c1","name":"write","arguments":"{}"}}"#])
            .collect::<Vec<_>>();
        assert!(check(&mismatched).unwrap_err().message.contains("does not match one advertised tool call"));
    }

    #[test]
    fn tool_additions_must_reference_one_complete_header_definition() {
        let rows = |tools: &'static str| {
            vec![
                r#"{"type":"turn/start","seq":0,"time":0,"data":{"turn":1}}"#,
                r#"{"type":"step/start","seq":1,"time":0,"data":{"turn":1,"step":1}}"#,
                tools,
                r#"{"type":"developer/message","seq":3,"time":0,"surfaceOp":"append","data":{"turn":1,"step":1,"headerSeq":2,"message":{"id":"d","role":"developer","source":{"kind":"tools"},"content":[{"type":"tool-addition","toolName":"ping"}]}}}"#,
            ]
        };
        assert!(check(&rows(r#"{"type":"request/header","seq":2,"time":0,"data":{"header":{"config":{"provider":"p"},"tools":[{"name":"ping","description":"d","parameters":{}}]}}}"#)).is_ok());
        assert!(check(&rows(
            r#"{"type":"request/header","seq":2,"time":0,"data":{"header":{"config":{"provider":"p"},"tools":"{{tools}}"}}}"#
        ))
        .unwrap_err()
        .message
        .contains("must name exactly one tool"));
        assert!(check(&rows(r#"{"type":"request/header","seq":2,"time":0,"data":{"header":{"config":{"provider":"p"},"tools":[{"name":"ping","parameters":{}}]}}}"#)).unwrap_err().message.contains("complete tool definition"));
    }

    #[test]
    fn surface_replacements_must_cover_their_sources() {
        let base = [
            r#"{"type":"user/message","seq":0,"time":0,"surfaceOp":"append","data":{"source":{"kind":"user"}}}"#,
            r#"{"type":"user/message","seq":1,"time":0,"surfaceOp":"append","data":{"source":{"kind":"user"}}}"#,
        ];
        let replace = |sources: &'static str| {
            let mut rows = base.to_vec();
            rows.push(sources);
            rows
        };
        assert!(check(&replace(r#"{"type":"user/message","seq":2,"time":0,"surfaceOp":{"startSeq":0,"endSeq":1},"sourceEventSeqs":[0,1],"data":{"source":{"kind":"user"}}}"#)).is_ok());
        assert!(check(&replace(r#"{"type":"user/message","seq":2,"time":0,"surfaceOp":{"startSeq":0,"endSeq":1},"sourceEventSeqs":[0],"data":{"source":{"kind":"user"}}}"#)).is_err());
        assert!(check(&replace(r#"{"type":"user/message","seq":2,"time":0,"surfaceOp":{"startSeq":1,"endSeq":0},"sourceEventSeqs":[0,1],"data":{"source":{"kind":"user"}}}"#)).is_err());
    }

    #[test]
    fn retries_follow_one_chain_per_policy() {
        let head = [
            r#"{"type":"turn/start","seq":0,"time":0,"data":{"turn":1}}"#,
            r#"{"type":"request/header","seq":1,"time":0,"data":{"header":{"config":{"provider":"p"}}}}"#,
        ];
        let with = |more: &[&'static str]| head.iter().copied().chain(more.iter().copied()).collect::<Vec<_>>();
        let first =
            r#"{"type":"llm/retry","seq":2,"time":0,"data":{"turn":1,"step":0,"provider":"p","policyKey":"k","retryId":"r","retry":1}}"#;
        assert!(check(&with(&[
            first,
            r#"{"type":"llm/retry-started","seq":3,"time":0,"data":{"turn":1,"step":0,"retryId":"r","retry":1}}"#
        ]))
        .is_ok());
        assert!(check(&with(&[
            first,
            r#"{"type":"llm/retry","seq":3,"time":0,"data":{"turn":1,"step":0,"provider":"p","policyKey":"k","retryId":"r","retry":3}}"#
        ]))
        .is_err());
        assert!(check(&with(&[
            r#"{"type":"llm/retry","seq":2,"time":0,"data":{"turn":1,"step":0,"provider":"other","policyKey":"k","retryId":"r","retry":1}}"#
        ]))
        .is_err());
        assert!(
            check(&with(&[r#"{"type":"llm/retry-started","seq":2,"time":0,"data":{"turn":1,"step":0,"retryId":"r","retry":1}}"#])).is_err()
        );
    }

    #[test]
    fn seeded_cut_and_delivery_markers_are_checked() {
        let marker = [r#"{"type":"session/end-seed","seq":0,"time":0,"data":{"inherited":true}}"#];
        let events: Vec<SessionEvent<'static>> = marker.iter().map(|row| SessionEvent::from_row(row).unwrap()).collect();
        assert_eq!(assert_released_v4_relationships(&header(true), &events), Ok(0));
        assert!(assert_released_v4_relationships(&header(false), &events).is_err());
        assert!(assert_released_v4_relationships(&header(true), &[]).is_err());
        assert!(check(&[r#"{"type":"session-log-deepseek/delivery-accepted","seq":0,"time":0,"data":{"sessionFormatVersion":4,"throughSeq":0,"sessionId":"s"}}"#]).is_err());
        assert!(check(&[
            r#"{"type":"turn/start","seq":0,"time":0,"data":{"turn":1}}"#,
            r#"{"type":"session-log-deepseek/delivery-accepted","seq":1,"time":0,"data":{"sessionFormatVersion":4,"throughSeq":0,"sessionId":"other"}}"#,
        ])
        .unwrap_err()
        .message
        .contains("wrong Session"));
    }
}
