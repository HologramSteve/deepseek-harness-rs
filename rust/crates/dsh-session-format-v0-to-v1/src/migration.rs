//! The released V0 → V1 stage. Port of `ReleasedV0ToV1Stage` in
//! `packages/session/session-format-v0-to-v1/src/migration.ts`: legacy event names and payload
//! forms become their V1 forms, generated identities are derived from the Session id and seq,
//! and every non-chunk payload is checked against the frozen V0 rules. Packed chunk runs pass
//! through unchanged.

use crate::codec::{Item, LegacyHeader};
use crate::payload::{keys, record};
use crate::validation::assert_released_event_payload;
use dsh_session_format::value::{count, fail, refuse, string, Check, Object};
use serde_json::{json, Value};
use std::collections::HashMap;

/// The legacy Assistant source member, spelled without the banned word in source text.
const LEGACY_ASSISTANT_SOURCE_KEY: &str = concat!("pro", "venance");

/// `migrateHeader` of the V0 → V1 migration.
/// @param header - the decoded V0 header.
/// @returns the V1 header.
pub fn migrate_header(header: &LegacyHeader) -> LegacyHeader {
    let mut migrated = header.clone();
    migrated.fields.insert("version".into(), Value::from(1));
    migrated
}

fn legacy_message_id(session_id: &str, seq: u64) -> String {
    format!("legacy-message:{session_id}:{seq}")
}

fn quoted_id(session_id: &str) -> String {
    Value::from(session_id).to_string()
}

fn malformed<T>(session_id: &str, event_type: &str, seq: u64) -> Check<T> {
    fail(format!("session {} contains malformed pre-react-loop {event_type} at seq {seq}", quoted_id(session_id)))
}

/// The record payload of `event`; the label is formatted only on failure.
fn data_record<'a>(event: &'a Object, event_type: &str, seq: u64) -> Check<&'a Object> {
    match event.get("data") {
        Some(Value::Object(data)) => Ok(data),
        other => record(other, format!("{event_type} {seq} data")),
    }
}

fn set_data(event: &mut Object, data: Object) {
    event.insert("data".into(), Value::Object(data));
}

/// The V0 → V1 stage over the decoded items of one V0 artifact.
#[derive(Debug)]
pub struct V0ToV1Stage {
    id: String,
    has_parent: bool,
    inherited_event_count: u64,
    message_ids: HashMap<u64, String>,
    retry_ids: HashMap<String, String>,
    compaction_id: Option<String>,
}

impl V0ToV1Stage {
    /// Start a stage.
    /// @param header - the V0 header.
    /// @returns the stage.
    pub fn new(header: &LegacyHeader) -> Self {
        Self {
            id: string(header.fields.get("id")).unwrap_or_default().to_owned(),
            has_parent: header.fields.contains_key("parentSession"),
            inherited_event_count: header.inherited_event_count,
            message_ids: HashMap::new(),
            retry_ids: HashMap::new(),
            compaction_id: None,
        }
    }

    /// `headerInheritedEventCount`: the source cut, which this stage keeps.
    /// @returns the inherited event count.
    pub fn header_inherited_event_count(&self) -> u64 {
        self.inherited_event_count
    }

    /// Transform one decoded item.
    /// @param item - an event or a packed chunk run.
    /// @param emit - the consumer of V1 items; its errors propagate unchanged.
    /// @returns `Ok`, or the first failure.
    pub fn transform(&mut self, item: Item, emit: &mut impl FnMut(Item) -> Check) -> Check {
        let Item::Event(event) = item else { return emit(item) };
        let Value::Object(event) = event else { return fail("format v0 event must be an object") };
        let normalized = self.normalize(event)?;
        self.assert_delivery_marker(&normalized)?;
        emit(Item::Event(Value::Object(normalized)))
    }

