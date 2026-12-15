//! Cross-event relationships of a released artifact. Port of `assertReleasedArtifactRelationships`
//! in `packages/session/session-format-v0-to-v1/src/relationships.ts`: turn, step, and tool
//! lifecycles, the surface, retry chains, PTC dispatch pairs, title sources, command runs,
//! delivery markers, and compaction transactions. Payloads have passed their own validation, so
//! values are compared with JavaScript `===` semantics without re-checking their types.

use crate::dispositions::released_v0_disposition;
use crate::payload::record;
use dsh_session_format::value::{fail, strict_eq, string, Check, Object};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const SURFACE_TYPES: [&str; 3] = ["user/message", "assistant/message", "tool/result"];
const TOOL_NOT_STARTED_TEXT: &str =
    "The tool call was interrupted before the Harness recorded it as started. Retry it if it is still needed.";

/// Relationship roles added by a later format while reusing the released validator.
#[derive(Debug, Default, Clone, Copy)]
pub struct Extensions<'a> {
    /// Event types that must occur inside the current open step.
    pub step_events: &'a [&'a str],
    /// Title-request model input was source-validated and preserved across sequence remapping.
    pub preserved_source_title_request_text: bool,
    /// Admit the released resume pattern whose next-turn inbox insert omitted the prior turn/end.
    pub legacy_interrupted_turn_restart: bool,
}

/// The released artifact fields the relationships read.
#[derive(Debug, Clone, Copy)]
pub struct Artifact<'a> {
    /// Header `version` used by the delivery-marker rule.
    pub version: f64,
    /// Header `id`.
    pub id: &'a str,
    /// Whether the header names a parent Session.
    pub has_parent: bool,
    /// Inherited event count.
    pub inherited_event_count: u64,
    /// Dense events, each a JSON object.
    pub events: &'a [Value],
}

#[derive(Debug, Clone)]
struct Compaction {
    id: Option<Value>,
    source_command_id: Option<Value>,
    turn: Option<Value>,
    start_seq: u64,
    summarized: bool,
}

#[derive(Debug)]
struct Lifecycle {
    call_id: String,
    name: Option<Value>,
    arguments: Option<Value>,
    started: bool,
}

#[derive(Debug)]
struct PtcStart {
    root: Option<Value>,
    parent: Option<Value>,
    name: Option<Value>,
    arguments: Option<Value>,
    settled: bool,
}

fn event_object(event: &Value) -> &Object {
    static EMPTY: std::sync::OnceLock<Object> = std::sync::OnceLock::new();
    event.as_object().unwrap_or_else(|| EMPTY.get_or_init(Object::new))
}

fn event_seq(event: &Object) -> u64 {
    event.get("seq").and_then(Value::as_f64).map_or(0, |seq| seq as u64)
}

fn js(value: Option<&Value>) -> String {
    value.map_or_else(|| "undefined".into(), Value::to_string)
}

fn num(value: f64) -> Value {
    Value::from(value as u64)
}

/// `deepEqualJson`: `===` on primitives, structural equality on arrays and objects.
fn deep_equal(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (Some(Value::Array(left)), Some(Value::Array(right))) => {
            left.len() == right.len() && left.iter().zip(right).all(|(left, right)| deep_equal(Some(left), Some(right)))
        }
        (Some(Value::Object(left)), Some(Value::Object(right))) => {
            left.len() == right.len() && left.iter().all(|(key, value)| right.contains_key(key) && deep_equal(Some(value), right.get(key)))
        }
        _ => strict_eq(left, right),
    }
}

