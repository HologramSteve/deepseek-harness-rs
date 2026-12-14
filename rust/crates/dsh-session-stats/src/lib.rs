//! The `sessionStats` projection unit: whole-log turn and step counts and wall times.
//!
//! Port of `packages/session/session-stats/src/projection.ts`; see that module for the rationale
//! behind each boundary. Model time is `step/start` → `assistant/message`, first token is the
//! first token-bearing stream member (recorded by `assistant/attempt` or the assembled message),
//! decode time spans first token → message on steps reporting output tokens, and tool time pairs
//! `tool/call` → `tool/result` by call id. Arithmetic uses `f64`, as the TypeScript fold does.

use dsh_js_text::write_json_number;
use dsh_llm::assistant_stream_first_token_time;
use dsh_session::SessionEvent;
use dsh_session_projection::ProjectionUnit;
use serde::Deserialize;
use sonic_rs::LazyValue;
use std::borrow::Cow;
use std::collections::HashMap;

/// The open step's boundary facts.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenStep {
    /// Turn number.
    pub turn: f64,
    /// Step number.
    pub step: f64,
    /// `step/start` time.
    pub start_time: f64,
    /// First token time, once recorded.
    pub first_token_time: Option<f64>,
}

/// Fold state: whole-log totals plus in-flight boundaries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionStatsState {
    /// Distinct turns with at least one closed step.
    pub turns: f64,
    /// Closed steps.
    pub steps: f64,
    /// Summed model wall time, ms.
    pub llm_ms: f64,
    /// Summed matched tool wall time, ms.
    pub tool_ms: f64,
    /// Summed first-token latency, ms.
    pub ttft_ms: f64,
    /// Steps carrying a recorded first token.
    pub ttft_steps: f64,
    /// Summed decode wall time, ms.
    pub decode_ms: f64,
    /// Summed provider output tokens over decode-timed steps.
    pub decode_tokens: f64,
    /// Turn of the last counted `step/end`.
    pub last_turn: Option<f64>,
    /// The open step, until its message assembles or it ends.
    pub open_step: Option<OpenStep>,
    /// Dispatch times of tool calls without a result, by call id.
    pub pending_calls: HashMap<String, f64>,
}

#[derive(Deserialize)]
struct TurnStep {
    turn: f64,
    step: f64,
}

#[derive(Deserialize)]
struct Turn {
    turn: f64,
}

#[derive(Deserialize)]
struct Attempt<'a> {
    turn: f64,
    step: f64,
    #[serde(borrow)]
    stream: LazyValue<'a>,
}

#[derive(Deserialize)]
struct Message<'a> {
    turn: f64,
    step: f64,
    #[serde(borrow, default)]
    stream: Option<LazyValue<'a>>,
    #[serde(borrow, default)]
    usage: Option<LazyValue<'a>>,
}

#[derive(Deserialize)]
struct ToolCall<'a> {
    #[serde(rename = "callId", borrow)]
    call_id: Cow<'a, str>,
}

#[derive(Deserialize)]
struct ToolResult<'a> {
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

fn decode<'a, T: Deserialize<'a>>(event: &SessionEvent<'a>) -> Result<T, String> {
    event.data_as().map_err(|error| error.to_string())
}

fn first_token_time(stream: &LazyValue<'_>) -> Result<Option<f64>, String> {
    assistant_stream_first_token_time(stream.as_raw_str()).map_err(|error| error.to_string())
}

#[derive(Deserialize)]
struct Usage<'a> {
    #[serde(rename = "outputTokens", borrow, default)]
    output_tokens: Option<LazyValue<'a>>,
}

/// Provider-reported completion tokens, guarded the way the TypeScript fold guards them: a
/// non-object usage, or an `outputTokens` that is not a non-negative number, reads as unreported.
fn usage_output_tokens(usage: Option<&LazyValue<'_>>) -> Option<f64> {
    let usage: Usage<'_> = sonic_rs::from_str(usage?.as_raw_str()).ok()?;
    let tokens: f64 = sonic_rs::from_str(usage.output_tokens?.as_raw_str()).ok()?;
    (tokens.is_finite() && tokens >= 0.0).then_some(tokens)
}

/// The `sessionStats` unit.
pub struct SessionStats;

impl ProjectionUnit for SessionStats {
    const KEY: &'static str = "sessionStats";
    const STATE_VERSION: u32 = 1;
    type State = SessionStatsState;

    fn init() -> SessionStatsState {
        SessionStatsState::default()
    }

