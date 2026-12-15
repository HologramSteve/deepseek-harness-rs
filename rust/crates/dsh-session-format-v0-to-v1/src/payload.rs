//! The frozen released payload rules. Port of `assertReleasedPayloadSemantics` in
//! `packages/session/session-format-v0-to-v1/src/payload-validation.ts` with its helpers in
//! `validation-helpers.ts`. Later generations reuse these rules for their own payloads; they never
//! change with the installed Session package.

use dsh_session_format::value::{count, fail, quoted, safe_integer, strict_eq, string, Check, Object};
use serde_json::Value;

/// `releasedV0Record`: a plain JSON object.
/// @param value - candidate.
/// @param label - diagnostic subject.
/// @returns the object, or `<label> must be a JSON object`.
pub fn record<'a>(value: Option<&'a Value>, label: &str) -> Check<&'a Object> {
    value.and_then(Value::as_object).map_or_else(|| fail(format!("{label} must be a JSON object")), Ok)
}

/// `assertReleasedV0Keys`: unexpected members are reported before missing ones.
/// @param record - candidate object.
/// @param required - members that must exist.
/// @param optional - additional admitted members.
/// @param label - diagnostic subject.
/// @returns `Ok`, or the first violation.
pub fn keys(record: &Object, required: &[&str], optional: &[&str], label: &str) -> Check {
    if let Some(unexpected) = record.keys().find(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str())) {
        return fail(format!("{label} has unexpected member {}", Value::from(unexpected.as_str())));
    }
    if let Some(missing) = required.iter().find(|key| !record.contains_key(**key)) {
        return fail(format!("{label} lacks required member {}", Value::from(*missing)));
    }
    Ok(())
}

fn exact<'a>(value: Option<&'a Value>, label: &str, required: &[&str], optional: &[&str]) -> Check<&'a Object> {
    let object = record(value, label)?;
    keys(object, required, optional, label)?;
    Ok(object)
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

fn boolean(value: Option<&Value>, label: &str) -> Check {
    if !value.is_some_and(Value::is_boolean) {
        return fail(format!("{label} must be a boolean"));
    }
    Ok(())
}

fn positive(value: Option<&Value>, label: &str) -> Check<u64> {
    let result = count(value, label)?;
    if result == 0 {
        return fail(format!("{label} must be positive"));
    }
    Ok(result)
}

fn finite(value: Option<&Value>, label: &str) -> Check<f64> {
    match value.and_then(Value::as_f64) {
        Some(number) if number.is_finite() && !(number == 0.0 && number.is_sign_negative()) => Ok(number),
        _ => fail(format!("{label} must be a finite number")),
    }
}

fn literal(value: Option<&Value>, allowed: &[&str], label: &str) -> Check {
    if !string(value).is_some_and(|text| allowed.contains(&text)) {
        return fail(format!("{label} must be one of {}", allowed.join(", ")));
    }
    Ok(())
}

fn literal_true(value: Option<&Value>, label: &str) -> Check {
    if value != Some(&Value::Bool(true)) {
        return fail(format!("{label} must be one of true"));
    }
    Ok(())
}

fn literal_number(value: Option<&Value>, allowed: &[f64], label: &str) -> Check {
    if !value.and_then(Value::as_f64).is_some_and(|number| allowed.contains(&number)) {
        let names: Vec<String> = allowed.iter().map(f64::to_string).collect();
        return fail(format!("{label} must be one of {}", names.join(", ")));
    }
    Ok(())
}

/// `arrayValue`: validate each member with its indexed label.
fn each<'a>(value: Option<&'a Value>, label: &str, mut validate: impl FnMut(&'a Value, &str) -> Check) -> Check<&'a Vec<Value>> {
    let Some(members) = value.and_then(Value::as_array) else { return fail(format!("{label} must be an array")) };
    for (index, member) in members.iter().enumerate() {
        validate(member, &format!("{label}[{index}]"))?;
    }
    Ok(members)
}

fn coordinate_pair(data: &Object, label: &str) -> Check {
    count(data.get("turn"), &format!("{label} turn"))?;
    count(data.get("step"), &format!("{label} step"))?;
    Ok(())
}

fn earlier_seq(value: Option<&Value>, event_seq: u64, label: &str) -> Check<u64> {
    let seq = count(value, label)?;
    if seq >= event_seq {
        return fail(format!("{label} must identify an earlier event"));
    }
    Ok(seq)
}

fn seq_array(value: Option<&Value>, event_seq: u64, label: &str, non_empty_required: bool) -> Check<Vec<u64>> {
    let mut seen = Vec::new();
    each(value, label, |member, member_label| {
        let seq = earlier_seq(Some(member), event_seq, member_label)?;
        if seen.contains(&seq) {
            return fail(format!("{label} repeats seq {seq}"));
        }
        seen.push(seq);
        Ok(())
    })?;
    if non_empty_required && seen.is_empty() {
        return fail(format!("{label} must be non-empty"));
    }
    Ok(seen)
}

fn llm_failure(value: Option<&Value>, label: &str) -> Check {
    let failure = exact(value, label, &["message", "code"], &["status", "providerRetryAfterMs", "requestId"])?;
    non_empty(failure.get("message"), &format!("{label} message"))?;
    non_empty(failure.get("code"), &format!("{label} code"))?;
    if failure.contains_key("status") {
        let status = safe_integer(failure.get("status"), &format!("{label} status"))?;
        if !(100.0..=599.0).contains(&status) {
            return fail(format!("{label} status must be 100 through 599"));
        }
    }
    if failure.contains_key("providerRetryAfterMs")
        && finite(failure.get("providerRetryAfterMs"), &format!("{label} providerRetryAfterMs"))? <= 0.0
    {
        return fail(format!("{label} providerRetryAfterMs must be positive"));
    }
    if failure.contains_key("requestId") {
        non_empty(failure.get("requestId"), &format!("{label} requestId"))?;
    }
    Ok(())
}

fn token_usage(value: Option<&Value>, label: &str) -> Check {
    let usage =
        exact(value, label, &["inputTokens", "outputTokens"], &["totalTokens", "cacheReadTokens", "cacheWriteTokens", "reasoningTokens"])?;
    for (key, member) in usage {
        count(Some(member), &format!("{label} {key}"))?;
    }
    Ok(())
}

/// `contentBlocksValue`.
/// @param value - content array.
/// @param label - diagnostic subject.
/// @returns `Ok`, or the first violation.
pub fn content_blocks(value: Option<&Value>, label: &str) -> Check {
    each(value, label, |member, member_label| content_block(Some(member), member_label)).map(|_| ())
}

fn content_block(value: Option<&Value>, label: &str) -> Check {
    let block = record(value, label)?;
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
            if block.contains_key("isError") {
                boolean(block.get("isError"), &format!("{label} isError"))?;
            }
            Ok(())
        }
        _ => non_empty(block.get("type"), &format!("{label} type")),
    }
}

