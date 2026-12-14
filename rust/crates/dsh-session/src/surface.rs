//! Event-local surface rules. Port of the validators in `packages/core/session/src/surface.ts`:
//! request-header, developer-role, and tool-failure payload checks (`validateSessionEventData`),
//! surface markers (`validateSurfaceMetadata`), and cited source events
//! (`assertSourceEventReferences`).

use crate::json::{Js, Raw};
use crate::{decode_source_event_seqs, is_known_event_type, SessionEvent};
use serde::Deserialize;

/// The message-producing event types.
pub const SURFACE_EVENT_TYPES: [&str; 5] = ["system/message", "developer/message", "user/message", "assistant/message", "tool/result"];

/// Whether an event type can join the model-visible surface.
/// @param event_type - the event type.
/// @returns `true` for a message-producing type.
pub fn is_surface_eligible_type(event_type: &str) -> bool {
    SURFACE_EVENT_TYPES.contains(&event_type)
}

/// `isEventSeq`: a non-negative safe integer other than `-0`.
/// @param value - the raw value.
/// @returns the seq, or `None`.
pub fn event_seq(value: Raw<'_>) -> Option<u64> {
    value.as_count()
}

/// A validated surface operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceOp {
    /// Append at the surface tail.
    Append,
    /// Replace the inclusive surface range `start..=end`.
    Replace {
        /// First replaced seq.
        start: u64,
        /// Last replaced seq.
        end: u64,
    },
}

#[derive(Deserialize, Default)]
struct Block<'a> {
    #[serde(rename = "type", borrow, default)]
    block_type: Raw<'a>,
    #[serde(rename = "toolName", borrow, default)]
    tool_name: Raw<'a>,
    #[serde(borrow, default)]
    tool: Raw<'a>,
}

fn is_tool_change(block: &Block<'_>) -> bool {
    block.block_type.is_str("tool-addition") || block.block_type.is_str("tool-removal")
}

fn blocks<'a>(content: Raw<'a>) -> Vec<Block<'a>> {
    content.elements().into_iter().map(|block| block.object::<Block<'a>>().unwrap_or_default()).collect()
}

/// `validateSessionEventData`: request-header fields, developer roles and tool-change blocks, and
/// tool failure metadata.
/// @param event_type - the event type.
/// @param data - the payload.
/// @param subject - diagnostic prefix.
/// @returns `Ok`, or the first violation.
pub fn validate_session_event_data(event_type: &str, data: Raw<'_>, subject: &str) -> Result<(), String> {
    if is_surface_eligible_type(event_type) && data.is_object() {
        let message = if event_type == "user/message" { data } else { data.field("message") };
        if message.is_object() {
            let developer_role = message.field("role").is_str("developer");
            if (event_type == "developer/message") != developer_role {
                return Err(format!("{subject} developer/message and developer role must occur together"));
            }
            let content = message.field("content");
            let content_blocks = if content.is_array() { blocks(content) } else { Vec::new() };
            if !developer_role && content_blocks.iter().any(is_tool_change) {
                return Err(format!("{subject} tool-change blocks require developer role"));
            }
            if event_type == "developer/message" && content.is_array() {
                let mut has_additions = false;
                for block in content_blocks.iter().filter(|block| is_tool_change(block)) {
                    let kind = block.block_type.as_str().unwrap_or_default();
                    if block.tool_name.as_str().is_none_or(|name| name.is_empty()) {
                        return Err(format!("{subject} {kind} requires a nonempty toolName"));
                    }
                    if kind == "tool-addition" {
                        has_additions = true;
                        if block.tool.is_present() {
                            return Err(format!("{subject} tool-addition must omit inline tool definitions"));
                        }
                    }
                }
                let header_seq = data.field("headerSeq");
                let invalid = if has_additions { event_seq(header_seq).is_none() } else { header_seq.is_present() };
                if invalid {
                    return Err(format!("{subject} requires headerSeq exactly when tool additions are present"));
                }
            }
        }
    }
    match event_type {
        "request/header" => {
            if !data.is_object() {
                return Err(format!("{subject} data must be an object"));
            }
            let header = data.field("header");
            if !header.is_object() {
                return Err(format!("{subject} header must be an object"));
            }
            if header.field("system").is_present() {
                return Err(format!("{subject} must omit header.system; use system/message"));
            }
            let tools = header.field("tools");
            if tools.is_array() && tools.elements().is_empty() {
                return Err(format!("{subject} must omit empty tools"));
            }
            let defaults = header.field("adapterDefaults");
            if defaults.is_object() && defaults.keys().is_empty() {
                return Err(format!("{subject} must omit empty adapterDefaults"));
            }
        }
        "tool/result" => {
            if !data.is_object() {
                return Err(format!("{subject} data must be an object"));
            }
            if data.field("error").is_present() && data.field("message").field("isError").js() != Js::Bool(true) {
                return Err(format!("{subject} error requires message.isError === true"));
            }
        }
        _ => {}
    }
    Ok(())
}

