//! Incremental compaction of one Assistant attempt. Port of `AssistantStreamAccumulator` in
//! `packages/llm/llm/src/assistant-stream.ts` over decoded JSON chunks.

use serde_json::{Map, Value};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn is_safe_integer(value: f64) -> bool {
    value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER
}

/// A JavaScript number as a JSON value: integral values as integers.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.2e18 && !(value == 0.0 && value.is_sign_negative()) {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

fn is_lossless(value: &Value) -> bool {
    match value {
        Value::Number(number) => number.as_f64().is_none_or(|number| !(number == 0.0 && number.is_sign_negative())),
        Value::Array(items) => items.iter().all(is_lossless),
        Value::Object(members) => members.values().all(is_lossless),
        _ => true,
    }
}

/// `String(value)` for the time diagnostic.
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(_)) => "[array]".into(),
        Some(Value::Object(_)) => "[object Object]".into(),
        Some(other) => other.to_string(),
    }
}

/// `safeGap`: the integral gap between two times, when it is exact.
fn safe_gap(previous: f64, next: f64) -> Option<f64> {
    let gap = next - previous;
    (is_safe_integer(gap) && previous + gap == next).then_some(gap)
}

#[derive(Debug, Clone)]
struct Pending {
    /// The durable record, in its snapshot member order.
    record: Map<String, Value>,
    /// Time of the last member; absent for a raw `chunk` record.
    last_time: f64,
}

impl Pending {
    fn kind(&self) -> &str {
        self.record.get("type").and_then(Value::as_str).unwrap_or_default()
    }

    fn extend(&mut self, gap: f64, member_key: &str, member: Value, time: f64) {
        if let Some(Value::Array(gaps)) = self.record.get_mut("dt") {
            gaps.push(number(gap));
        }
        if let Some(Value::Array(members)) = self.record.get_mut(member_key) {
            members.push(member);
        }
        self.last_time = time;
    }
}

/// Packs timed model chunks into compact stream records.
#[derive(Debug, Clone, Default)]
pub struct AssistantStreamAccumulator {
    records: Vec<Pending>,
}

impl AssistantStreamAccumulator {
    /// An empty accumulator.
    /// @returns the accumulator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one timed chunk.
    /// @param time - the chunk's Session timestamp.
    /// @param chunk - the model chunk.
    /// @returns `Ok`, or the `TypeError` text the TypeScript accumulator throws.
    pub fn push(&mut self, time: Option<&Value>, chunk: Option<&Value>) -> Result<(), String> {
        let time = match time.and_then(Value::as_f64) {
            Some(time) if is_safe_integer(time) => time,
            _ => return Err(format!("Assistant stream time must be a safe integer, got {}", js_string(time))),
        };
        let Some(chunk) = chunk.filter(|chunk| is_lossless(chunk)) else {
            return Err("Assistant stream chunk must be losslessly JSON-serializable".into());
        };
        if chunk.is_null() {
            return Err("Cannot read properties of null (reading 'type')".into());
        }
        let object = chunk.as_object();
        let field = |key: &str| object.and_then(|object| object.get(key));
        let kind = field("type").and_then(Value::as_str).unwrap_or_default();
        match kind {
            "text-delta" | "reasoning-delta" | "tool-call-delta" => {
                let index = field("index").and_then(Value::as_f64);
                let Some(index) = index.filter(|index| is_safe_integer(*index) && *index >= 0.0 && !index.is_sign_negative()) else {
                    return Err(format!("{kind} index must be a non-negative safe integer"));
                };
                if kind == "tool-call-delta" {
                    self.push_tool_delta(time, index, chunk)
                } else {
                    let Some(text) = field("text").filter(|text| text.is_string()) else {
                        return Err(format!("{kind} text must be a string"));
                    };
                    let run = if kind == "text-delta" { "text-chunks" } else { "reasoning-chunks" };
                    let gap = self
                        .records
                        .last()
                        .filter(|previous| previous.kind() == run)
                        .and_then(|previous| safe_gap(previous.last_time, time));
                    match (self.records.last_mut(), gap) {
                        (Some(previous), Some(gap)) if previous.record.get("index").and_then(Value::as_f64) == Some(index) => {
                            previous.extend(gap, "texts", text.clone(), time);
                        }
                        _ => {
                            let mut record = Map::new();
                            record.insert("type".into(), Value::from(run));
                            record.insert("time0".into(), number(time));
                            record.insert("index".into(), number(index));
                            record.insert("dt".into(), Value::Array(Vec::new()));
                            record.insert("texts".into(), Value::Array(vec![text.clone()]));
                            self.records.push(Pending { record, last_time: time });
                        }
                    }
                    Ok(())
                }
            }
            "block-start" | "block-end" | "usage" | "finish" => {
                self.push_raw(time, chunk);
                Ok(())
            }
            _ => Err(format!("unreachable variant in AssistantStreamAccumulator.push: {chunk}")),
        }
    }