    fn apply(state: &mut SessionStatsState, event: &SessionEvent<'_>) -> Result<(), String> {
        match event.event_type.as_ref() {
            "step/start" => {
                let data: TurnStep = decode(event)?;
                state.open_step = Some(OpenStep { turn: data.turn, step: data.step, start_time: event.time, first_token_time: None });
            }
            "assistant/attempt" => {
                let Some(open) = state.open_step.as_mut() else { return Ok(()) };
                let data: Attempt<'_> = decode(event)?;
                if open.turn != data.turn || open.step != data.step {
                    return Ok(());
                }
                let first = first_token_time(&data.stream)?;
                if open.first_token_time.is_none() {
                    open.first_token_time = first;
                }
            }
            "assistant/message" => {
                let Some(open) = state.open_step.as_ref() else { return Ok(()) };
                let data: Message<'_> = decode(event)?;
                if open.turn != data.turn || open.step != data.step {
                    return Ok(());
                }
                let first_token = match open.first_token_time {
                    Some(time) => Some(time),
                    None => first_token_time(data.stream.as_ref().ok_or("assistant/message has no stream")?)?,
                };
                let start = open.start_time;
                state.llm_ms += (event.time - start).max(0.0);
                state.open_step = None;
                if let Some(first) = first_token {
                    state.ttft_ms += (first - start).max(0.0);
                    state.ttft_steps += 1.0;
                    if let Some(tokens) = usage_output_tokens(data.usage.as_ref()) {
                        state.decode_ms += (event.time - first).max(0.0);
                        state.decode_tokens += tokens;
                    }
                }
            }
            "tool/call" => {
                let data: ToolCall<'_> = decode(event)?;
                state.pending_calls.insert(data.call_id.into_owned(), event.time);
            }
            "tool/result" => {
                let data: ToolResult<'_> = decode(event)?;
                if let Some(dispatched) = state.pending_calls.remove(data.message.source.call_id.as_ref()) {
                    state.tool_ms += (event.time - dispatched).max(0.0);
                }
            }
            "step/end" => {
                let data: Turn = decode(event)?;
                if state.last_turn != Some(data.turn) {
                    state.turns += 1.0;
                }
                state.steps += 1.0;
                state.last_turn = Some(data.turn);
                state.open_step = None;
            }
            "turn/end" => state.pending_calls.clear(),
            _ => {}
        }
        Ok(())
    }

    fn write_view(state: &SessionStatsState, out: &mut String) {
        let fields = [
            ("turns", state.turns),
            ("steps", state.steps),
            ("llmMs", state.llm_ms),
            ("toolMs", state.tool_ms),
            ("ttftMs", state.ttft_ms),
            ("ttftSteps", state.ttft_steps),
            ("decodeMs", state.decode_ms),
            ("decodeTokens", state.decode_tokens),
        ];
        out.push('{');
        for (index, (name, value)) in fields.into_iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push('"');
            out.push_str(name);
            out.push_str("\":");
            write_json_number(out, value);
        }
        out.push('}');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsh_session_projection::fold;

    fn events(rows: &[&'static str]) -> Vec<SessionEvent<'static>> {
        rows.iter().map(|row| SessionEvent::from_row(row).unwrap()).collect()
    }

    fn view(state: &SessionStatsState) -> String {
        let mut out = String::new();
        SessionStats::write_view(state, &mut out);
        out
    }

    #[test]
    fn folds_model_first_token_decode_and_tool_times() {
        let log = events(&[
            r#"{"type":"turn/start","seq":0,"time":0,"data":{"turn":1}}"#,
            r#"{"type":"step/start","seq":1,"time":100,"data":{"turn":1,"step":1}}"#,
            r#"{"type":"assistant/attempt","seq":2,"time":120,"data":{"turn":1,"step":1,"stream":[{"type":"chunk","time":110,"chunk":{"type":"text-delta","index":0,"text":"h"}}]}}"#,
            r#"{"type":"assistant/message","seq":3,"time":150,"data":{"turn":1,"step":1,"message":{},"usage":{"outputTokens":7},"stream":[]}}"#,
            r#"{"type":"tool/call","seq":4,"time":160,"data":{"callId":"c1"}}"#,
            r#"{"type":"tool/call","seq":5,"time":161,"data":{"callId":"constructor"}}"#,
            r#"{"type":"tool/result","seq":6,"time":190,"data":{"message":{"source":{"callId":"c1"}}}}"#,
            r#"{"type":"tool/result","seq":7,"time":195,"data":{"message":{"source":{"callId":"toString"}}}}"#,
            r#"{"type":"step/end","seq":8,"time":200,"data":{"turn":1,"step":1}}"#,
            r#"{"type":"step/start","seq":9,"time":210,"data":{"turn":1,"step":2}}"#,
            r#"{"type":"step/end","seq":10,"time":220,"data":{"turn":1,"step":2}}"#,
            r#"{"type":"turn/end","seq":11,"time":230,"data":{"turn":1}}"#,
        ]);
        let folded = fold::<SessionStats>(log.iter());
        assert!(folded.error.is_none());
        assert_eq!(
            view(&folded.state),
            r#"{"turns":1,"steps":2,"llmMs":50,"toolMs":30,"ttftMs":10,"ttftSteps":1,"decodeMs":40,"decodeTokens":7}"#
        );
        assert!(folded.state.pending_calls.is_empty());
    }

    #[test]
    fn a_malformed_payload_freezes_the_unit_at_its_accepted_prefix() {
        let log = events(&[
            r#"{"type":"step/start","seq":0,"time":1,"data":{"turn":1,"step":1}}"#,
            r#"{"type":"step/end","seq":1,"time":2,"data":{"turn":1,"step":1}}"#,
            r#"{"type":"step/end","seq":2,"time":3,"data":{}}"#,
            r#"{"type":"step/end","seq":3,"time":4,"data":{"turn":2,"step":1}}"#,
        ]);
        let folded = fold::<SessionStats>(log.iter());
        assert_eq!(folded.error.as_ref().map(|error| error.seq), Some(2));
        assert_eq!(folded.state.steps, 1.0);
    }
}