/// `surfaceOpOf`: validate event-local surface eligibility and decode the operation.
fn surface_op_of(event: &SessionEvent<'_>) -> Result<Option<SurfaceOp>, String> {
    let event_type = event.event_type.as_ref();
    if !is_surface_eligible_type(event_type) {
        // Unknown ignorable records retain opaque metadata without affecting history.
        if !is_known_event_type(event_type) && event.ignorable {
            return Ok(None);
        }
        if event.surface_op.is_some() {
            return Err(format!("session event \"{event_type}\" is not surface-eligible and cannot carry surfaceOp"));
        }
        if event.source_event_seqs.is_some() {
            return Err(format!("session event \"{event_type}\" is not surface-eligible and cannot carry sourceEventSeqs"));
        }
        return Ok(None);
    }
    let op = Raw(event.surface_op);
    if !op.is_present() {
        return Err(format!("session event \"{event_type}\" is surface-eligible and requires a surfaceOp marker"));
    }
    if op.is_str("append") {
        return Ok(Some(SurfaceOp::Append));
    }
    if !op.is_object() {
        return Err(format!("session event \"{event_type}\" carries an invalid surfaceOp"));
    }
    let keys = op.keys();
    let exact = keys.len() == 3 && ["op", "startSeq", "endSeq"].iter().all(|key| keys.iter().any(|candidate| candidate == key));
    match (exact && op.field("op").is_str("replace"), event_seq(op.field("startSeq")), event_seq(op.field("endSeq"))) {
        (true, Some(start), Some(end)) => Ok(Some(SurfaceOp::Replace { start, end })),
        _ => Err(format!("session event \"{event_type}\" carries an invalid replace surfaceOp")),
    }
}

/// `assertSourceEventReferences`: cited source events are unique earlier seqs and include every
/// shadowed node.
/// @param event - the event.
/// @param shadowed - surface nodes a replacement removes; empty for a format-only check.
/// @returns `Ok`, or the violation.
pub fn assert_source_event_references(event: &SessionEvent<'_>, shadowed: &[u64]) -> Result<(), String> {
    let sources = match event.source_event_seqs {
        Some(_) if event.event_type == "assistant/message" => {
            return Err("assistant/message embeds its source stream and cannot carry sourceEventSeqs".into());
        }
        Some(raw) => {
            let raw = Raw(Some(raw));
            if !raw.is_array() {
                return Err(format!("sourceEventSeqs on event at seq {} must be an array when present", event.seq));
            }
            let sources = decode_source_event_seqs(raw, event.seq)?;
            if sources.is_empty() {
                return Err("sourceEventSeqs must not be empty".into());
            }
            sources
        }
        None => Vec::new(),
    };
    let missing: Vec<String> = shadowed.iter().filter(|seq| !sources.contains(seq)).map(u64::to_string).collect();
    if !missing.is_empty() {
        return Err(format!("surface replace: sourceEventSeqs must include every shadowed surface node; missing {}", missing.join(", ")));
    }
    Ok(())
}

