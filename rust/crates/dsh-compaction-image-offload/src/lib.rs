//! The `image/offload` message projection. Port of `projection.ts` and `project-message.ts` in
//! `packages/compaction/compaction-image-offload`: a durable decision names current
//! `user/message` or `tool/result` nodes and strictly increasing indexes of their top-level image
//! blocks; each selected image, not already offloaded, is marked `offloaded: true`.

use dsh_session::json::Raw;
use dsh_session::SessionEvent;
use dsh_session_store::{event_message, MessageProjection, ProjectionContext};
use sonic_rs::{JsonValueMutTrait, JsonValueTrait};

/// The `image/offload` interpreter.
pub struct ImageOffloadProjection;

fn index(value: Raw<'_>) -> Option<u64> {
    value.as_count()
}

/// `offloadMessageImages`: mark the selected top-level image blocks of `message`.
/// @param message - the message projected before this decision.
/// @param indexes - strictly increasing image indexes.
/// @returns the projected message, or the error for a missing or already offloaded image.
fn offload_message_images(mut message: sonic_rs::Value, indexes: &[u64]) -> Result<sonic_rs::Value, String> {
    let mut image_index = 0u64;
    let mut selected = 0usize;
    if let Some(content) = message.get_mut("content").and_then(|content| content.as_array_mut()) {
        for block in content.iter_mut() {
            if !block.get("type").and_then(|kind| kind.as_str()).is_some_and(|kind| kind == "image") {
                continue;
            }
            if indexes.get(selected) == Some(&image_index) {
                if block.get("offloaded").and_then(|value| value.as_bool()) == Some(true) {
                    return Err(format!("image/offload: image index {image_index} is already offloaded"));
                }
                if let Some(object) = block.as_object_mut() {
                    object.insert("offloaded", true);
                }
                selected += 1;
            }
            image_index += 1;
        }
    }
    if selected != indexes.len() {
        return Err(format!("image/offload: image index {} does not exist", indexes[selected]));
    }
    Ok(message)
}

impl MessageProjection for ImageOffloadProjection {
    fn event_type(&self) -> &str {
        "image/offload"
    }

    fn project(&self, event: &SessionEvent<'_>, context: &ProjectionContext<'_, '_>) -> Result<Vec<(u64, sonic_rs::Value)>, String> {
        let data = Raw(event.data);
        let targets = data.field("targets");
        if !data.is_object() || data.keys().len() != 1 || !targets.is_array() || targets.elements().is_empty() {
            return Err("image/offload: data must contain a nonempty targets array".into());
        }
        let mut messages: Vec<(u64, sonic_rs::Value)> = Vec::new();
        for target in targets.elements() {
            let image_indexes = target.field("imageIndexes");
            let seq = index(target.field("seq"));
            let valid_target =
                target.is_object() && target.keys().len() == 2 && image_indexes.is_array() && !image_indexes.elements().is_empty();
            let (true, Some(seq)) = (valid_target, seq) else {
                return Err("image/offload: each target must contain a seq and nonempty imageIndexes".into());
            };
            if messages.iter().any(|(existing, _)| *existing == seq) {
                return Err(format!("image/offload: duplicate target seq {seq}"));
            }
            if !context.nodes.contains(&seq) {
                return Err(format!("image/offload: target seq {seq} is not a current surface node"));
            }
            let source =
                context.events.get(seq as usize).filter(|source| source.event_type == "user/message" || source.event_type == "tool/result");
            let Some(source) = source else {
                return Err(format!("image/offload: target seq {seq} must be user/message or tool/result"));
            };
            let mut indexes = Vec::new();
            for value in image_indexes.elements() {
                match index(value) {
                    Some(value) if indexes.last().is_none_or(|previous| value > *previous) => indexes.push(value),
                    _ => return Err("image/offload: imageIndexes must be strictly increasing non-negative safe integers".into()),
                }
            }
            let message = match context.messages.get(&seq) {
                Some(message) => message.clone(),
                None => sonic_rs::from_str(event_message(source).0.unwrap_or("null")).map_err(|error| error.to_string())?,
            };
            messages.push((seq, offload_message_images(message, &indexes)?));
        }
        Ok(messages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn project(data: &'static str, messages: &HashMap<u64, sonic_rs::Value>) -> Result<Vec<(u64, sonic_rs::Value)>, String> {
        let user = SessionEvent::from_row(
            r#"{"type":"user/message","seq":0,"time":0,"surfaceOp":"append","data":{"id":"u","content":[{"type":"image","attachmentId":"a"},{"type":"text","text":"x"},{"type":"image","attachmentId":"b","offloaded":true}]}}"#,
        )
        .unwrap();
        let row: &'static str = Box::leak(format!(r#"{{"type":"image/offload","seq":1,"time":0,"data":{data}}}"#).into_boxed_str());
        let offload = SessionEvent::from_row(row).unwrap();
        let events = [user, offload.clone()];
        ImageOffloadProjection.project(&offload, &ProjectionContext { nodes: &[0], events: &events, messages })
    }

    #[test]
    fn marks_selected_images_once() {
        let projected = project(r#"{"targets":[{"seq":0,"imageIndexes":[0]}]}"#, &HashMap::new()).unwrap();
        assert_eq!(projected[0].1["content"][0]["offloaded"].as_bool(), Some(true));
        assert!(project(r#"{"targets":[{"seq":0,"imageIndexes":[1]}]}"#, &HashMap::new()).unwrap_err().contains("already offloaded"));
        assert!(project(r#"{"targets":[{"seq":0,"imageIndexes":[2]}]}"#, &HashMap::new()).unwrap_err().contains("does not exist"));
        let again: HashMap<u64, sonic_rs::Value> = projected.into_iter().collect();
        assert!(project(r#"{"targets":[{"seq":0,"imageIndexes":[0]}]}"#, &again).is_err());
    }

    #[test]
    fn targets_name_current_message_nodes() {
        assert!(project(r#"{"targets":[]}"#, &HashMap::new()).is_err());
        assert!(project(r#"{"targets":[{"seq":1,"imageIndexes":[0]}]}"#, &HashMap::new())
            .unwrap_err()
            .contains("not a current surface node"));
        assert!(project(r#"{"targets":[{"seq":0,"imageIndexes":[0,0]}]}"#, &HashMap::new()).is_err());
        assert!(project(r#"{"targets":[{"seq":0,"imageIndexes":[0]}],"x":1}"#, &HashMap::new()).is_err());
    }
}