fn image_attachment(value: Option<&Value>, label: &str) -> Check {
    let attachment = exact(value, label, &["attachmentId", "mediaType", "bytes", "width", "height"], &["name", "originalDimensions"])?;
    non_empty(attachment.get("attachmentId"), &format!("{label} attachmentId"))?;
    literal(attachment.get("mediaType"), &["image/png", "image/jpeg", "image/webp", "image/gif"], &format!("{label} mediaType"))?;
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

/// The role a message slot requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expected {
    Any,
    User,
    Assistant,
    Tool,
}

fn message(value: Option<&Value>, label: &str, version: u32, expected: Expected) -> Check {
    let message = exact(value, label, &["id", "role", "content", "source"], &[])?;
    non_empty(message.get("id"), &format!("{label} id"))?;
    let role_label = format!("{label} role");
    match expected {
        Expected::Assistant => literal(message.get("role"), &["assistant"], &role_label)?,
        Expected::User | Expected::Tool => literal(message.get("role"), &["user"], &role_label)?,
        Expected::Any => literal(message.get("role"), &["system", "user", "assistant"], &role_label)?,
    }
    content_blocks(message.get("content"), &format!("{label} content"))?;
    let source = record(message.get("source"), &format!("{label} source"))?;
    if version < 2 && expected == Expected::User && string(source.get("kind")) == Some("goal") && source.contains_key("change") {
        legacy_goal_message(message, source, label)?;
    } else {
        message_source(source, &format!("{label} source"), version, expected)?;
    }
    if expected == Expected::Tool {
        let content = message.get("content").and_then(Value::as_array).filter(|content| content.len() == 1);
        let block = match content {
            Some(content) => Some(record(content.first(), &format!("{label} tool result"))?),
            None => None,
        };
        let matched = block.is_some_and(|block| {
            string(block.get("type")) == Some("tool-result") && strict_eq(block.get("toolCallId"), source.get("callId"))
        });
        if !matched {
            return fail(format!("{label} must contain exactly one tool-result block"));
        }
    }
    Ok(())
}

fn legacy_goal_message(message: &Object, source: &Object, label: &str) -> Check {
    keys(source, &["kind", "goalId", "revision", "round", "change"], &[], &format!("{label} source"))?;
    non_empty(source.get("goalId"), &format!("{label} source goalId"))?;
    positive(source.get("revision"), &format!("{label} source revision"))?;
    if source.get("round").and_then(Value::as_f64) != Some(0.0) {
        return fail(format!("{label} legacy goal source round must be 0"));
    }
    let change = record(source.get("change"), &format!("{label} source change"))?;
    goal_change(change, &format!("{label} source change"))?;
    let clear = string(change.get("operation")) == Some("clear");
    let reference = record(change.get(if clear { "cleared" } else { "goal" }), &format!("{label} source change ref"))?;
    if !strict_eq(source.get("goalId"), reference.get("id")) || !strict_eq(source.get("revision"), reference.get("revision")) {
        return fail(format!("{label} legacy goal source does not match its change"));
    }
    let mut payload = Object::new();
    let members: &[&str] = if clear { &["cleared", "clearedAt"] } else { &["goal", "roundsStarted", "createdAt", "updatedAt"] };
    for key in members {
        if let Some(member) = change.get(*key) {
            payload.insert((*key).into(), member.clone());
        }
    }
    let text = format!("<goal_state>{}</goal_state>", Value::Object(payload));
    let expected = serde_json::json!([{ "type": "text", "text": text }]);
    if message.get("content") != Some(&expected) {
        return fail(format!("{label} legacy goal content does not match its change"));
    }
    Ok(())
}