/// Validate cross-event relationships required to construct one current Session safely.
/// @param artifact - a complete normalized v0 or exact current v1 artifact, or a later
///   generation's relationship view.
/// @param extensions - later-generation event roles interpreted by the calling format owner.
/// @returns `Ok`, or the first relationship violation.
pub fn assert_released_artifact_relationships(artifact: Artifact<'_>, extensions: Extensions<'_>) -> Check {
    let mut open_turn = Value::Null;
    let mut open_step = Value::Null;
    let mut open_step_provider: Option<Value> = None;
    let mut next_turn = 1.0;
    let mut next_step = 1.0;
    let mut surface: Vec<u64> = Vec::new();
    let mut open_compaction: Option<Compaction> = None;
    let stale_compaction_starts = inherited_orphan_compaction_starts(artifact.events);
    let mut retries: Vec<&Object> = Vec::new();
    let mut retry_starts: HashSet<String> = HashSet::new();
    let mut ptc_roots: HashMap<String, Option<Value>> = HashMap::new();
    let mut ptc_starts: HashMap<String, PtcStart> = HashMap::new();
    let mut lifecycles: Vec<Lifecycle> = Vec::new();
    let mut command_runs: HashSet<String> = HashSet::new();

    for value in artifact.events {
        let event = event_object(value);
        let event_type = string(event.get("type")).unwrap_or_default();
        let seq = event_seq(event);
        let extension_step_event = extensions.step_events.contains(&event_type);
        if released_v0_disposition(event_type).is_none() && !extension_step_event {
            continue;
        }
        let data = record(event.get("data"), format_args!("{event_type} {seq} data"))?;
        if SURFACE_TYPES.contains(&event_type) {
            apply_surface(&mut surface, event, event_type)?;
        }
        if matches!(event_type, "turn/start" | "turn/end")
            && open_compaction.as_ref().is_some_and(|open| !stale_compaction_starts.contains(&open.start_seq))
        {
            return fail(format!("{event_type} crosses an open compaction"));
        }
        if extension_step_event {
            require_open_step(event_type, data, &open_turn, &open_step)?;
            continue;
        }
        match event_type {
            "turn/start" => {
                if extensions.legacy_interrupted_turn_restart
                    && open_turn.is_number()
                    && open_step.is_null()
                    && strict_eq(data.get("turn"), Some(&num(open_turn.as_f64().unwrap_or_default() + 1.0)))
                    && open_turn.as_f64() == Some(next_turn)
                {
                    let previous = seq.checked_sub(1).and_then(|index| artifact.events.get(index as usize)).map(event_object);
                    if let Some(previous) = previous.filter(|previous| string(previous.get("type")) == Some("agent/inbox/spliced")) {
                        let splice = record(previous.get("data"), format_args!("agent/inbox/spliced {} data", event_seq(previous)))?;
                        if splice.get("target") == Some(&Value::from("next-turn"))
                            && splice.get("inserted").and_then(Value::as_array).is_some_and(|inserted| !inserted.is_empty())
                        {
                            open_turn = Value::Null;
                            next_turn += 1.0;
                        }
                    }
                }
                if !open_turn.is_null() || !strict_eq(data.get("turn"), Some(&num(next_turn))) {
                    return fail(format!("turn/start {} does not open expected turn {next_turn}", js(data.get("turn"))));
                }
                open_turn = data.get("turn").cloned().unwrap_or(Value::Null);
                open_step = Value::Null;
                lifecycles.clear();
                next_step = 1.0;
            }
            "turn/end" => {
                if !strict_eq(Some(&open_turn), data.get("turn")) {
                    return fail(format!("turn/end {} has no matching open turn", js(data.get("turn"))));
                }
                assert_no_unresolved_tools(&lifecycles, "turn/end")?;
                if !open_step.is_null() {
                    return fail(format!("turn/end {} crosses an open step", js(data.get("turn"))));
                }
                open_turn = Value::Null;
                next_turn += 1.0;
            }
            "step/start" => {
                if !strict_eq(Some(&open_turn), data.get("turn"))
                    || !open_step.is_null()
                    || !strict_eq(data.get("step"), Some(&num(next_step)))
                {
                    return fail(format!("{event_type} does not match the open turn and next step"));
                }
                open_step = data.get("step").cloned().unwrap_or(Value::Null);
            }
            "step/end" => {
                require_open_step(event_type, data, &open_turn, &open_step)?;
                assert_no_unresolved_tools(&lifecycles, "step/end")?;
                lifecycles.clear();
                open_step = Value::Null;
                next_step += 1.0;
            }
            "assistant/chunk" => require_open_step(event_type, data, &open_turn, &open_step)?,
            "assistant/message" => {
                require_open_step(event_type, data, &open_turn, &open_step)?;
                let message = record(data.get("message"), format_args!("assistant/message {seq} message"))?;
                for block in message.get("content").and_then(Value::as_array).into_iter().flatten() {
                    if block.get("type") != Some(&Value::from("tool-call")) {
                        continue;
                    }
                    let call_id = string(block.get("id")).unwrap_or_default().to_owned();
                    if lifecycles.iter().any(|lifecycle| lifecycle.call_id == call_id) {
                        return fail(format!("assistant/message repeats advertised tool call {call_id}"));
                    }
                    lifecycles.push(Lifecycle {
                        call_id,
                        name: block.get("name").cloned(),
                        arguments: block.get("arguments").cloned(),
                        started: false,
                    });
                }
            }
            "tool/call" => {
                require_open_step(event_type, data, &open_turn, &open_step)?;
                let call_id = string(data.get("callId"));
                let lifecycle = call_id.and_then(|call_id| lifecycles.iter_mut().find(|lifecycle| lifecycle.call_id == call_id));
                match lifecycle {
                    Some(lifecycle)
                        if !lifecycle.started
                            && strict_eq(lifecycle.name.as_ref(), data.get("name"))
                            && strict_eq(lifecycle.arguments.as_ref(), data.get("arguments")) =>
                    {
                        lifecycle.started = true;
                    }
                    _ => return fail(format!("tool/call {} does not match one advertised tool call", call_id.unwrap_or("undefined"))),
                }
            }
            "tool/result" => {
                if event.get("surfaceOp") == Some(&Value::from("append")) {
                    require_open_step(event_type, data, &open_turn, &open_step)?;
                    let message = record(data.get("message"), format_args!("tool/result {seq} message"))?;
                    let source = record(message.get("source"), format_args!("tool/result {seq} source"))?;
                    let call_id = string(source.get("callId")).unwrap_or_default();
                    let error = match data.get("error") {
                        None => None,
                        Some(error) => Some(record(Some(error), format_args!("tool/result {seq} error"))?),
                    };
                    let Some(index) = lifecycles.iter().position(|lifecycle| lifecycle.call_id == call_id) else {
                        return fail(format!("tool/result {call_id} has no advertised tool lifecycle"));
                    };
                    if !lifecycles[index].started && !is_exact_tool_not_started_repair(event, message, call_id, seq, error) {
                        return fail(format!("tool/result {call_id} is not the exact TOOL_NOT_STARTED repair"));
                    }
                    lifecycles.remove(index);
                } else if open_turn.is_null() {
                    return fail("tool/result replacement is outside an open turn");
                }
            }
            "request/header" => {
                if open_turn.is_null() {
                    return fail(format!("{event_type} is outside an open turn"));
                }
                open_step_provider =
                    data.get("header").and_then(|header| header.get("config")).and_then(|config| config.get("provider")).cloned();
            }
            "request/context" => {
                if open_turn.is_null() {
                    return fail(format!("{event_type} is outside an open turn"));
                }
            }
            "tool/code-dispatch-start" | "tool/code-dispatch" => {
                if open_turn.is_null() {
                    return fail(format!("{event_type} is outside an open turn"));
                }
                let root = data.get("rootCallId").cloned();
                let parent = data.get("parentCallId").cloned();
                let child = js_key(data.get("subCallId"));
                if let Some(known) = ptc_roots.get(&child) {
                    if !strict_eq(known.as_ref(), root.as_ref()) {
                        return fail(format!("{event_type} changes its rootCallId"));
                    }
                }
                let parent_root = ptc_roots.get(&js_key(parent.as_ref()));
                if !strict_eq(parent.as_ref(), root.as_ref()) && !parent_root.is_some_and(|known| strict_eq(known.as_ref(), root.as_ref()))
                {
                    return fail(format!("{event_type} parentCallId does not belong to rootCallId"));
                }
                if event_type == "tool/code-dispatch-start" {
                    if ptc_starts.contains_key(&child) {
                        return fail("tool/code-dispatch-start repeats subCallId");
                    }
                    let start = PtcStart {
                        root: root.clone(),
                        parent,
                        name: data.get("name").cloned(),
                        arguments: data.get("arguments").cloned(),
                        settled: false,
                    };
                    ptc_starts.insert(child.clone(), start);
                } else {
                    let Some(start) = ptc_starts.get_mut(&child).filter(|start| !start.settled) else {
                        return fail("tool/code-dispatch has no unique start");
                    };
                    if !strict_eq(start.root.as_ref(), root.as_ref())
                        || !strict_eq(start.parent.as_ref(), parent.as_ref())
                        || !strict_eq(start.name.as_ref(), data.get("name"))
                        || !deep_equal(start.arguments.as_ref(), data.get("arguments"))
                    {
                        return fail("tool/code-dispatch does not match its start");
                    }
                    start.settled = true;
                }
                ptc_roots.insert(child, root);
            }
            "llm/retry" => {
                let expected_step = if open_step.is_null() { num(next_step - 1.0) } else { open_step.clone() };
                if !strict_eq(Some(&open_turn), data.get("turn"))
                    || !strict_eq(data.get("step"), Some(&expected_step))
                    || open_turn.is_null()
                {
                    return fail("llm/retry does not match the current turn and step");
                }
                if !strict_eq(data.get("provider"), open_step_provider.as_ref()) {
                    return fail("llm/retry provider does not match the open request/header");
                }
                assert_retry_chain(&retries, data)?;
                retries.push(data);
            }
            "llm/retry-started" => {
                let scheduled = retries
                    .iter()
                    .find(|prior| strict_eq(prior.get("retryId"), data.get("retryId")) && strict_eq(prior.get("retry"), data.get("retry")));
                let Some(prior) = scheduled else { return fail("llm/retry-started pairs no prior scheduled attempt") };
                if !strict_eq(prior.get("turn"), data.get("turn")) || !strict_eq(prior.get("step"), data.get("step")) {
                    return fail("llm/retry-started does not match its scheduled turn and step");
                }
                let key = format!("{}\0{}", js(data.get("retryId")), js(data.get("retry")));
                if !retry_starts.insert(key) {
                    return fail("llm/retry-started repeats one scheduled attempt");
                }
            }
            "session/title" | "session/title-llm-request" => {
                assert_title_sources(artifact.events, event_type, seq, data, !extensions.preserved_source_title_request_text)?;
            }
            "command/run" => {
                let id = js_key(data.get("commandId"));
                if !command_runs.insert(id.clone()) {
                    return fail(format!("command/run repeats commandId {id}"));
                }
            }
            "command/done" => {
                let id = js_key(data.get("commandId"));
                if !command_runs.contains(&id) {
                    return fail(format!("command/done {id} has no prior command/run"));
                }
                if let Some(source_seq) = data.get("sourceEventSeq") {
                    let source = index(artifact.events, source_seq).map(event_object);
                    let source_type = source.and_then(|source| string(source.get("type")));
                    if data.get("kind") != Some(&Value::from("success")) || matches!(source_type, Some("command/run" | "command/done")) {
                        return fail(format!("command/done {id} has invalid sourceEventSeq"));
                    }
                }
            }
            "session-log-deepseek/delivery-accepted" => {
                let accepted = match data.get("sessionFormatVersion") {
                    None | Some(Value::Null) => Value::from(0),
                    Some(version) => version.clone(),
                };
                if accepted.as_f64() == Some(artifact.version) {
                    let inherited = artifact.has_parent && seq < artifact.inherited_event_count;
                    if !inherited && string(data.get("sessionId")) != Some(artifact.id) {
                        return fail("current-generation delivery marker names the wrong Session");
                    }
                }
            }
            "compaction/start" => {
                if open_compaction.is_some() {
                    return fail("compaction/start overlaps an open compaction");
                }
                assert_compaction_turn(data.get("turn"), &open_turn, "compaction/start")?;
                open_compaction = Some(Compaction {
                    id: data.get("compactionId").cloned(),
                    source_command_id: data.get("sourceCommandId").cloned(),
                    turn: data.get("turn").cloned(),
                    start_seq: seq,
                    summarized: false,
                });
            }
            "compaction/summary" => {
                let open = assert_compaction_owner(open_compaction.as_mut(), data, "compaction/summary")?;
                assert_compaction_turn(open.turn.as_ref(), &open_turn, "compaction/summary")?;
                if open.summarized {
                    return fail("compaction/summary repeats");
                }
                assert_current_surface_span(&surface, data, "compaction/summary")?;
                open.summarized = true;
            }
            "compaction/end" => {
                let open = assert_compaction_owner(open_compaction.as_mut(), data, "compaction/end")?;
                if !strict_eq(data.get("turn"), open.turn.as_ref()) {
                    return fail("compaction/end changes its owner turn");
                }
                assert_compaction_turn(open.turn.as_ref(), &open_turn, "compaction/end")?;
                if !data.contains_key("error") && !open.summarized {
                    return fail("successful compaction/end requires one summary");
                }
                open_compaction = None;
            }
            "compaction/prune" => assert_current_surface_span(&surface, data, "compaction/prune")?,
            "user/message" => {
                let source = record(data.get("source"), format_args!("user/message {seq} source"))?;
                if event.get("surfaceOp") != Some(&Value::from("append"))
                    && source.get("kind") == Some(&Value::from("plugin"))
                    && source.get("plugin") == Some(&Value::from("compact"))
                {
                    assert_compaction_owner(open_compaction.as_mut(), source, &format!("compaction checkpoint at seq {seq}"))?;
                }
            }
            // An unmatched inherited transaction belongs to the ended source lifecycle.
            "session/end-seed" => open_compaction = None,
            _ => {}
        }
    }
    Ok(())
}