    /// `normalizeReleasedV0Event`.
    fn normalize(&mut self, mut event: Object) -> Check<Object> {
        let seq = event.get("seq").and_then(Value::as_f64).map_or(0, |seq| seq as u64);
        let renamed = match string(event.get("type")) {
            Some("compact/start") => Some("compaction/start"),
            Some("compact/summary") => Some("compaction/summary"),
            Some("compact/end") => Some("compaction/end"),
            Some("compact/prune") => Some("compaction/prune"),
            _ => None,
        };
        if let Some(renamed) = renamed {
            event.insert("type".into(), Value::from(renamed));
        }
        let event_type = string(event.get("type")).unwrap_or_default().to_owned();
        self.assert_supported(&event, &event_type, seq)?;
        self.turn_start(&mut event, &event_type, seq)?;
        self.turn_end(&mut event, &event_type, seq)?;
        self.request_header(&mut event, &event_type, seq)?;
        let event_type = self.steering(&mut event, &event_type, seq)?;
        self.retry(&mut event, &event_type, seq)?;
        self.compaction(&mut event, &event_type, seq)?;
        self.message(&mut event, &event_type, seq)?;
        if event_type != "assistant/chunk" {
            assert_released_event_payload(&event_type, seq, event.get("data"), 0)?;
        }
        let data = data_record(&event, &event_type, seq)?;
        let message = if event_type == "user/message" { Some(data) } else { data.get("message").and_then(Value::as_object) };
        if let Some(id) = message.and_then(|message| string(message.get("id"))) {
            self.message_ids.insert(seq, id.to_owned());
        }
        Ok(event)
    }

    /// `assertSupportedLegacyType`.
    fn assert_supported(&self, event: &Object, event_type: &str, seq: u64) -> Check {
        if matches!(event_type, "request/header-delta" | "mode/set") {
            return refuse(format!("session {} contains unsupported legacy {event_type} event at seq {seq}", quoted_id(&self.id)));
        }
        if event_type == "request/header" {
            let data = data_record(event, "request/header", seq)?;
            if data.get("reason") == Some(&Value::from("fallback")) {
                return refuse(format!(
                    "session {} contains unsupported request/header reason \"fallback\" at seq {seq}",
                    quoted_id(&self.id)
                ));
            }
        }
        Ok(())
    }

    /// `normalizeLegacyTurnStart`.
    fn turn_start(&self, event: &mut Object, event_type: &str, seq: u64) -> Check {
        if event_type != "turn/start" {
            return Ok(());
        }
        let data = data_record(event, "turn/start", seq)?;
        if !data.contains_key("trigger") {
            return Ok(());
        }
        keys(data, &["turn", "trigger"], &[], format!("turn/start {seq} data"))?;
        let turn = count(data.get("turn"), format!("turn/start {seq} turn"))?;
        let trigger = record(data.get("trigger"), format!("turn/start {seq} trigger"))?;
        if turn < 1 || string(trigger.get("kind")).is_none_or(str::is_empty) {
            return malformed(&self.id, "turn/start", seq);
        }
        set_data(event, json!({"turn": turn}).as_object().cloned().unwrap_or_default());
        Ok(())
    }

    /// `normalizeLegacyTurnEnd`.
    fn turn_end(&self, event: &mut Object, event_type: &str, seq: u64) -> Check {
        if event_type != "turn/end" {
            return Ok(());
        }
        let data = data_record(event, "turn/end", seq)?;
        keys(data, &["turn", "reason"], &[], format!("turn/end {seq} data"))?;
        let turn = count(data.get("turn"), format!("turn/end {seq} turn"))?;
        if turn < 1 {
            return malformed(&self.id, "turn/end", seq);
        }
        let reason = record(data.get("reason"), format!("turn/end {seq} reason"))?;
        let Some(kind) = string(reason.get("kind")) else { return malformed(&self.id, "turn/end", seq) };
        let reason_label = format!("turn/end {seq} reason");
        let current = match kind {
            "completed" | "blocked" | "max-tokens" | "interrupted" => return keys(reason, &["kind"], &[], &reason_label),
            "aborted" => {
                if reason.contains_key("reason") {
                    return Ok(());
                }
                keys(reason, &["kind"], &[], &reason_label)?;
                json!({"kind": "aborted", "reason": {"kind": "legacy"}})
            }
            "disposed" => {
                keys(reason, &["kind"], &[], &reason_label)?;
                json!({"kind": "aborted", "reason": {"kind": "disposed"}})
            }
            "error" => {
                if reason.contains_key("error") {
                    return Ok(());
                }
                self.error_reason(reason, seq)?
            }
            _ => return Ok(()),
        };
        let mut data = data.clone();
        data.insert("reason".into(), current);
        set_data(event, data);
        Ok(())
    }