fn message_source(source: &Object, label: &str, version: u32, expected: Expected) -> Check {
    let kind = string(source.get("kind"));
    if expected == Expected::Assistant && kind != Some("model") {
        return fail(format!("{label} must be model source"));
    }
    if expected == Expected::Tool && kind != Some("tool") {
        return fail(format!("{label} must be tool source"));
    }
    match kind {
        Some("user") => {
            keys(source, &["kind"], &["rpcId", "clientTimeZone"], label)?;
            for key in ["rpcId", "clientTimeZone"] {
                if source.contains_key(key) {
                    non_empty(source.get(key), &format!("{label} {key}"))?;
                }
            }
            Ok(())
        }
        Some("plugin") => plugin_source(source, label),
        Some("model") => {
            keys(source, &["kind", "provider", "model"], &["replayState"], label)?;
            non_empty(source.get("provider"), &format!("{label} provider"))?;
            non_empty(source.get("model"), &format!("{label} model"))
        }
        Some("tool") => {
            keys(source, &["kind", "callId"], &[], label)?;
            non_empty(source.get("callId"), &format!("{label} callId"))
        }
        Some("agent-instructions") => {
            keys(source, &["kind", "form", "changes"], &["baseline", "baselineIdentity"], label)?;
            literal(source.get("form"), &["instructions"], &format!("{label} form"))?;
            if source.contains_key("baseline") {
                literal_true(source.get("baseline"), &format!("{label} baseline"))?;
            }
            if source.contains_key("baselineIdentity") {
                non_empty(source.get("baselineIdentity"), &format!("{label} baselineIdentity"))?;
            }
            each(source.get("changes"), &format!("{label} changes"), |member, member_label| {
                let change = exact(Some(member), member_label, &["action", "scope", "path"], &["digest"])?;
                literal(change.get("action"), &["set", "replace", "remove"], &format!("{member_label} action"))?;
                string_value(change.get("scope"), &format!("{member_label} scope"))?;
                string_value(change.get("path"), &format!("{member_label} path"))?;
                if change.contains_key("digest") {
                    string_value(change.get("digest"), &format!("{member_label} digest"))?;
                }
                Ok(())
            })
            .map(|_| ())
        }
        Some("session-reference") => session_reference_source(source, label, version),
        Some("team-message") => {
            keys(source, &["kind", "teamId", "messageId", "senderId", "senderName"], &[], label)?;
            for key in ["teamId", "messageId", "senderId"] {
                non_empty(source.get(key), &format!("{label} {key}"))?;
            }
            string_value(source.get("senderName"), &format!("{label} senderName"))
        }
        Some("goal") => {
            keys(source, &["kind", "goalId", "revision", "round"], &[], label)?;
            non_empty(source.get("goalId"), &format!("{label} goalId"))?;
            positive(source.get("revision"), &format!("{label} revision"))?;
            positive(source.get("round"), &format!("{label} round")).map(|_| ())
        }
        Some("skill-invocation") => {
            keys(source, &["kind", "name", "form"], &[], label)?;
            non_empty(source.get("name"), &format!("{label} name"))?;
            literal(source.get("form"), &["instructions"], &format!("{label} form"))
        }
        Some("skill-catalog") => {
            keys(source, &["kind", "form", "entries"], &["update"], label)?;
            literal(source.get("form"), &["catalog"], &format!("{label} form"))?;
            if source.contains_key("update") {
                literal_true(source.get("update"), &format!("{label} update"))?;
            }
            each(source.get("entries"), &format!("{label} entries"), |member, member_label| {
                let entry = exact(Some(member), member_label, &["name", "description"], &[])?;
                non_empty(entry.get("name"), &format!("{member_label} name"))?;
                string_value(entry.get("description"), &format!("{member_label} description"))
            })
            .map(|_| ())
        }
        Some("coordinator" | "subagent-report") => {
            keys(source, &["kind", "form", "senderSessionId"], &[], label)?;
            literal(source.get("form"), &["relay"], &format!("{label} form"))?;
            non_empty(source.get("senderSessionId"), &format!("{label} senderSessionId"))
        }
        Some("subagent-settled") => {
            keys(source, &["kind", "form", "summary", "senderSessionId"], &[], label)?;
            literal(source.get("form"), &["notice"], &format!("{label} form"))?;
            string_value(source.get("summary"), &format!("{label} summary"))?;
            non_empty(source.get("senderSessionId"), &format!("{label} senderSessionId"))
        }
        Some("webhook") => {
            keys(source, &["kind", "provider", "source", "deliveryId", "ruleId", "form", "summary"], &[], label)?;
            for key in ["provider", "source", "deliveryId", "ruleId"] {
                non_empty(source.get(key), &format!("{label} {key}"))?;
            }
            literal(source.get("form"), &["notice"], &format!("{label} form"))?;
            string_value(source.get("summary"), &format!("{label} summary"))
        }
        _ => non_empty(source.get("kind"), &format!("{label} kind")),
    }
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
    literal(Some(form), &["instructions", "catalog", "snapshot", "notice", "relay", "recall"], &format!("{label} form"))?;
    let form = form.as_str();
    if form == Some("snapshot") {
        each(source.get("sections"), &format!("{label} sections"), |member, member_label| {
            let section = exact(Some(member), member_label, &["name", "text"], &[])?;
            non_empty(section.get("name"), &format!("{member_label} name"))?;
            string_value(section.get("text"), &format!("{member_label} text"))
        })?;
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

const SESSION_REFERENCE_FIELDS: [&str; 10] = [
    "sessionId",
    "label",
    "capturedThroughSeq",
    "compacted",
    "originalMessages",
    "retainedMessages",
    "omittedMessages",
    "omittedBytes",
    "truncated",
    "inputIndex",
];

fn session_reference_source(source: &Object, label: &str, version: u32) -> Check {
    keys(source, &["kind", "form", "version", "references"], &[], label)?;
    literal(source.get("form"), &["recall"], &format!("{label} form"))?;
    literal_number(source.get("version"), &[1.0], &format!("{label} version"))?;
    let mut expected_input_index = 0;
    let mut session_ids: Vec<&str> = Vec::new();
    let optional: &[&str] = if version >= 1 { &["capturedFormatVersion"] } else { &[] };
    let references = each(source.get("references"), &format!("{label} references"), |member, member_label| {
        let reference = exact(Some(member), member_label, &SESSION_REFERENCE_FIELDS, optional)?;
        non_empty(reference.get("sessionId"), &format!("{member_label} sessionId"))?;
        string_value(reference.get("label"), &format!("{member_label} label"))?;
        if reference.get("capturedThroughSeq") != Some(&Value::Null) {
            count(reference.get("capturedThroughSeq"), &format!("{member_label} capturedThroughSeq"))?;
        }
        if reference.contains_key("capturedFormatVersion") {
            let captured = count(reference.get("capturedFormatVersion"), &format!("{member_label} capturedFormatVersion"))?;
            if captured < 1 || captured > u64::from(version) {
                return fail(format!("{member_label} capturedFormatVersion must be between 1 and {version}"));
            }
        }
        boolean(reference.get("compacted"), &format!("{member_label} compacted"))?;
        let original = count(reference.get("originalMessages"), &format!("{member_label} originalMessages"))?;
        let retained = count(reference.get("retainedMessages"), &format!("{member_label} retainedMessages"))?;
        let omitted = count(reference.get("omittedMessages"), &format!("{member_label} omittedMessages"))?;
        let omitted_bytes = count(reference.get("omittedBytes"), &format!("{member_label} omittedBytes"))?;
        let input_index = count(reference.get("inputIndex"), &format!("{member_label} inputIndex"))?;
        boolean(reference.get("truncated"), &format!("{member_label} truncated"))?;
        if retained > original || omitted != original - retained {
            return fail(format!("{member_label} message counts are inconsistent"));
        }
        if reference.get("truncated") != Some(&Value::Bool(omitted > 0 || omitted_bytes > 0)) {
            return fail(format!("{member_label} truncated disagrees with omitted content"));
        }
        if input_index != expected_input_index {
            return fail(format!("{label} inputIndex must match reference position"));
        }
        expected_input_index += 1;
        let session_id = string(reference.get("sessionId")).unwrap_or_default();
        if session_ids.contains(&session_id) {
            return fail(format!("{label} repeats sessionId {session_id}"));
        }
        session_ids.push(session_id);
        Ok(())
    })?;
    if references.is_empty() {
        return fail(format!("{label} references must be non-empty"));
    }
    Ok(())
}

fn stream_chunk(value: Option<&Value>, label: &str) -> Check {
    let chunk = record(value, label)?;
    let index = || count(chunk.get("index"), &format!("{label} index")).map(|_| ());
    match string(chunk.get("type")) {
        Some("block-start") => {
            keys(chunk, &["type", "index", "blockType"], &[], label)?;
            index()?;
            non_empty(chunk.get("blockType"), &format!("{label} blockType"))
        }
        Some("text-delta" | "reasoning-delta") => {
            keys(chunk, &["type", "index", "text"], &[], label)?;
            index()?;
            string_value(chunk.get("text"), &format!("{label} text"))
        }
        Some("tool-call-delta") => {
            keys(chunk, &["type", "index", "id", "argumentsDelta"], &["name"], label)?;
            index()?;
            non_empty(chunk.get("id"), &format!("{label} id"))?;
            if chunk.contains_key("name") {
                string_value(chunk.get("name"), &format!("{label} name"))?;
            }
            string_value(chunk.get("argumentsDelta"), &format!("{label} argumentsDelta"))
        }
        Some("block-end") => {
            keys(chunk, &["type", "index", "block"], &[], label)?;
            index()?;
            content_block(chunk.get("block"), &format!("{label} block"))
        }
        Some("usage") => {
            keys(chunk, &["type", "usage"], &[], label)?;
            token_usage(chunk.get("usage"), &format!("{label} usage"))
        }
        Some("finish") => {
            keys(chunk, &["type", "reason"], &["replayState"], label)?;
            finish_reason(chunk.get("reason"), &format!("{label} reason"))?;
            if chunk.contains_key("replayState") {
                let replay_label = format!("{label} replayState");
                let replay = exact(chunk.get("replayState"), &replay_label, &["response"], &["blocks"])?;
                if replay.contains_key("blocks") && !replay.get("blocks").is_some_and(Value::is_array) {
                    return fail(format!("{replay_label} blocks must be an array"));
                }
            }
            Ok(())
        }
        _ => fail(format!("{label} has unknown stream chunk type {}", quoted(chunk.get("type")))),
    }
}

fn finish_reason(value: Option<&Value>, label: &str) -> Check {
    let reason = record(value, label)?;
    match string(reason.get("kind")) {
        Some("aborted" | "error") => {
            keys(reason, &["kind", "failure"], &[], label)?;
            return llm_failure(reason.get("failure"), &format!("{label} failure"));
        }
        Some("stop" | "tool-calls" | "max-tokens") => keys(reason, &["kind"], &[], label)?,
        _ => {}
    }
    non_empty(reason.get("kind"), &format!("{label} kind"))
}

fn turn_end_reason(value: Option<&Value>, label: &str) -> Check {
    let reason = record(value, label)?;
    match string(reason.get("kind")) {
        Some("completed" | "blocked" | "max-tokens" | "interrupted") => keys(reason, &["kind"], &[], label),
        Some("aborted") => {
            keys(reason, &["kind", "reason"], &[], label)?;
            let cause_label = format!("{label} abort cause");
            let cause = record(reason.get("reason"), &cause_label)?;
            if string(cause.get("kind")) == Some("hook") {
                keys(cause, &["kind", "reason"], &[], &cause_label)?;
                string_value(cause.get("reason"), &format!("{label} abort reason"))
            } else {
                keys(cause, &["kind"], &[], &cause_label)?;
                literal(cause.get("kind"), &["user", "parent", "disposed", "legacy"], &format!("{label} abort kind"))
            }
        }
        Some("error") => {
            keys(reason, &["kind", "error"], &[], label)?;
            llm_failure(reason.get("error"), &format!("{label} error"))
        }
        _ => non_empty(reason.get("kind"), &format!("{label} kind")),
    }
}

fn request_header(value: Option<&Value>, label: &str) -> Check {
    let header = exact(value, label, &["config"], &["adapterDefaults", "system", "tools"])?;
    let config_label = format!("{label} config");
    let config =
        exact(header.get("config"), &config_label, &["provider", "model"], &["reasoningEffort", "temperature", "maxTokens", "stop"])?;
    non_empty(config.get("provider"), &format!("{label} provider"))?;
    non_empty(config.get("model"), &format!("{label} model"))?;
    if config.contains_key("reasoningEffort") {
        non_empty(config.get("reasoningEffort"), &format!("{label} reasoningEffort"))?;
    }
    if config.contains_key("temperature") {
        finite(config.get("temperature"), &format!("{label} temperature"))?;
    }
    if config.contains_key("maxTokens") {
        positive(config.get("maxTokens"), &format!("{label} maxTokens"))?;
    }
    if config.contains_key("stop") {
        each(config.get("stop"), &format!("{label} stop"), |member, member_label| string_value(Some(member), member_label))?;
    }
    if header.contains_key("adapterDefaults") {
        let defaults = exact(header.get("adapterDefaults"), &format!("{label} adapterDefaults"), &[], &["reasoningEffort", "maxTokens"])?;
        for (key, marker) in defaults {
            literal_true(Some(marker), &format!("{label} adapterDefaults {key}"))?;
            if !config.contains_key(key) {
                return fail(format!("{label} adapter default {key} lacks config value"));
            }
        }
    }
    if header.contains_key("system") {
        string_value(header.get("system"), &format!("{label} system"))?;
    }
    if header.contains_key("tools") {
        each(header.get("tools"), &format!("{label} tools"), |member, member_label| {
            let schema = exact(Some(member), member_label, &["name", "description", "parameters"], &[])?;
            non_empty(schema.get("name"), &format!("{member_label} name"))?;
            string_value(schema.get("description"), &format!("{member_label} description"))?;
            record(schema.get("parameters"), &format!("{member_label} parameters")).map(|_| ())
        })?;
    }
    Ok(())
}

fn shadowed(data: &Object, event_seq: u64, label: &str) -> Check {
    let range = exact(data.get("shadowedRange"), &format!("{label} shadowedRange"), &["start", "end"], &[])?;
    let start = earlier_seq(range.get("start"), event_seq, &format!("{label} shadowedRange start"))?;
    let end = earlier_seq(range.get("end"), event_seq, &format!("{label} shadowedRange end"))?;
    let seqs = seq_array(data.get("shadowedSeqs"), event_seq, &format!("{label} shadowedSeqs"), true)?;
    if seqs.first() != Some(&start) || seqs.last() != Some(&end) {
        return fail(format!("{label} shadowedRange must match shadowedSeqs endpoints"));
    }
    count(data.get("shadowedTokenCount"), &format!("{label} shadowedTokenCount")).map(|_| ())
}

fn goal_change(data: &Object, label: &str) -> Check {
    literal(data.get("kind"), &["goal/change"], &format!("{label} kind"))?;
    literal_number(data.get("version"), &[1.0], &format!("{label} version"))?;
    let data_label = format!("{label} data");
    if string(data.get("operation")) == Some("clear") {
        keys(data, &["kind", "version", "operation", "cleared", "clearedAt"], &[], &data_label)?;
        let cleared_label = format!("{label} cleared");
        let reference = exact(data.get("cleared"), &cleared_label, &["id", "revision"], &[])?;
        non_empty(reference.get("id"), &format!("{cleared_label} id"))?;
        positive(reference.get("revision"), &format!("{cleared_label} revision"))?;
        return count(data.get("clearedAt"), &format!("{label} clearedAt")).map(|_| ());
    }
    keys(data, &["kind", "version", "operation", "goal", "roundsStarted", "createdAt", "updatedAt"], &[], &data_label)?;
    literal(data.get("operation"), &["create", "edit", "pause", "resume", "complete", "block"], &format!("{label} operation"))?;
    let goal_label = format!("{label} goal");
    let goal = exact(data.get("goal"), &goal_label, &["id", "revision", "objective", "phase", "maxGoalRounds"], &["blockedReason"])?;
    non_empty(goal.get("id"), &format!("{goal_label} id"))?;
    positive(goal.get("revision"), &format!("{goal_label} revision"))?;
    non_empty(goal.get("objective"), &format!("{goal_label} objective"))?;
    literal(goal.get("phase"), &["active", "paused", "blocked", "complete"], &format!("{goal_label} phase"))?;
    positive(goal.get("maxGoalRounds"), &format!("{goal_label} maxGoalRounds"))?;
    if string(goal.get("phase")) == Some("blocked") {
        let reason = exact(goal.get("blockedReason"), &format!("{goal_label} blockedReason"), &["code", "message"], &[])?;
        non_empty(reason.get("code"), &format!("{goal_label} blocked code"))?;
        non_empty(reason.get("message"), &format!("{goal_label} blocked message"))?;
    } else if goal.contains_key("blockedReason") {
        return fail(format!("{goal_label} blockedReason requires blocked phase"));
    }
    for key in ["roundsStarted", "createdAt", "updatedAt"] {
        count(data.get(key), &format!("{label} {key}"))?;
    }
    Ok(())
}

fn schedule_change(data: &Object, label: &str) -> Check {
    literal_number(data.get("version"), &[1.0], &format!("{label} version"))?;
    let data_label = format!("{label} data");
    let operation = string(data.get("operation"));
    if operation == Some("create") {
        keys(data, &["version", "operation", "schedule"], &[], &data_label)?;
        return schedule_record(data.get("schedule"), &format!("{label} schedule"));
    }
    let optional: &[&str] = if operation == Some("dispatch") { &["acceptedAt"] } else { &[] };
    keys(data, &["version", "operation", "id"], optional, &data_label)?;
    literal(data.get("operation"), &["delete", "dispatch"], &format!("{label} operation"))?;
    schedule_id(data.get("id"), &format!("{label} id"))?;
    if data.contains_key("acceptedAt") {
        instant(data.get("acceptedAt"), &format!("{label} acceptedAt"))?;
    }
    Ok(())
}

fn schedule_record(value: Option<&Value>, label: &str) -> Check {
    let schedule = record(value, label)?;
    match string(schedule.get("kind")) {
        Some("after") => {
            keys(schedule, &["id", "kind", "prompt", "afterSeconds", "scheduledAt"], &[], label)?;
            positive(schedule.get("afterSeconds"), &format!("{label} afterSeconds"))?;
        }
        Some("at") => keys(schedule, &["id", "kind", "prompt", "scheduledAt"], &[], label)?,
        Some("every") => {
            keys(schedule, &["id", "kind", "prompt", "everySeconds", "scheduledAt"], &[], label)?;
            if positive(schedule.get("everySeconds"), &format!("{label} everySeconds"))? < 300 {
                return fail(format!("{label} everySeconds must be at least 300"));
            }
        }
        _ => return fail(format!("{label} has unknown schedule kind")),
    }
    schedule_id(schedule.get("id"), &format!("{label} id"))?;
    non_empty(schedule.get("prompt"), &format!("{label} prompt"))?;
    instant(schedule.get("scheduledAt"), &format!("{label} scheduledAt"))
}

fn schedule_id(value: Option<&Value>, label: &str) -> Check {
    non_empty(value, label)?;
    let units: Vec<u16> = string(value).unwrap_or_default().encode_utf16().collect();
    let edge = [units.first(), units.last()];
    if edge.into_iter().flatten().any(|unit| dsh_js_text::is_js_whitespace(*unit)) {
        return fail(format!("{label} must not have surrounding whitespace"));
    }
    Ok(())
}

/// `fourDigitYearEpoch(value).kind === 'accepted'`: `YYYY-MM-DDTHH:MM:SS.mmmZ` naming a real
/// calendar date in years 0001 through 9999.
fn is_canonical_instant(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 24 {
        return false;
    }
    let separators = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':'), (19, b'.'), (23, b'Z')];
    if separators.iter().any(|(at, byte)| bytes[*at] != *byte) {
        return false;
    }
    let digits = |start: usize, end: usize| -> Option<u32> {
        bytes[start..end].iter().try_fold(0u32, |total, byte| byte.is_ascii_digit().then(|| total * 10 + u32::from(byte - b'0')))
    };
    let fields = (digits(0, 4), digits(5, 7), digits(8, 10), digits(11, 13), digits(14, 16), digits(17, 19), digits(20, 23));
    let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second), Some(_)) = fields else { return false };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year >= 1 && (1..=days).contains(&day) && hour < 24 && minute < 60 && second < 60
}