    fn push_raw(&mut self, time: f64, chunk: &Value) {
        let mut record = Map::new();
        record.insert("type".into(), Value::from("chunk"));
        record.insert("time".into(), number(time));
        record.insert("chunk".into(), chunk.clone());
        self.records.push(Pending { record, last_time: time });
    }

    fn push_tool_delta(&mut self, time: f64, index: f64, chunk: &Value) -> Result<(), String> {
        let field = |key: &str| chunk.get(key);
        let Some(id) = field("id").and_then(Value::as_str) else { return Err("tool-call-delta id must be a string".into()) };
        let name = field("name");
        if name.is_some_and(|name| !name.is_string()) {
            return Err("tool-call-delta name must be a string".into());
        }
        let Some(delta) = field("argumentsDelta").filter(|delta| delta.is_string()) else {
            return Err("tool-call-delta argumentsDelta must be a string".into());
        };
        if id.is_empty() || name.and_then(Value::as_str) == Some("") {
            self.push_raw(time, chunk);
            return Ok(());
        }
        let gap = self
            .records
            .last()
            .filter(|previous| previous.kind() == "tool-call-chunks")
            .and_then(|previous| safe_gap(previous.last_time, time));
        if let (Some(previous), Some(gap)) = (self.records.last_mut(), gap) {
            let same = previous.record.get("index").and_then(Value::as_f64) == Some(index)
                && previous.record.get("id").and_then(Value::as_str) == Some(id)
                && previous.record.get("name") == name;
            if same {
                previous.extend(gap, "args", delta.clone(), time);
                return Ok(());
            }
        }
        let mut record = Map::new();
        record.insert("type".into(), Value::from("tool-call-chunks"));
        record.insert("time0".into(), number(time));
        record.insert("index".into(), number(index));
        record.insert("dt".into(), Value::Array(Vec::new()));
        record.insert("id".into(), Value::from(id));
        if let Some(name) = name {
            record.insert("name".into(), name.clone());
        }
        record.insert("args".into(), Value::Array(vec![delta.clone()]));
        self.records.push(Pending { record, last_time: time });
        Ok(())
    }

    /// The compact attempt stream.
    /// @returns the durable records.
    pub fn snapshot(&self) -> Vec<Value> {
        self.records.iter().map(|pending| Value::Object(pending.record.clone())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn packs_adjacent_deltas_and_keeps_raw_chunks() {
        let mut accumulator = AssistantStreamAccumulator::new();
        let chunks = [
            (1, json!({"type":"text-delta","index":0,"text":"a"})),
            (4, json!({"type":"text-delta","index":0,"text":"b"})),
            (5, json!({"type":"tool-call-delta","index":1,"id":"c","name":"n","argumentsDelta":"{"})),
            (6, json!({"type":"tool-call-delta","index":1,"id":"c","name":"n","argumentsDelta":"}"})),
            (7, json!({"type":"finish","reason":"stop"})),
        ];
        for (time, chunk) in &chunks {
            accumulator.push(Some(&Value::from(*time)), Some(chunk)).unwrap();
        }
        assert_eq!(
            accumulator.snapshot(),
            [
                json!({"type":"text-chunks","time0":1,"index":0,"dt":[3],"texts":["a","b"]}),
                json!({"type":"tool-call-chunks","time0":5,"index":1,"dt":[1],"id":"c","name":"n","args":["{","}"]}),
                json!({"type":"chunk","time":7,"chunk":{"type":"finish","reason":"stop"}}),
            ]
        );
        assert!(accumulator.push(Some(&Value::from(8)), Some(&json!({"type":"text-delta","index":-1,"text":""}))).is_err());
    }
}
