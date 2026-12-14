//! Interrupted-turn closers. Port of `packages/core/session/src/repair.ts` for the `interrupted`
//! cause: a log whose final turn never ended receives synthetic error results for its unanswered
//! tool calls, then a `step/end` for an open step and a `turn/end` with reason `interrupted`.

use crate::json::Raw;
use crate::SessionEvent;
use dsh_js_text::{js_string, write_json_number, write_json_string};
use serde::Deserialize;
use std::borrow::Cow;

const STARTED_TEXT: &str = "The tool call was interrupted after it was recorded, but no result was durably recorded. Its outcome is unknown. Decide whether to retry from the tool semantics: retry only if the operation is read-only or idempotent; if it may have side effects, first verify external state or ask the user. Do not retry blindly.";
const NOT_STARTED_TEXT: &str = "The tool call was interrupted before the Harness recorded it as started. Retry it if it is still needed.";

#[derive(Deserialize)]
struct Turn<'a> {
    #[serde(borrow)]
    turn: Raw<'a>,
}

#[derive(Deserialize)]
struct Step<'a> {
    #[serde(borrow)]
    step: Raw<'a>,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(rename = "type", borrow)]
    block_type: Cow<'a, str>,
    #[serde(borrow, default)]
    id: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct AssistantMessage<'a> {
    #[serde(borrow)]
    turn: Raw<'a>,
    #[serde(borrow)]
    step: Raw<'a>,
    #[serde(borrow)]
    message: AssistantBody<'a>,
}

#[derive(Deserialize)]
struct AssistantBody<'a> {
    #[serde(borrow)]
    content: Vec<Block<'a>>,
}

#[derive(Deserialize)]
struct ToolCall<'a> {
    #[serde(rename = "callId", borrow)]
    call_id: Cow<'a, str>,
}

#[derive(Deserialize)]
struct ToolResult<'a> {
    #[serde(borrow)]
    turn: Raw<'a>,
    #[serde(borrow)]
    step: Raw<'a>,
    #[serde(borrow)]
    message: ToolResultMessage<'a>,
}

#[derive(Deserialize)]
struct ToolResultMessage<'a> {
    #[serde(borrow)]
    source: ToolResultSource<'a>,
}

#[derive(Deserialize)]
struct ToolResultSource<'a> {
    #[serde(rename = "callId", borrow)]
    call_id: Cow<'a, str>,
}

/// One unanswered tool request: its turn and step as raw JSON, and the `tool/call` seq once started.
struct Pending<'a> {
    call_id: Cow<'a, str>,
    turn: &'a str,
    step: &'a str,
    call_seq: Option<u64>,
}

fn raw<'a>(value: &Raw<'a>) -> &'a str {
    value.0.unwrap_or("null")
}