fn instant(value: Option<&Value>, label: &str) -> Check {
    if !string(value).is_some_and(is_canonical_instant) {
        return fail(format!("{label} must be a canonical UTC instant"));
    }
    Ok(())
}

fn title_source(value: Option<&Value>, label: &str) -> Check {
    let source = record(value, label)?;
    if string(source.get("kind")) == Some("provider") {
        keys(source, &["kind", "provider"], &["model"], label)?;
        non_empty(source.get("provider"), &format!("{label} provider"))?;
        if source.contains_key("model") {
            model_route(source.get("model"), &format!("{label} model"))?;
        }
        return Ok(());
    }
    keys(source, &["kind"], &[], label)?;
    literal(source.get("kind"), &["fallback", "user"], &format!("{label} kind"))
}

fn model_route(value: Option<&Value>, label: &str) -> Check {
    let route = exact(value, label, &["provider", "model"], &[])?;
    non_empty(route.get("provider"), &format!("{label} provider"))?;
    non_empty(route.get("model"), &format!("{label} model"))
}

fn subagent_descriptor(data: &Object, label: &str) -> Check {
    literal_number(data.get("version"), &[1.0, 2.0, 3.0], &format!("{label} version"))?;
    non_empty(data.get("provider"), &format!("{label} provider"))?;
    let composition = ["agentProvider", "agentModel", "persona", "toolFilter"];
    let version = data.get("version").and_then(Value::as_f64);
    let data_label = format!("{label} data");
    if version == Some(1.0) {
        keys(data, &["version", "provider", "label"], &composition, &data_label)?;
    } else if string(data.get("mode")) == Some("one-shot") {
        keys(data, &["mode", "version", "provider"], &["label"], &data_label)?;
        if data.contains_key("label") {
            string_value(data.get("label"), &format!("{label} label"))?;
        }
        return Ok(());
    } else {
        literal(data.get("mode"), &["continuable"], &format!("{label} mode"))?;
        let mut optional = composition.to_vec();
        if version == Some(3.0) {
            optional.push("agentReasoningEffort");
        }
        keys(data, &["mode", "version", "provider", "label"], &optional, &data_label)?;
    }
    // Descriptor v1 and v2 writers did not reject empty strings.
    let strict = version == Some(3.0);
    let field =
        |value: Option<&Value>, field_label: &str| if strict { non_empty(value, field_label) } else { string_value(value, field_label) };
    field(data.get("label"), &format!("{label} label"))?;
    for key in ["agentProvider", "agentModel", "agentReasoningEffort", "persona"] {
        if data.contains_key(key) {
            field(data.get(key), &format!("{label} {key}"))?;
        }
    }
    if strict && data.contains_key("agentProvider") != data.contains_key("agentModel") {
        return fail(format!("{label} agentProvider and agentModel must be paired"));
    }
    if data.contains_key("toolFilter") {
        let filter = exact(data.get("toolFilter"), &format!("{label} toolFilter"), &[], &["allow", "deny"])?;
        if !filter.contains_key("allow") && !filter.contains_key("deny") {
            return fail(format!("{label} toolFilter requires allow or deny"));
        }
        for key in ["allow", "deny"] {
            if filter.contains_key(key) {
                each(filter.get(key), &format!("{label} {key}"), |member, member_label| field(Some(member), member_label))?;
            }
        }
    }
    Ok(())
}