/// A JavaScript `Map` key for a value that payload validation made a string.
fn js_key(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        other => format!("\u{0}{}", js(other)),
    }
}

/// `events[value]` for a JavaScript array index.
fn index<'a>(events: &'a [Value], value: &Value) -> Option<&'a Value> {
    let position = value.as_f64().filter(|position| position.fract() == 0.0 && *position >= 0.0)?;
    events.get(position as usize)
}

fn inherited_orphan_compaction_starts(events: &[Value]) -> HashSet<u64> {
    let mut stale = HashSet::new();
    let mut open = None;
    for event in events.iter().map(event_object) {
        match string(event.get("type")) {
            Some("compaction/start") => open = Some(event_seq(event)),
            Some("compaction/end") => open = None,
            Some("session/end-seed") => {
                if let Some(open) = open.take() {
                    stale.insert(open);
                }
            }
            _ => {}
        }
    }
    stale
}

fn assert_retry_chain(retries: &[&Object], data: &Object) -> Check {
    let prior = retries
        .iter()
        .rev()
        .find(|candidate| ["turn", "step", "provider", "policyKey"].iter().all(|key| strict_eq(candidate.get(*key), data.get(*key))));
    let previous = prior.and_then(|prior| prior.get("retry")).map_or(Some(0.0), Value::as_f64);
    let expected = previous.map(|previous| previous + 1.0);
    if data.get("retry").and_then(Value::as_f64) != expected || expected.is_none() {
        let text = expected.map_or_else(|| "NaN".into(), |expected| Value::from(expected as u64).to_string());
        return fail(format!("llm/retry must use retry {text}"));
    }
    if let Some(prior) = prior {
        if !strict_eq(prior.get("retryId"), data.get("retryId")) {
            return fail("llm/retry must preserve retryId across one policy chain");
        }
    } else if retries.iter().any(|candidate| strict_eq(candidate.get("retryId"), data.get("retryId"))) {
        return fail(format!("llm/retry reuses retryId {} across policy chains", js(data.get("retryId"))));
    }
    Ok(())
}

