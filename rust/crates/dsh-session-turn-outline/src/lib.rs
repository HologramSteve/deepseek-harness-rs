//! The `turnOutline` projection unit: every started turn with its `turn/start` seq and bounded
//! prompt and response previews.
//!
//! Port of `packages/session/session-turn-outline/src/projection.ts`. Previews follow JavaScript
//! string semantics: lengths and clipping count UTF-16 code units, whitespace is the `\s` class,
//! and a clip may split a surrogate pair, so previews are [`JsString`] values.

use dsh_js_text::{collapse_whitespace, trim_end, utf16_prefix, write_json_number, write_json_string, JsString};
use dsh_session::SessionEvent;
use dsh_session_projection::ProjectionUnit;
use serde::Deserialize;
use sonic_rs::LazyValue;
use std::borrow::Cow;

/// Prompt budget: one rail-card line.
pub const PROMPT_PREVIEW_LIMIT: usize = 50;
/// Response budget: three rail-card lines.
pub const RESPONSE_PREVIEW_LIMIT: usize = 120;

/// One started turn's outline facts.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnOutlineEntry {
    /// Host-assigned turn number.
    pub turn: f64,
    /// Seq of the turn's `turn/start` event.
    pub seq: u64,
    /// First human prompt preview; empty until an eligible prompt lands.
    pub prompt: JsString,
    /// Final response preview; empty until the turn ends with assistant text.
    pub response: JsString,
}

/// Fold state: the served entries plus the open turn's response draft.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnOutlineState {
    /// Started turns in ascending turn order.
    pub turns: Vec<TurnOutlineEntry>,
    /// Newest text-bearing assistant preview of the open turn.
    pub draft: JsString,
}

#[derive(Deserialize)]
struct ContentBlock<'a> {
    #[serde(rename = "type", borrow)]
    block_type: Cow<'a, str>,
    #[serde(borrow, default)]
    text: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct Turn {
    turn: f64,
}

#[derive(Deserialize)]
struct UserMessage<'a> {
    #[serde(borrow)]
    source: Source<'a>,
    #[serde(borrow, default)]
    content: Option<LazyValue<'a>>,
}

#[derive(Deserialize)]
struct Source<'a> {
    #[serde(borrow)]
    kind: Cow<'a, str>,
}