fn allowed_models(value: Option<&Value>, label: &str) -> Check {
    let mut seen: Vec<String> = Vec::new();
    let routes = each(value, label, |member, member_label| {
        let route = exact(Some(member), member_label, &["provider", "model"], &[])?;
        non_empty(route.get("provider"), &format!("{member_label} provider"))?;
        non_empty(route.get("model"), &format!("{member_label} model"))?;
        let key = format!("{}\0{}", string(route.get("provider")).unwrap_or_default(), string(route.get("model")).unwrap_or_default());
        if seen.contains(&key) {
            return fail(format!("{label} repeats route {key}"));
        }
        seen.push(key);
        Ok(())
    })?;
    if routes.is_empty() {
        return fail(format!("{label} must be non-empty"));
    }
    Ok(())
}

fn team_selector(data: &Object, label: &str) -> Check {
    literal_number(data.get("version"), &[1.0], &format!("{label} version"))?;
    non_empty(data.get("teamId"), &format!("{label} teamId"))
}

fn team_member(value: Option<&Value>, label: &str) -> Check {
    let member = exact(value, label, &["id", "name", "description", "provider", "context", "phase"], &["error"])?;
    non_empty(member.get("id"), &format!("{label} id"))?;
    for key in ["name", "description", "provider"] {
        string_value(member.get(key), &format!("{label} {key}"))?;
    }
    literal(member.get("context"), &["fresh", "fork"], &format!("{label} context"))?;
    literal(member.get("phase"), &["provisioning", "active", "failed"], &format!("{label} phase"))?;
    if member.contains_key("error") {
        string_value(member.get("error"), &format!("{label} error"))?;
    }
    Ok(())
}