/// `validateSurfaceMetadata`: one event's marker and cited sources, without log membership.
/// @param event - the event.
/// @returns the operation, `None` for a log-only or unknown ignorable event, or the violation.
pub fn validate_surface_metadata(event: &SessionEvent<'_>) -> Result<Option<SurfaceOp>, String> {
    let op = surface_op_of(event)?;
    if let Some(SurfaceOp::Replace { start, end }) = op {
        if start >= event.seq || end >= event.seq {
            return Err(format!("surface replace at seq {}: startSeq and endSeq must reference earlier events", event.seq));
        }
    }
    if op.is_some() {
        assert_source_event_references(event, &[])?;
    }
    Ok(op)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(row: &'static str) -> SessionEvent<'static> {
        SessionEvent::from_row(row).unwrap()
    }

    #[test]
    fn surface_markers_follow_eligibility() {
        assert_eq!(validate_surface_metadata(&event(r#"{"type":"turn/start","seq":0,"time":0,"data":{}}"#)), Ok(None));
        assert!(validate_surface_metadata(&event(r#"{"type":"turn/start","seq":0,"time":0,"data":{},"surfaceOp":"append"}"#)).is_err());
        assert_eq!(
            validate_surface_metadata(&event(r#"{"type":"future/x","seq":0,"time":0,"data":{},"ignorable":true,"surfaceOp":1}"#)),
            Ok(None)
        );
        assert!(validate_surface_metadata(&event(r#"{"type":"user/message","seq":0,"time":0,"data":{}}"#)).is_err());
        assert_eq!(
            validate_surface_metadata(&event(r#"{"type":"user/message","seq":0,"time":0,"data":{},"surfaceOp":"append"}"#)),
            Ok(Some(SurfaceOp::Append))
        );
        let replace = r#"{"type":"user/message","seq":5,"time":0,"data":{},"surfaceOp":{"op":"replace","startSeq":1,"endSeq":2},"sourceEventSeqs":[1,2]}"#;
        assert_eq!(validate_surface_metadata(&event(replace)), Ok(Some(SurfaceOp::Replace { start: 1, end: 2 })));
        assert!(validate_surface_metadata(&event(
            r#"{"type":"user/message","seq":5,"time":0,"data":{},"surfaceOp":{"op":"replace","startSeq":1,"endSeq":5}}"#
        ))
        .is_err());
        assert!(validate_surface_metadata(&event(
            r#"{"type":"user/message","seq":5,"time":0,"data":{},"surfaceOp":{"op":"replace","startSeq":1,"endSeq":2,"x":0}}"#
        ))
        .is_err());
        assert!(validate_surface_metadata(&event(
            r#"{"type":"user/message","seq":5,"time":0,"data":{},"surfaceOp":"append","sourceEventSeqs":[]}"#
        ))
        .is_err());
    }

    #[test]
    fn replacements_cite_every_shadowed_node() {
        let replace = event(
            r#"{"type":"user/message","seq":9,"time":0,"data":{},"surfaceOp":{"op":"replace","startSeq":1,"endSeq":5},"sourceEventSeqs":[[1,3],5]}"#,
        );
        assert!(assert_source_event_references(&replace, &[1, 2, 3, 5]).is_ok());
        assert!(assert_source_event_references(&replace, &[1, 4]).unwrap_err().contains("missing 4"));
    }

    #[test]
    fn payload_rules_cover_headers_developers_and_failures() {
        let check = |event_type, data| validate_session_event_data(event_type, Raw(Some(data)), "e");
        assert!(check("request/header", r#"{"header":{"tools":[]}}"#).is_err());
        assert!(check("request/header", r#"{"header":{"adapterDefaults":{}}}"#).is_err());
        assert!(check("request/header", r#"{"header":{"config":{}}}"#).is_ok());
        assert!(check("user/message", r#"{"role":"developer"}"#).is_err());
        assert!(
            check("assistant/message", r#"{"message":{"role":"assistant","content":[{"type":"tool-removal","toolName":"x"}]}}"#).is_err()
        );
        assert!(
            check("developer/message", r#"{"message":{"role":"developer","content":[{"type":"tool-addition","toolName":"x"}]}}"#).is_err()
        );
        assert!(check(
            "developer/message",
            r#"{"headerSeq":2,"message":{"role":"developer","content":[{"type":"tool-addition","toolName":"x"}]}}"#
        )
        .is_ok());
        assert!(check("tool/result", r#"{"error":{},"message":{"isError":false}}"#).is_err());
    }
}