/// JavaScript `===` between two JSON scalars given as raw text.
fn strict_eq(left: &str, right: &str) -> bool {
    match (sonic_rs::from_str::<f64>(left), sonic_rs::from_str::<f64>(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right && !left.starts_with(['{', '[']),
    }
}

fn decode<'a, T: Deserialize<'a>>(event: &SessionEvent<'a>) -> Result<T, String> {
    event.data_as().map_err(|error| format!("{} at seq {}: {error}", event.event_type, event.seq))
}

/// `interruptedTurnClosers`: the synthetic rows that close an interrupted final turn.
/// @param events - the stored log in seq order.
/// @returns the closer rows as JSON text, in order; empty when the log has no open turn; or the
/// error for a payload the scan cannot read.
pub fn interrupted_turn_closers<'a>(events: impl IntoIterator<Item = SessionEvent<'a>>) -> Result<Vec<String>, String> {
    let mut open_turn: Option<&'a str> = None;
    let mut open_step: Option<&'a str> = None;
    let mut pending: Vec<Pending<'a>> = Vec::new();
    let mut last: Option<(u64, f64)> = None;
    for event in events {
        last = Some((event.seq, event.time));
        match event.event_type.as_ref() {
            "turn/start" => {
                pending.clear();
                open_turn = Some(raw(&decode::<Turn<'a>>(&event)?.turn));
                open_step = None;
            }
            "turn/end" => {
                pending.clear();
                open_turn = None;
                open_step = None;
            }
            "step/start" => open_step = Some(raw(&decode::<Step<'a>>(&event)?.step)),
            "step/end" => {
                pending.clear();
                open_step = None;
            }
            "assistant/message" => {
                let data: AssistantMessage<'a> = decode(&event)?;
                let (turn, step) = (raw(&data.turn), raw(&data.step));
                for block in data.message.content.into_iter().filter(|block| block.block_type == "tool-call") {
                    let call_id =
                        block.id.ok_or_else(|| format!("assistant/message at seq {} has a tool call without an id", event.seq))?;
                    // `Map#set` on an existing key keeps its insertion position.
                    match pending.iter_mut().find(|entry| entry.call_id == call_id) {
                        Some(entry) => *entry = Pending { call_id, turn, step, call_seq: None },
                        None => pending.push(Pending { call_id, turn, step, call_seq: None }),
                    }
                }
            }
            "tool/call" => {
                let data: ToolCall<'a> = decode(&event)?;
                if let Some(entry) = pending.iter_mut().find(|entry| entry.call_id == data.call_id) {
                    entry.call_seq = Some(event.seq);
                }
            }
            "tool/result" => {
                let data: ToolResult<'a> = decode(&event)?;
                let append = Raw(event.surface_op).is_str("append");
                let (turn, step) = (raw(&data.turn), raw(&data.step));
                let call_id = data.message.source.call_id;
                if let Some(index) = pending.iter().position(|entry| entry.call_id == call_id) {
                    let entry = &pending[index];
                    if append && strict_eq(entry.turn, turn) && strict_eq(entry.step, step) {
                        pending.remove(index);
                    }
                }
            }
            _ => {}
        }
    }
    let (Some(turn), Some((last_seq, time))) = (open_turn, last) else { return Ok(Vec::new()) };
    let mut rows = Vec::new();
    let mut seq = last_seq + 1;
    for entry in &pending {
        rows.push(tool_result_row(entry, seq, time));
        seq += 1;
    }
    if let Some(step) = open_step {
        rows.push(envelope("step/end", seq, time, &format!("{{\"turn\":{turn},\"step\":{step}}}")));
        seq += 1;
    }
    rows.push(envelope("turn/end", seq, time, &format!("{{\"turn\":{turn},\"reason\":{{\"kind\":\"interrupted\"}}}}")));
    Ok(rows)
}

fn envelope(event_type: &str, seq: u64, time: f64, data: &str) -> String {
    let mut row = format!("{{\"type\":\"{event_type}\",\"seq\":{seq},\"time\":");
    write_json_number(&mut row, time);
    row.push_str(",\"data\":");
    row.push_str(data);
    row.push('}');
    row
}

fn tool_result_row(entry: &Pending<'_>, seq: u64, time: f64) -> String {
    let call_id = js_string(&entry.call_id);
    let quoted = {
        let mut quoted = String::new();
        write_json_string(&mut quoted, &call_id);
        quoted
    };
    let mut id = String::new();
    write_json_string(&mut id, &js_string(&format!("interrupted-tool-result-{}-{seq}", entry.call_id)));
    let mut text = String::new();
    let started = entry.call_seq.is_some();
    write_json_string(&mut text, &js_string(if started { STARTED_TEXT } else { NOT_STARTED_TEXT }));
    let error = if started {
        r#"{"name":"ToolOutcomeUnknownError","code":"TOOL_OUTCOME_UNKNOWN"}"#
    } else {
        r#"{"name":"ToolNotStartedError","code":"TOOL_NOT_STARTED"}"#
    };
    let data = format!(
        r#"{{"turn":{},"step":{},"message":{{"id":{id},"role":"tool","toolCallId":{quoted},"isError":true,"source":{{"kind":"tool","callId":{quoted}}},"content":[{{"type":"text","text":{text}}}]}},"error":{error}}}"#,
        entry.turn, entry.step
    );
    let mut row = envelope("tool/result", seq, time, &data);
    row.pop();
    row.push_str(",\"surfaceOp\":\"append\"");
    if let Some(call_seq) = entry.call_seq {
        row.push_str(&format!(",\"sourceEventSeqs\":[{call_seq}]"));
    }
    row.push('}');
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    fn closers(rows: &[&'static str]) -> Vec<String> {
        interrupted_turn_closers(rows.iter().map(|row| SessionEvent::from_row(row).unwrap())).unwrap()
    }

    #[test]
    fn a_balanced_log_needs_no_closers() {
        assert!(closers(&[]).is_empty());
        assert!(closers(&[
            r#"{"type":"turn/start","seq":0,"time":5,"data":{"turn":1}}"#,
            r#"{"type":"turn/end","seq":1,"time":6,"data":{"turn":1}}"#,
        ])
        .is_empty());
    }

    #[test]
    fn an_open_turn_closes_its_calls_step_and_turn() {
        let rows = closers(&[
            r#"{"type":"turn/start","seq":0,"time":5,"data":{"turn":1}}"#,
            r#"{"type":"step/start","seq":1,"time":6,"data":{"turn":1,"step":1}}"#,
            r#"{"type":"assistant/message","seq":2,"time":7,"data":{"turn":1,"step":1,"message":{"content":[{"type":"tool-call","id":"a"},{"type":"text","text":"x"},{"type":"tool-call","id":"b"}]}}}"#,
            r#"{"type":"tool/call","seq":3,"time":8,"data":{"callId":"b"}}"#,
        ]);
        assert_eq!(rows.len(), 4);
        assert!(rows[0].starts_with(
            r#"{"type":"tool/result","seq":4,"time":8,"data":{"turn":1,"step":1,"message":{"id":"interrupted-tool-result-a-4""#
        ));
        assert!(rows[0].ends_with(r#""error":{"name":"ToolNotStartedError","code":"TOOL_NOT_STARTED"}},"surfaceOp":"append"}"#));
        assert!(rows[1].ends_with(r#""surfaceOp":"append","sourceEventSeqs":[3]}"#));
        assert_eq!(rows[2], r#"{"type":"step/end","seq":6,"time":8,"data":{"turn":1,"step":1}}"#);
        assert_eq!(rows[3], r#"{"type":"turn/end","seq":7,"time":8,"data":{"turn":1,"reason":{"kind":"interrupted"}}}"#);
        for row in &rows {
            sonic_rs::from_str::<sonic_rs::Value>(row).unwrap();
        }
    }

    #[test]
    fn an_appended_result_in_the_same_step_answers_its_call() {
        let rows = closers(&[
            r#"{"type":"turn/start","seq":0,"time":5,"data":{"turn":1}}"#,
            r#"{"type":"step/start","seq":1,"time":6,"data":{"turn":1,"step":1}}"#,
            r#"{"type":"assistant/message","seq":2,"time":7,"data":{"turn":1,"step":1,"message":{"content":[{"type":"tool-call","id":"a"}]}}}"#,
            r#"{"type":"tool/result","seq":3,"time":8,"surfaceOp":"append","data":{"turn":1,"step":1,"message":{"source":{"callId":"a"}}}}"#,
        ]);
        assert_eq!(rows.len(), 2);
    }
}