fn team_task(value: Option<&Value>, label: &str) -> Check {
    let task = exact(value, label, &["id", "revision", "subject", "description", "status", "blockedBy", "writeScopes"], &["ownerId"])?;
    non_empty(task.get("id"), &format!("{label} id"))?;
    positive(task.get("revision"), &format!("{label} revision"))?;
    string_value(task.get("subject"), &format!("{label} subject"))?;
    string_value(task.get("description"), &format!("{label} description"))?;
    literal(task.get("status"), &["pending", "in_progress", "completed", "deleted"], &format!("{label} status"))?;
    if task.contains_key("ownerId") {
        non_empty(task.get("ownerId"), &format!("{label} ownerId"))?;
    }
    each(task.get("blockedBy"), &format!("{label} blockedBy"), |member, member_label| non_empty(Some(member), member_label))?;
    each(task.get("writeScopes"), &format!("{label} writeScopes"), |member, member_label| string_value(Some(member), member_label))?;
    Ok(())
}

fn team_message(value: Option<&Value>, label: &str) -> Check {
    let message = exact(value, label, &["id", "senderId", "senderName", "targetId", "delivery", "content"], &[])?;
    for key in ["id", "senderId", "targetId"] {
        non_empty(message.get(key), &format!("{label} {key}"))?;
    }
    string_value(message.get("senderName"), &format!("{label} senderName"))?;
    literal(message.get("delivery"), &["quiet", "wakeup"], &format!("{label} delivery"))?;
    content_blocks(message.get("content"), &format!("{label} content"))
}

fn workflow_identity(data: &Object, label: &str) -> Check {
    non_empty(data.get("runId"), &format!("{label} runId"))?;
    positive(data.get("seq"), &format!("{label} seq")).map(|_| ())
}

fn deepseek_search_body(value: Option<&Value>, label: &str) -> Check {
    let body = exact(value, label, &["model", "max_tokens", "messages", "tools"], &[])?;
    non_empty(body.get("model"), &format!("{label} model"))?;
    positive(body.get("max_tokens"), &format!("{label} max_tokens"))?;
    let messages = each(body.get("messages"), &format!("{label} messages"), |member, member_label| {
        let message = exact(Some(member), member_label, &["role", "content"], &[])?;
        literal(message.get("role"), &["user"], &format!("{member_label} role"))?;
        let content = each(message.get("content"), &format!("{member_label} content"), |block, block_label| {
            let text = exact(Some(block), block_label, &["type", "text"], &[])?;
            literal(text.get("type"), &["text"], &format!("{block_label} type"))?;
            string_value(text.get("text"), &format!("{block_label} text"))
        })?;
        if content.len() != 1 {
            return fail(format!("{member_label} content must contain one text block"));
        }
        Ok(())
    })?;
    if messages.len() != 1 {
        return fail(format!("{label} messages must contain one user message"));
    }
    let tools = each(body.get("tools"), &format!("{label} tools"), |member, member_label| {
        let tool = exact(Some(member), member_label, &["type", "name", "max_uses"], &[])?;
        literal(tool.get("type"), &["web_search_20250305"], &format!("{member_label} type"))?;
        literal(tool.get("name"), &["web_search"], &format!("{member_label} name"))?;
        positive(tool.get("max_uses"), &format!("{member_label} max_uses")).map(|_| ())
    })?;
    if tools.len() != 1 {
        return fail(format!("{label} tools must contain one web search tool"));
    }
    Ok(())
}

/// `assertReleasedSurfaceMetadata`: the surface references of one released event envelope.
/// @param event - the event envelope.
/// @param seq - the event seq, for earlier-reference checks.
/// @param event_type - the surface event type, for diagnostics.
/// @param forbid_assistant_sources - whether `assistant/message` rejects `sourceEventSeqs`.
/// @returns `Ok`, or the first violation.
pub fn assert_released_surface_metadata(event: &Object, seq: u64, event_type: &str, forbid_assistant_sources: bool) -> Check {
    let sources = event.get("sourceEventSeqs");
    if event_type == "assistant/message" && sources.is_some() && forbid_assistant_sources {
        return fail(format!("assistant/message {seq} retains obsolete chunk references"));
    }
    if let Some(sources) = sources {
        let Some(members) = sources.as_array() else { return fail(format!("{event_type} {seq} sourceEventSeqs must be an array")) };
        let mut seen = std::collections::HashSet::with_capacity(members.len());
        for member in members {
            let current = count(Some(member), &format!("{event_type} {seq} sourceEventSeqs member"))?;
            if current >= seq || !seen.insert(current) {
                return fail(format!("{event_type} {seq} sourceEventSeqs must be unique earlier seqs"));
            }
        }
        if members.is_empty() && event_type != "assistant/message" {
            return fail(format!("{event_type} {seq} sourceEventSeqs must be non-empty"));
        }
    }
    let operation = event.get("surfaceOp");
    if operation.is_none_or(|operation| operation == "append") {
        return Ok(());
    }
    let label = format!("{event_type} {seq} surfaceOp");
    let replacement = exact(operation, &label, &["op", "start", "end"], &[])?;
    if string(replacement.get("op")) != Some("replace") {
        return fail(format!("{label} must replace"));
    }
    let start = count(replacement.get("start"), &format!("{event_type} {seq} surface start"))?;
    let end = count(replacement.get("end"), &format!("{event_type} {seq} surface end"))?;
    if start >= seq || end >= seq {
        return fail(format!("{event_type} {seq} has an invalid surface replacement"));
    }
    Ok(())
}