fn require_open_step(event_type: &str, data: &Object, open_turn: &Value, open_step: &Value) -> Check {
    if !strict_eq(data.get("turn"), Some(open_turn))
        || !strict_eq(data.get("step"), Some(open_step))
        || open_turn.is_null()
        || open_step.is_null()
    {
        return fail(format!("{event_type} does not match an open turn and step"));
    }
    Ok(())
}

fn assert_no_unresolved_tools(lifecycles: &[Lifecycle], boundary: &str) -> Check {
    match lifecycles.first() {
        Some(unresolved) => fail(format!("{boundary} leaves unresolved tool call {}", unresolved.call_id)),
        None => Ok(()),
    }
}

fn is_exact_tool_not_started_repair(event: &Object, message: &Object, call_id: &str, seq: u64, error: Option<&Object>) -> bool {
    let block = message.get("content").and_then(Value::as_array).and_then(|content| content.first());
    let repair = block.and_then(|block| block.get("content")).and_then(Value::as_array);
    let first = repair.and_then(|repair| repair.first());
    error.is_some_and(|error| {
        error.get("name") == Some(&Value::from("ToolNotStartedError")) && error.get("code") == Some(&Value::from("TOOL_NOT_STARTED"))
    }) && !event.contains_key("sourceEventSeqs")
        && message.get("id") == Some(&Value::from(format!("interrupted-tool-result-{call_id}-{seq}")))
        && block.and_then(|block| block.get("isError")) == Some(&Value::Bool(true))
        && repair.is_some_and(|repair| repair.len() == 1)
        && first.and_then(|first| first.get("type")) == Some(&Value::from("text"))
        && first.and_then(|first| first.get("text")) == Some(&Value::from(TOOL_NOT_STARTED_TEXT))
}