/// Space-join text blocks, collapse whitespace, and cap at `limit` code units with a trailing
/// ellipsis when clipped, matching the TypeScript `preview` helper.
/// @param content - message content blocks.
/// @param limit - preview budget in UTF-16 code units.
/// @returns the preview, or the error for a text block without text.
fn preview(content: &[ContentBlock<'_>], limit: usize) -> Result<JsString, String> {
    let block_limit = limit * 2;
    let mut text: JsString = Vec::new();
    let mut unread = false;
    for block in content {
        if block.block_type != "text" {
            continue;
        }
        if text.len() >= block_limit {
            unread = true;
            break;
        }
        let source = block.text.as_deref().ok_or("text block has no text")?;
        let (chunk, clipped) = utf16_prefix(source, block_limit);
        if !text.is_empty() {
            text.push(0x20);
        }
        text.extend_from_slice(&chunk);
        if clipped {
            unread = true;
            break;
        }
    }
    let normalized = collapse_whitespace(&text);
    if normalized.len() > limit - 1 {
        let mut clipped = trim_end(&normalized[..limit - 1]).to_vec();
        clipped.push(0x2026);
        return Ok(clipped);
    }
    let mut out = normalized;
    if unread {
        out.push(0x2026);
    }
    Ok(out)
}

fn decode<'a, T: Deserialize<'a>>(event: &SessionEvent<'a>) -> Result<T, String> {
    event.data_as().map_err(|error| error.to_string())
}

/// The `turnOutline` unit.
pub struct TurnOutline;

impl ProjectionUnit for TurnOutline {
    const KEY: &'static str = "turnOutline";
    const STATE_VERSION: u32 = 2;
    type State = TurnOutlineState;

    fn init() -> TurnOutlineState {
        TurnOutlineState::default()
    }

    fn apply(state: &mut TurnOutlineState, event: &SessionEvent<'_>) -> Result<(), String> {
        match event.event_type.as_ref() {
            "turn/start" => {
                let data: Turn = decode(event)?;
                if state.turns.last().is_some_and(|last| data.turn <= last.turn) {
                    return Ok(());
                }
                state.turns.push(TurnOutlineEntry { turn: data.turn, seq: event.seq, prompt: Vec::new(), response: Vec::new() });
                state.draft.clear();
            }
            "user/message" => {
                let data: UserMessage<'_> = decode(event)?;
                if data.source.kind != "user" {
                    return Ok(());
                }
                let Some(last) = state.turns.last_mut() else { return Ok(()) };
                if !last.prompt.is_empty() {
                    return Ok(());
                }
                let content = data.content.ok_or("user/message has no content")?;
                let blocks: Vec<ContentBlock<'_>> = sonic_rs::from_str(content.as_raw_str()).map_err(|error| error.to_string())?;
                last.prompt = preview(&blocks, PROMPT_PREVIEW_LIMIT)?;
            }
            "assistant/message" => {
                // A path lookup stops at `message.content`, so the trailing stream is not scanned.
                let content = sonic_rs::get(event.data.unwrap_or("null"), ["message", "content"]).map_err(|error| error.to_string())?;
                let blocks: Vec<ContentBlock<'_>> = sonic_rs::from_str(content.as_raw_str()).map_err(|error| error.to_string())?;
                let draft = preview(&blocks, RESPONSE_PREVIEW_LIMIT)?;
                if !draft.is_empty() {
                    state.draft = draft;
                }
            }
            "turn/end" => {
                if state.draft.is_empty() {
                    return Ok(());
                }
                let draft = std::mem::take(&mut state.draft);
                if let Some(last) = state.turns.last_mut() {
                    last.response = draft;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn write_view(state: &TurnOutlineState, out: &mut String) {
        out.push('[');
        for (index, entry) in state.turns.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str("{\"turn\":");
            write_json_number(out, entry.turn);
            out.push_str(",\"seq\":");
            write_json_number(out, entry.seq as f64);
            out.push_str(",\"prompt\":");
            write_json_string(out, &entry.prompt);
            out.push_str(",\"response\":");
            write_json_string(out, &entry.response);
            out.push('}');
        }
        out.push(']');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsh_js_text::js_string;
    use dsh_session_projection::fold;

    fn blocks(json: &str) -> Vec<ContentBlock<'_>> {
        serde_json::from_str(json).unwrap()
    }

    fn text(units: &[u16]) -> String {
        String::from_utf16(units).unwrap()
    }

    #[test]
    fn previews_join_collapse_and_clip_like_the_typescript_unit() {
        assert_eq!(
            text(
                &preview(&blocks(r#"[{"type":"text","text":"  hello\n\n"},{"type":"image"},{"type":"text","text":"world "}]"#), 50)
                    .unwrap()
            ),
            "hello world"
        );
        let long = format!(r#"[{{"type":"text","text":"{}"}}]"#, "word ".repeat(30));
        let clipped = text(&preview(&blocks(&long), 50).unwrap());
        assert_eq!(clipped.encode_utf16().count(), 50);
        assert!(clipped.ends_with("word…"));
        assert_eq!(text(&preview(&blocks(r#"[{"type":"text","text":""},{"type":"text","text":"x"}]"#), 50).unwrap()), "x");
    }

    #[test]
    fn a_block_over_twice_the_limit_is_marked_unread() {
        let long = format!(r#"[{{"type":"text","text":"{}"}}]"#, " ".repeat(99) + "ab");
        assert_eq!(text(&preview(&blocks(&long), 50).unwrap()), "a…");
        assert_eq!(js_string("…"), vec![0x2026]);
    }

    #[test]
    fn folds_prompts_and_commits_responses_at_turn_end() {
        let rows = [
            r#"{"type":"turn/start","seq":0,"time":0,"data":{"turn":1}}"#,
            r#"{"type":"user/message","seq":1,"time":0,"data":{"source":{"kind":"system"},"content":[{"type":"text","text":"ignored"}]}}"#,
            r#"{"type":"user/message","seq":2,"time":0,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"first"}]}}"#,
            r#"{"type":"user/message","seq":3,"time":0,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"steer"}]}}"#,
            r#"{"type":"assistant/message","seq":4,"time":0,"data":{"message":{"content":[{"type":"text","text":"answer"}]}}}"#,
            r#"{"type":"assistant/message","seq":5,"time":0,"data":{"message":{"content":[{"type":"reasoning","text":"r"}]}}}"#,
            r#"{"type":"turn/end","seq":6,"time":0,"data":{"turn":1}}"#,
            r#"{"type":"turn/start","seq":7,"time":0,"data":{"turn":1}}"#,
            r#"{"type":"turn/start","seq":8,"time":0,"data":{"turn":2}}"#,
        ];
        let log: Vec<SessionEvent<'static>> = rows.iter().map(|row| SessionEvent::from_row(row).unwrap()).collect();
        let folded = fold::<TurnOutline>(log.iter());
        assert!(folded.error.is_none());
        let mut out = String::new();
        TurnOutline::write_view(&folded.state, &mut out);
        assert_eq!(out, r#"[{"turn":1,"seq":0,"prompt":"first","response":"answer"},{"turn":2,"seq":8,"prompt":"","response":""}]"#);
    }
}