/// `assertReleasedPayloadSemantics`: nested released payload rules of one known event.
/// @param event_type - the event type.
/// @param seq - the event seq.
/// @param value - the event payload.
/// @param version - source or current payload generation.
/// @returns `Ok`, or the first violation.
pub fn assert_released_payload_semantics(event_type: &str, seq: u64, value: Option<&Value>, version: u32) -> Check {
    let label = format!("{event_type} {seq}");
    let data = record(value, &format!("{label} data"))?;
    let at = |key: &str| format!("{label} {key}");
    match event_type {
        "agent-preset/selected" => string_value(data.get("agentPreset"), &at("agentPreset")),
        "agent/inbox/spliced" => {
            literal(data.get("target"), &["next-turn", "next-step"], &at("target"))?;
            count(data.get("start"), &at("start"))?;
            if data.contains_key("removedCount") {
                count(data.get("removedCount"), &at("removedCount"))?;
            }
            let message_label = at("inserted message");
            each(data.get("inserted"), &at("inserted"), |member, _| message(Some(member), &message_label, version, Expected::User))?;
            if data.contains_key("outcome") {
                literal(data.get("outcome"), &["canceled"], &at("outcome"))?;
            }
            Ok(())
        }
        "approval/asked" => {
            non_empty(data.get("id"), &at("id"))?;
            non_empty(data.get("toolName"), &at("toolName"))?;
            if data.contains_key("callId") {
                non_empty(data.get("callId"), &at("callId"))?;
            }
            if data.contains_key("reason") {
                string_value(data.get("reason"), &at("reason"))?;
            }
            Ok(())
        }
        "approval/decided" => {
            non_empty(data.get("id"), &at("id"))?;
            literal(data.get("outcome"), &["allowed-once", "rejected", "cancelled", "unavailable"], &at("outcome"))
        }
        "approval/policy" => {
            literal(data.get("policy"), &["ask", "never"], &at("policy"))?;
            if data.contains_key("source") {
                literal(data.get("source"), &["delegation"], &at("source"))?;
            }
            Ok(())
        }
        "assistant/chunk" => {
            coordinate_pair(data, &label)?;
            stream_chunk(data.get("chunk"), &at("chunk"))
        }
        "assistant/message" => {
            coordinate_pair(data, &label)?;
            message(data.get("message"), &at("message"), version, Expected::Assistant)?;
            if data.contains_key("usage") {
                token_usage(data.get("usage"), &at("usage"))?;
            }
            if data.contains_key("interrupted") {
                literal_true(data.get("interrupted"), &at("interrupted"))?;
            }
            Ok(())
        }
        "command/done" => {
            non_empty(data.get("commandId"), &at("commandId"))?;
            literal(data.get("kind"), &["success", "error"], &at("kind"))?;
            if data.contains_key("text") {
                string_value(data.get("text"), &at("text"))?;
            }
            if data.contains_key("sourceEventSeq") {
                earlier_seq(data.get("sourceEventSeq"), seq, &at("sourceEventSeq"))?;
            }
            Ok(())
        }
        "command/run" => {
            non_empty(data.get("commandId"), &at("commandId"))?;
            non_empty(data.get("name"), &at("name"))?;
            if data.contains_key("args") {
                string_value(data.get("args"), &at("args"))?;
            }
            let source = exact(data.get("source"), &at("source"), &["kind"], &[])?;
            literal(source.get("kind"), &["user"], &at("source kind"))
        }
        "compaction/start" | "compaction/end" => {
            non_empty(data.get("compactionId"), &at("compactionId"))?;
            if data.contains_key("sourceCommandId") {
                non_empty(data.get("sourceCommandId"), &at("sourceCommandId"))?;
            }
            if data.get("turn") != Some(&Value::Null) {
                count(data.get("turn"), &at("turn"))?;
            }
            if data.contains_key("error") {
                string_value(data.get("error"), &at("error"))?;
            }
            Ok(())
        }
        "compaction/prune" => shadowed(data, seq, &label),
        "compaction/summary" => {
            if data.get("llmStreamCall") == Some(&Value::Bool(true)) && !data.contains_key("rawOutput") {
                return fail(format!("{label} llmStreamCall requires rawOutput"));
            }
            non_empty(data.get("compactionId"), &at("compactionId"))?;
            if data.contains_key("sourceCommandId") {
                non_empty(data.get("sourceCommandId"), &at("sourceCommandId"))?;
            }
            content_blocks(data.get("summary"), &at("summary"))?;
            shadowed(data, seq, &label)?;
            non_empty(data.get("provider"), &at("provider"))?;
            non_empty(data.get("model"), &at("model"))?;
            if data.contains_key("maxTokens") {
                count(data.get("maxTokens"), &at("maxTokens"))?;
            }
            if data.contains_key("usage") {
                token_usage(data.get("usage"), &at("usage"))?;
            }
            if data.contains_key("rawOutput") {
                content_blocks(data.get("rawOutput"), &at("rawOutput"))?;
            }
            if data.contains_key("llmStreamCall") {
                literal_true(data.get("llmStreamCall"), &at("llmStreamCall"))?;
            }
            Ok(())
        }
        "feedback/record" => non_empty(data.get("text"), &at("text")),
        "goal/change" => goal_change(data, &label),
        "hook/invoked" => {
            count(data.get("turn"), &at("turn"))?;
            non_empty(data.get("point"), &at("point"))?;
            literal(data.get("dialect"), &["claude-code", "codex"], &at("dialect"))?;
            if data.contains_key("matcher") {
                string_value(data.get("matcher"), &at("matcher"))?;
            }
            non_empty(data.get("handlerId"), &at("handlerId"))
        }
        "hook/result" => {
            count(data.get("turn"), &at("turn"))?;
            for key in ["point", "handlerId", "decision"] {
                non_empty(data.get(key), &at(key))?;
            }
            if data.contains_key("exitCode") {
                safe_integer(data.get("exitCode"), &at("exitCode"))?;
            }
            if data.contains_key("stderrSummary") {
                string_value(data.get("stderrSummary"), &at("stderrSummary"))?;
            }
            if finite(data.get("durationMs"), &at("durationMs"))? < 0.0 {
                return fail(format!("{label} durationMs must be non-negative"));
            }
            Ok(())
        }
        "llm/retry" => {
            non_empty(data.get("retryId"), &at("retryId"))?;
            coordinate_pair(data, &label)?;
            non_empty(data.get("provider"), &at("provider"))?;
            literal(data.get("mode"), &["normal", "always"], &at("mode"))?;
            non_empty(data.get("policyKey"), &at("policyKey"))?;
            let retry = positive(data.get("retry"), &at("retry"))?;
            if string(data.get("mode")) == Some("normal") {
                if retry > positive(data.get("maxRetries"), &at("maxRetries"))? {
                    return fail(format!("{label} retry exceeds maxRetries"));
                }
            } else if data.contains_key("maxRetries") {
                return fail(format!("{label} always mode must omit maxRetries"));
            }
            let delay = finite(data.get("delayMs"), &at("delayMs"))?;
            if delay < 0.0 {
                return fail(format!("{label} delayMs must be non-negative"));
            }
            if delay > 2_147_483_647.0 {
                return fail(format!("{label} delayMs exceeds the timer range"));
            }
            llm_failure(data.get("failure"), &at("failure"))
        }
        "llm/retry-started" => {
            non_empty(data.get("retryId"), &at("retryId"))?;
            coordinate_pair(data, &label)?;
            positive(data.get("retry"), &at("retry")).map(|_| ())
        }
        "model/selection" => {
            non_empty(data.get("provider"), &at("provider"))?;
            non_empty(data.get("model"), &at("model"))?;
            if data.contains_key("reasoningEffort") {
                non_empty(data.get("reasoningEffort"), &at("reasoningEffort"))?;
            }
            Ok(())
        }
        "permission/preset" => non_empty(data.get("preset"), &at("preset")),
        "plan/mode" => boolean(data.get("active"), &at("active")),
        "request/context" => {
            non_empty(data.get("provider"), &at("provider"))?;
            non_empty(data.get("model"), &at("model"))?;
            if data.contains_key("contextWindow") {
                positive(data.get("contextWindow"), &at("contextWindow"))?;
            }
            Ok(())
        }
        "request/header" => {
            request_header(data.get("header"), &at("header"))?;
            literal(data.get("reason"), &["initial", "resume", "change", "series"], &at("reason"))?;
            if data.contains_key("startsSeries") {
                literal_true(data.get("startsSeries"), &at("startsSeries"))?;
            }
            Ok(())
        }
        "sandbox/mode" => {
            literal(data.get("mode"), &["read-only", "workspace-write", "danger-full-access"], &at("mode"))?;
            if data.contains_key("source") {
                literal(data.get("source"), &["delegation"], &at("source"))?;
            }
            Ok(())
        }
        "schedule/change" => schedule_change(data, &label),
        "session-log-deepseek/delivery-accepted" => {
            let accepted = match data.get("sessionFormatVersion") {
                None => 0,
                version => count(version, &at("sessionFormatVersion"))?,
            };
            if accepted != u64::from(version) {
                return Ok(());
            }
            non_empty(data.get("sessionId"), &at("sessionId"))?;
            earlier_seq(data.get("throughSeq"), seq, &at("throughSeq")).map(|_| ())
        }
        "session/end-seed" => Ok(()),
        "session/title" => {
            non_empty(data.get("title"), &at("title"))?;
            seq_array(data.get("messageSeqs"), seq, &at("messageSeqs"), false)?;
            title_source(data.get("source"), &at("source"))
        }
        "session/title-llm-request" => {
            non_empty(data.get("titleProvider"), &at("titleProvider"))?;
            seq_array(data.get("messageSeqs"), seq, &at("messageSeqs"), true)?;
            model_route(data.get("route"), &at("route"))?;
            string_value(data.get("system"), &at("system"))?;
            let message_label = at("message");
            each(data.get("messages"), &at("messages"), |member, _| message(Some(member), &message_label, version, Expected::Any))?;
            positive(data.get("maxTokens"), &at("maxTokens")).map(|_| ())
        }
        "step/end" | "step/start" => coordinate_pair(data, &label),
        "subagent/descriptor" => subagent_descriptor(data, &label),
        "subagent/model-selection-policy" => allowed_models(data.get("allowedModels"), &at("allowedModels")),
        "team/member" => {
            team_selector(data, &label)?;
            team_member(data.get("member"), &at("member"))
        }
        "team/message/delivered" => {
            team_selector(data, &label)?;
            non_empty(data.get("messageId"), &at("messageId"))?;
            non_empty(data.get("targetId"), &at("targetId"))
        }
        "team/message/queued" => {
            team_selector(data, &label)?;
            team_message(data.get("message"), &at("message"))
        }
        "team/task" => {
            team_selector(data, &label)?;
            team_task(data.get("task"), &at("task"))
        }
        "todo/write" => each(data.get("todos"), &at("todos"), |member, member_label| {
            let item = exact(Some(member), member_label, &["content", "status"], &[])?;
            string_value(item.get("content"), &format!("{member_label} content"))?;
            literal(item.get("status"), &["pending", "in_progress", "completed"], &format!("{member_label} status"))
        })
        .map(|_| ()),
        "tool-workflow/agent-end" => {
            workflow_identity(data, &label)?;
            literal(data.get("outcome"), &["completed", "failed", "cancelled"], &at("outcome"))
        }
        "tool-workflow/agent-start" => {
            workflow_identity(data, &label)?;
            string_value(data.get("label"), &at("label"))?;
            if data.contains_key("phase") {
                string_value(data.get("phase"), &at("phase"))?;
            }
            non_empty(data.get("childId"), &at("childId"))
        }
        "tool-workflow/run-end" => {
            non_empty(data.get("runId"), &at("runId"))?;
            literal(data.get("stopReason"), &["completed", "cancelled", "error"], &at("stopReason"))
        }
        "tool-workflow/run-start" => {
            non_empty(data.get("runId"), &at("runId"))?;
            non_empty(data.get("name"), &at("name"))
        }
        "tool/call" => {
            coordinate_pair(data, &label)?;
            non_empty(data.get("callId"), &at("callId"))?;
            non_empty(data.get("name"), &at("name"))?;
            string_value(data.get("arguments"), &at("arguments"))
        }
        "tool/code-dispatch" | "tool/code-dispatch-start" => {
            for key in ["rootCallId", "parentCallId", "subCallId", "name"] {
                non_empty(data.get(key), &at(key))?;
            }
            if event_type == "tool/code-dispatch" {
                boolean(data.get("isError"), &at("isError"))?;
                content_blocks(data.get("content"), &at("content"))?;
            }
            Ok(())
        }
        "tool/result" => {
            coordinate_pair(data, &label)?;
            message(data.get("message"), &at("message"), version, Expected::Tool)?;
            if data.contains_key("error") {
                let error = exact(data.get("error"), &at("error"), &["name", "code"], &[])?;
                non_empty(error.get("name"), &at("error name"))?;
                non_empty(error.get("code"), &at("error code"))?;
            }
            Ok(())
        }
        "turn/end" => {
            count(data.get("turn"), &at("turn"))?;
            turn_end_reason(data.get("reason"), &at("reason"))
        }
        "turn/start" => count(data.get("turn"), &at("turn")).map(|_| ()),
        "user/message" => message(value, &label, version, Expected::User),
        "web/deepseek-search-llm-request" => {
            non_empty(data.get("endpoint"), &at("endpoint"))?;
            non_empty(data.get("apiVersion"), &at("apiVersion"))?;
            deepseek_search_body(data.get("body"), &at("body"))
        }
        _ => fail(format!("released payload validator is missing event {}", Value::from(event_type))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_instants_need_a_real_calendar_date() {
        assert!(is_canonical_instant("2024-02-29T23:59:59.999Z"));
        assert!(!is_canonical_instant("2023-02-29T00:00:00.000Z"));
        assert!(!is_canonical_instant("0000-01-01T00:00:00.000Z"));
        assert!(!is_canonical_instant("2024-01-01T00:00:00Z"));
    }

    #[test]
    fn reports_unexpected_members_before_missing_ones() {
        let error = assert_released_payload_semantics("turn/start", 0, Some(&json!({})), 2).unwrap_err();
        assert_eq!(error.message, "turn/start 0 turn must be a non-negative safe integer");
        let data = json!({"turn":1,"reason":{"kind":"completed","extra":1}});
        let error = assert_released_payload_semantics("turn/end", 0, Some(&data), 2).unwrap_err();
        assert_eq!(error.message, "turn/end 0 reason has unexpected member \"extra\"");
    }

    #[test]
    fn tool_results_need_one_matching_wrapper() {
        let data = json!({"turn":1,"step":1,"message":{"id":"r","role":"user","source":{"kind":"tool","callId":"c"},
            "content":[{"type":"tool-result","toolCallId":"c","content":[]}]}});
        assert_eq!(assert_released_payload_semantics("tool/result", 3, Some(&data), 2), Ok(()));
        let mut other = data.clone();
        other["message"]["content"][0]["toolCallId"] = json!("d");
        assert!(assert_released_payload_semantics("tool/result", 3, Some(&other), 2).is_err());
    }
}