fn position(surface: &[u64], value: Option<&Value>) -> Option<usize> {
    let target = value?.as_f64()?;
    surface.iter().position(|seq| *seq as f64 == target)
}

fn apply_surface(surface: &mut Vec<u64>, event: &Object, event_type: &str) -> Check {
    let Some(operation) = event.get("surfaceOp") else { return fail(format!("{event_type} requires a surfaceOp marker")) };
    let seq = event_seq(event);
    if operation == "append" {
        surface.push(seq);
        return Ok(());
    }
    let start = position(surface, operation.get("start"));
    let end = position(surface, operation.get("end"));
    let (Some(start), Some(end)) = (start, end.filter(|end| start.is_some_and(|start| *end >= start))) else {
        return fail(format!("{event_type} replacement range is not on the current surface"));
    };
    let sources: Vec<f64> = event
        .get("sourceEventSeqs")
        .and_then(Value::as_array)
        .map(|seqs| seqs.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default();
    if surface[start..=end].iter().any(|shadowed| !sources.contains(&(*shadowed as f64))) {
        return fail(format!("{event_type} replacement sourceEventSeqs omit a shadowed surface node"));
    }
    surface.splice(start..=end, [seq]);
    Ok(())
}

fn assert_title_sources(events: &[Value], event_type: &str, seq: u64, data: &Object, validate_framed_text: bool) -> Check {
    let seqs = data.get("messageSeqs").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    if event_type == "session/title" {
        let title_source = record(data.get("source"), format_args!("session/title {seq} source"))?;
        if seqs.is_empty() != (title_source.get("kind") == Some(&Value::from("user"))) {
            return fail(format!("session/title {seq} messageSeqs must be empty exactly for a user title"));
        }
    }
    let human = || fail(format!("{event_type} {seq} messageSeqs must cite earlier human user/message events"));
    let mut selected = Vec::with_capacity(seqs.len());
    for source_seq in seqs {
        let Some(source) = index(events, source_seq).map(event_object).filter(|source| string(source.get("type")) == Some("user/message"))
        else {
            return human();
        };
        let source_data = record(source.get("data"), format_args!("user/message {} data", js(Some(source_seq))))?;
        let message_source = record(source_data.get("source"), format_args!("user/message {} source", js(Some(source_seq))))?;
        if message_source.get("kind") != Some(&Value::from("user")) {
            return human();
        }
        let text = source_data
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|block| block.get("type") == Some(&Value::from("text")))
            .filter_map(|block| string(block.get("text")))
            .collect::<Vec<_>>()
            .join("\n");
        selected.push(json!({"seq": source_seq, "text": text}));
    }
    if event_type != "session/title-llm-request" {
        return Ok(());
    }
    let mismatch = || fail("session/title-llm-request messages do not represent messageSeqs");
    let messages = data.get("messages").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let message = messages.first();
    let content = message.and_then(|message| message.get("content")).and_then(Value::as_array);
    let source = match message {
        Some(message) => Some(record(message.get("source"), "session/title-llm-request message source")?),
        None => None,
    };
    if messages.len() != 1
        || message.and_then(|message| message.get("role")) != Some(&Value::from("user"))
        || content.is_none_or(|content| content.len() != 1)
        || source.and_then(|source| source.get("kind")) != Some(&Value::from("plugin"))
        || source.and_then(|source| source.get("plugin")) != Some(&Value::from("dsh-session-title-llm"))
    {
        return mismatch();
    }
    let framed = content.and_then(|content| content.first());
    let expected = format!("Generate the session title from this JSON array of human messages:\n{}", Value::Array(selected));
    if framed.and_then(|framed| framed.get("type")) != Some(&Value::from("text"))
        || validate_framed_text && framed.and_then(|framed| framed.get("text")) != Some(&Value::from(expected))
    {
        return mismatch();
    }
    Ok(())
}