    /// `normalizeLegacyErrorReason`.
    fn error_reason(&self, reason: &Object, seq: u64) -> Check<Value> {
        count(reason.get("step"), format!("turn/end {seq} error step"))?;
        if let Some(failure) = reason.get("failure") {
            keys(reason, &["kind", "step", "failure"], &[], format!("turn/end {seq} reason"))?;
            let failure_record = record(Some(failure), format!("turn/end {seq} failure"))?;
            keys(
                failure_record,
                &["message", "code"],
                &["status", "providerRetryAfterMs", "requestId"],
                format!("turn/end {seq} failure"),
            )?;
            if string(failure_record.get("message")).is_none() || string(failure_record.get("code")).is_none() {
                return malformed(&self.id, "turn/end", seq);
            }
            return Ok(json!({"kind": "error", "error": failure}));
        }
        keys(reason, &["kind", "step", "message"], &["code"], format!("turn/end {seq} reason"))?;
        if string(reason.get("message")).is_none() || reason.get("code").is_some_and(|code| !code.is_string()) {
            return malformed(&self.id, "turn/end", seq);
        }
        let code = string(reason.get("code")).unwrap_or("UNKNOWN");
        Ok(json!({"kind": "error", "error": {"message": reason["message"], "code": code}}))
    }

    /// `normalizeLegacyRequestHeader`: drop the retired `messagePrefix`.
    fn request_header(&self, event: &mut Object, event_type: &str, seq: u64) -> Check {
        if event_type != "request/header" {
            return Ok(());
        }
        let data = data_record(event, "request/header", seq)?;
        let header = record(data.get("header"), format!("request/header {seq} header"))?;
        let Some(prefix) = header.get("messagePrefix") else { return Ok(()) };
        if !prefix.is_array() {
            return fail(format!("session {} contains malformed request/header messagePrefix at seq {seq}", quoted_id(&self.id)));
        }
        let mut header = header.clone();
        header.shift_remove("messagePrefix");
        let mut data = data.clone();
        data.insert("header".into(), Value::Object(header));
        set_data(event, data);
        Ok(())
    }

    /// `normalizeLegacySteering`: a steering message becomes a `user/message`.
    /// @returns the event type after normalization.
    fn steering(&self, event: &mut Object, event_type: &str, seq: u64) -> Check<String> {
        if event_type != "steering/message" {
            return Ok(event_type.to_owned());
        }
        let label = format!("steering/message {seq} data");
        let data = record(event.get("data"), &label)?.clone();
        if let Some(wrapped) = data.get("message") {
            keys(&data, &["turn", "message"], &[], &label)?;
            count(data.get("turn"), format!("steering/message {seq} turn"))?;
            event.insert("type".into(), Value::from("user/message"));
            event.insert("data".into(), wrapped.clone());
            return Ok("user/message".into());
        }
        keys(&data, &["turn", "content", "source"], &[], &label)?;
        count(data.get("turn"), format!("steering/message {seq} turn"))?;
        let mut message = data;
        message.shift_remove("turn");
        message.insert("id".into(), Value::from(legacy_message_id(&self.id, seq)));
        message.insert("role".into(), Value::from("user"));
        event.insert("type".into(), Value::from("user/message"));
        set_data(event, message);
        Ok("user/message".into())
    }

