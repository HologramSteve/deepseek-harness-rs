//! The frozen V0 message rules that V3 reuses for `system/message` rows. Port of the
//! `user/message` branch of `assertReleasedPayloadSemantics` in
//! `packages/session/session-format-v0-to-v1/src/payload-validation.ts`, limited to the plugin
//! source that a V3 system message must carry.

use crate::value::{count, fail, keys, object, string, Check, Object};
use serde_json::Value;

fn exact<'a>(value: Option<&'a Value>, label: &str, required: &[&str], optional: &[&str]) -> Check<&'a Object> {
    let Some(record) = object(value) else { return fail(format!("{label} must be an object")) };
    keys(record, required, optional, label)?;
    Ok(record)
}

fn string_value(value: Option<&Value>, label: &str) -> Check {
    if string(value).is_none() {
        return fail(format!("{label} must be a string"));
    }
    Ok(())
}

fn non_empty(value: Option<&Value>, label: &str) -> Check {
    if string(value).is_none_or(str::is_empty) {
        return fail(format!("{label} must be a non-empty string"));
    }
    Ok(())
}

fn positive(value: Option<&Value>, label: &str) -> Check {
    if count(value, label)? == 0 {
        return fail(format!("{label} must be positive"));
    }
    Ok(())
}

fn array<'a>(value: Option<&'a Value>, label: &str) -> Check<&'a Vec<Value>> {
    value.and_then(Value::as_array).map_or_else(|| fail(format!("{label} must be an array")), Ok)
}

/// `contentBlocksValue`.
/// @param value - content array.
/// @param label - diagnostic subject.
/// @returns `Ok`, or the first violation.
pub fn content_blocks(value: Option<&Value>, label: &str) -> Check {
    for (index, member) in array(value, label)?.iter().enumerate() {
        content_block(member, &format!("{label}[{index}]"))?;
    }
    Ok(())
}

fn content_block(value: &Value, label: &str) -> Check {
    let Some(block) = value.as_object() else { return fail(format!("{label} must be an object")) };
    match string(block.get("type")) {
        Some("text" | "reasoning") => {
            keys(block, &["type", "text"], &[], label)?;
            string_value(block.get("text"), &format!("{label} text"))
        }
        Some("image") => {
            keys(block, &["type", "attachment"], &[], label)?;
            image_attachment(block.get("attachment"), &format!("{label} attachment"))
        }
        Some("tool-call") => {
            keys(block, &["type", "id", "name", "arguments"], &[], label)?;
            non_empty(block.get("id"), &format!("{label} id"))?;
            non_empty(block.get("name"), &format!("{label} name"))?;
            string_value(block.get("arguments"), &format!("{label} arguments"))
        }
        Some("tool-result") => {
            keys(block, &["type", "toolCallId", "content"], &["isError"], label)?;
            non_empty(block.get("toolCallId"), &format!("{label} toolCallId"))?;
            content_blocks(block.get("content"), &format!("{label} content"))?;
            if block.get("isError").is_some_and(|value| !value.is_boolean()) {
                return fail(format!("{label} isError must be a boolean"));
            }
            Ok(())
        }
        _ => non_empty(block.get("type"), &format!("{label} type")),
    }
}

fn image_attachment(value: Option<&Value>, label: &str) -> Check {
    let attachment = exact(value, label, &["attachmentId", "mediaType", "bytes", "width", "height"], &["name", "originalDimensions"])?;
    non_empty(attachment.get("attachmentId"), &format!("{label} attachmentId"))?;
    if !matches!(string(attachment.get("mediaType")), Some("image/png" | "image/jpeg" | "image/webp" | "image/gif")) {
        return fail(format!("{label} mediaType must be one of image/png, image/jpeg, image/webp, image/gif"));
    }
    count(attachment.get("bytes"), &format!("{label} bytes"))?;
    positive(attachment.get("width"), &format!("{label} width"))?;
    positive(attachment.get("height"), &format!("{label} height"))?;
    if attachment.contains_key("name") {
        string_value(attachment.get("name"), &format!("{label} name"))?;
    }
    if attachment.contains_key("originalDimensions") {
        let dimensions = exact(attachment.get("originalDimensions"), &format!("{label} originalDimensions"), &["width", "height"], &[])?;
        positive(dimensions.get("width"), &format!("{label} original width"))?;
        positive(dimensions.get("height"), &format!("{label} original height"))?;
    }
    Ok(())
}

fn plugin_source(source: &Object, label: &str) -> Check {
    let compact = string(source.get("plugin")) == Some("compact");
    let mut optional = vec!["form", "sections", "summary"];
    if compact {
        optional.extend(["compactionId", "sourceCommandId"]);
    }
    keys(source, &["kind", "plugin"], &optional, label)?;
    non_empty(source.get("plugin"), &format!("{label} plugin"))?;
    if compact {
        non_empty(source.get("compactionId"), &format!("{label} compactionId"))?;
        if source.contains_key("sourceCommandId") {
            non_empty(source.get("sourceCommandId"), &format!("{label} sourceCommandId"))?;
        }
    }
    let Some(form) = source.get("form") else { return Ok(()) };
    let form = form.as_str();
    if !matches!(form, Some("instructions" | "catalog" | "snapshot" | "notice" | "relay" | "recall")) {
        return fail(format!("{label} form must be one of instructions, catalog, snapshot, notice, relay, recall"));
    }
    if form == Some("snapshot") {
        for (index, member) in array(source.get("sections"), &format!("{label} sections"))?.iter().enumerate() {
            let member_label = format!("{label} sections[{index}]");
            let section = exact(Some(member), &member_label, &["name", "text"], &[])?;
            non_empty(section.get("name"), &format!("{member_label} name"))?;
            string_value(section.get("text"), &format!("{member_label} text"))?;
        }
    } else if source.contains_key("sections") {
        return fail(format!("{label} sections require snapshot form"));
    }
    if form == Some("notice") {
        string_value(source.get("summary"), &format!("{label} summary"))?;
    } else if source.contains_key("summary") {
        return fail(format!("{label} summary requires notice form"));
    }
    Ok(())
}

/// `messageValue(message, label, 3, 'user')` for a message whose source is a plugin source.
/// @param message - the message, already narrowed to an object with a `plugin` source kind.
/// @param label - diagnostic subject.
/// @returns `Ok`, or the first violation.
pub fn plugin_user_message(message: &Object, label: &str) -> Check {
    keys(message, &["id", "role", "content", "source"], &[], label)?;
    non_empty(message.get("id"), &format!("{label} id"))?;
    if string(message.get("role")) != Some("user") {
        return fail(format!("{label} role must be one of user"));
    }
    content_blocks(message.get("content"), &format!("{label} content"))?;
    let source_label = format!("{label} source");
    let Some(source) = object(message.get("source")) else { return fail(format!("{source_label} must be an object")) };
    plugin_source(source, &source_label)
}