fn assert_compaction_owner<'a>(open: Option<&'a mut Compaction>, data: &Object, subject: &str) -> Check<&'a mut Compaction> {
    match open {
        Some(open)
            if strict_eq(data.get("compactionId"), open.id.as_ref())
                && strict_eq(data.get("sourceCommandId"), open.source_command_id.as_ref()) =>
        {
            Ok(open)
        }
        _ => fail(format!("{subject} has no matching compaction/start")),
    }
}

fn assert_compaction_turn(owner: Option<&Value>, open_turn: &Value, subject: &str) -> Check {
    let mismatch = match owner {
        Some(Value::Null) => !open_turn.is_null(),
        owner => !strict_eq(owner, Some(open_turn)),
    };
    if mismatch {
        return fail(format!("{subject} does not match the open turn"));
    }
    Ok(())
}

fn assert_current_surface_span(surface: &[u64], data: &Object, subject: &str) -> Check {
    let range = data.get("shadowedRange");
    let start = position(surface, range.and_then(|range| range.get("start")));
    let end = position(surface, range.and_then(|range| range.get("end")));
    let expected = match (start, end) {
        (Some(start), Some(end)) if end >= start => &surface[start..=end],
        _ => &[],
    };
    let seqs = data.get("shadowedSeqs").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    if expected.len() != seqs.len() || expected.iter().zip(seqs).any(|(expected, seq)| seq.as_f64() != Some(*expected as f64)) {
        return fail(format!("{subject} shadowedSeqs do not name an exact current surface span"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(events: &[Value]) -> Check {
        let artifact = Artifact { version: 1.0, id: "s", has_parent: false, inherited_event_count: 0, events };
        assert_released_artifact_relationships(artifact, Extensions::default())
    }

    fn turn(rows: &[Value]) -> Vec<Value> {
        let mut events = vec![
            json!({"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}),
            json!({"type":"step/start","seq":1,"time":1,"data":{"turn":1,"step":1}}),
        ];
        events.extend(rows.iter().cloned());
        let next = events.len();
        events.push(json!({"type":"step/end","seq":next,"time":1,"data":{"turn":1,"step":1}}));
        events.push(json!({"type":"turn/end","seq":next + 1,"time":1,"data":{"turn":1,"reason":{"kind":"completed"}}}));
        events
    }

    #[test]
    fn requires_advertised_tool_calls_to_resolve() {
        let message = json!({"type":"assistant/message","seq":2,"time":1,"surfaceOp":"append","data":{"turn":1,"step":1,"message":{"id":"a","role":"assistant","content":[{"type":"tool-call","id":"c","name":"t","arguments":"{}"}],"source":{"kind":"model"}}}});
        let error = check(&turn(&[message])).unwrap_err();
        assert_eq!(error.message, "step/end leaves unresolved tool call c");
    }

    #[test]
    fn turns_must_open_in_order() {
        let events = [json!({"type":"turn/start","seq":0,"time":1,"data":{"turn":2}})];
        assert_eq!(check(&events).unwrap_err().message, "turn/start 2 does not open expected turn 1");
        assert!(check(&turn(&[])).is_ok());
    }
}