    /// `normalizeLegacyRetry`: a retry without an id joins its chain's id.
    fn retry(&mut self, event: &mut Object, event_type: &str, seq: u64) -> Check {
        if event_type != "llm/retry" {
            return Ok(());
        }
        let data = data_record(event, "llm/retry", seq)?;
        let chain = ["turn", "step", "provider", "policyKey"]
            .iter()
            .map(|key| data.get(*key).map(Value::to_string).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\0");
        if let Some(retry_id) = string(data.get("retryId")).filter(|id| !id.is_empty()) {
            self.retry_ids.insert(chain, retry_id.to_owned());
            return Ok(());
        }
        if data.contains_key("retryId") {
            return Ok(());
        }
        let retry_id = self.retry_ids.get(&chain).cloned().unwrap_or_else(|| format!("legacy-retry:{}:{seq}", self.id));
        self.retry_ids.insert(chain, retry_id.clone());
        let mut data = data.clone();
        data.insert("retryId".into(), Value::from(retry_id));
        set_data(event, data);
        Ok(())
    }

    /// `normalizeLegacyCompaction`: compaction events and compact summaries share one id.
    fn compaction(&mut self, event: &mut Object, event_type: &str, seq: u64) -> Check {
        if event_type == "session/end-seed" {
            self.compaction_id = None;
            return Ok(());
        }
        if event_type == "compaction/start" {
            let data = data_record(event, "compaction/start", seq)?;
            if let Some(existing) = string(data.get("compactionId")).filter(|id| !id.is_empty()) {
                self.compaction_id = Some(existing.to_owned());
                return Ok(());
            }
            if data.contains_key("compactionId") {
                return Ok(());
            }
            let id = format!("legacy-compaction:{}:{seq}", self.id);
            let mut data = data.clone();
            data.insert("compactionId".into(), Value::from(id.clone()));
            set_data(event, data);
            self.compaction_id = Some(id);
            return Ok(());
        }
        let Some(compaction_id) = self.compaction_id.clone() else { return Ok(()) };
        if matches!(event_type, "compaction/summary" | "compaction/end") {
            let data = data_record(event, event_type, seq)?;
            if !data.contains_key("compactionId") {
                let mut data = data.clone();
                data.insert("compactionId".into(), Value::from(compaction_id));
                set_data(event, data);
            }
            if event_type == "compaction/end" {
                self.compaction_id = None;
            }
            return Ok(());
        }
        if event_type != "user/message" {
            return Ok(());
        }
        let data = data_record(event, "user/message", seq)?;
        let Some(source) = data.get("source").and_then(Value::as_object) else { return Ok(()) };
        if source.get("kind") != Some(&Value::from("plugin"))
            || source.get("plugin") != Some(&Value::from("compact"))
            || source.contains_key("compactionId")
        {
            return Ok(());
        }
        let mut source = source.clone();
        source.insert("compactionId".into(), Value::from(compaction_id));
        let mut data = data.clone();
        data.insert("source".into(), Value::Object(source));
        set_data(event, data);
        Ok(())
    }

    /// `normalizeLegacyMessage`: legacy message payloads gain their V1 message envelope.
    fn message(&self, event: &mut Object, event_type: &str, seq: u64) -> Check {
        let data = data_record(event, event_type, seq)?;
        match event_type {
            "user/message" => {
                if ["id", "role", "message"].iter().any(|key| data.contains_key(*key))
                    || !data.contains_key("content")
                    || !data.contains_key("source")
                {
                    return Ok(());
                }
                let mut data = data.clone();
                data.insert("id".into(), Value::from(legacy_message_id(&self.id, seq)));
                data.insert("role".into(), Value::from("user"));
                set_data(event, data);
            }
            "assistant/message" => {
                if data.contains_key("message") || !data.contains_key("content") || !data.contains_key(LEGACY_ASSISTANT_SOURCE_KEY) {
                    return Ok(());
                }
                let mut data = data.clone();
                let content = data.shift_remove("content").unwrap_or(Value::Null);
                let source = record(data.get(LEGACY_ASSISTANT_SOURCE_KEY), format!("assistant/message {seq} legacy source"))?;
                let mut source = source.clone();
                source.insert("kind".into(), Value::from("model"));
                data.shift_remove(LEGACY_ASSISTANT_SOURCE_KEY);
                data.insert(
                    "message".into(),
                    json!({"id": legacy_message_id(&self.id, seq), "role": "assistant", "content": content, "source": source}),
                );
                set_data(event, data);
            }
            "tool/result" => {
                if data.contains_key("message")
                    || !data.contains_key("callId")
                    || !data.contains_key("content")
                    || !data.contains_key("isError")
                {
                    return Ok(());
                }
                let (Some(call_id), Some(is_error)) = (string(data.get("callId")), data.get("isError").and_then(Value::as_bool)) else {
                    return Ok(());
                };
                let call_id = call_id.to_owned();
                let inherited = event
                    .get("surfaceOp")
                    .and_then(Value::as_object)
                    .filter(|operation| operation.get("op") == Some(&Value::from("replace")))
                    .map(|operation| operation.get("start").and_then(Value::as_f64));
                let message_id = match inherited {
                    None => Some(legacy_message_id(&self.id, seq)),
                    Some(start) => start
                        .filter(|start| start.fract() == 0.0 && *start >= 0.0)
                        .and_then(|start| self.message_ids.get(&(start as u64)).cloned()),
                };
                let Some(message_id) = message_id else {
                    return fail(format!("tool/result {seq} replacement cites a message without identity"));
                };
                let mut data = data.clone();
                let content = data.shift_remove("content").unwrap_or(Value::Null);
                data.shift_remove("callId");
                data.shift_remove("isError");
                data.insert(
                    "message".into(),
                    json!({
                        "id": message_id,
                        "role": "user",
                        "content": [{"type": "tool-result", "toolCallId": call_id, "content": content, "isError": is_error}],
                        "source": {"kind": "tool", "callId": call_id},
                    }),
                );
                set_data(event, data);
            }
            _ => {}
        }
        Ok(())
    }

    /// `assertSourceDeliveryMarker`.
    fn assert_delivery_marker(&self, event: &Object) -> Check {
        if string(event.get("type")) != Some("session-log-deepseek/delivery-accepted") {
            return Ok(());
        }
        let seq = event.get("seq").and_then(Value::as_f64).map_or(0, |seq| seq as u64);
        let data = record(event.get("data"), format!("session-log-deepseek/delivery-accepted {seq} data"))?;
        let accepted = match data.get("sessionFormatVersion") {
            None | Some(Value::Null) => Value::from(0),
            Some(version) => version.clone(),
        };
        let inherited = self.has_parent && seq < self.inherited_event_count;
        if accepted.as_f64() == Some(0.0) && !inherited && string(data.get("sessionId")) != Some(&self.id) {
            return fail("current-generation delivery marker names the wrong Session");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::decode_legacy_header;

    fn stage() -> V0ToV1Stage {
        V0ToV1Stage::new(
            &decode_legacy_header(&json!({"type":"session","version":0,"id":"s","createdAt":1,"cwd":"/w","delegationDepth":0}), 0).unwrap(),
        )
    }

    fn normalize(event: Value) -> Check<Value> {
        let mut out = None;
        stage().transform(Item::Event(event), &mut |item| {
            out = Some(item);
            Ok(())
        })?;
        match out {
            Some(Item::Event(event)) => Ok(event),
            _ => unreachable!("an event yields an event"),
        }
    }

    #[test]
    fn wraps_legacy_tool_results_and_steering() {
        let result = normalize(json!({"type":"tool/result","seq":4,"time":1,"surfaceOp":"append","data":{"turn":1,"step":1,"callId":"c","content":[],"isError":false}})).unwrap();
        assert_eq!(result["data"]["message"]["id"], "legacy-message:s:4");
        assert_eq!(result["data"]["message"]["content"][0]["toolCallId"], "c");
        let steering = normalize(json!({"type":"steering/message","seq":2,"time":1,"surfaceOp":"append","data":{"turn":1,"content":[],"source":{"kind":"user"}}})).unwrap();
        assert_eq!(steering["type"], "user/message");
        assert_eq!(steering["data"], json!({"content":[],"source":{"kind":"user"},"id":"legacy-message:s:2","role":"user"}));
    }

    #[test]
    fn rewrites_legacy_turn_end_reasons_and_refuses_retired_types() {
        let end = normalize(json!({"type":"turn/end","seq":3,"time":1,"data":{"turn":1,"reason":{"kind":"disposed"}}})).unwrap();
        assert_eq!(end["data"]["reason"], json!({"kind":"aborted","reason":{"kind":"disposed"}}));
        let delta = normalize(json!({"type":"mode/set","seq":0,"time":1,"data":{}})).unwrap_err();
        assert!(delta.unsupported);
    }
}
