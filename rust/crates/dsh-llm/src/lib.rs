//! Compact Assistant stream records and first-token timing.
//!
//! Port of the read-side helpers of `packages/llm/llm/src/assistant-stream.ts`. A durable
//! Assistant settlement stores its stream as packed delta runs (`text-chunks`,
//! `reasoning-chunks`, `tool-call-chunks`) plus raw `chunk` records; run member times are
//! `time0` plus the cumulative `dt` gaps.
//!
//! [`assistant_stream_first_token_time`] reads the stream straight from its JSON text and
//! decodes records and run members lazily, stopping at the first token.

pub mod accumulator;

use serde::Deserialize;
use sonic_rs::{to_array_iter, LazyValue};
use std::borrow::Cow;

/// One raw stream chunk; only the fields first-token timing reads are decoded.
#[derive(Debug, Deserialize)]
struct StreamChunk<'a> {
    #[serde(rename = "type", borrow)]
    chunk_type: Cow<'a, str>,
    #[serde(borrow, default)]
    text: Option<Cow<'a, str>>,
    #[serde(rename = "argumentsDelta", borrow, default)]
    arguments_delta: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    name: Option<Cow<'a, str>>,
}

/// One compact record with every variant's fields optional. Run members (`dt`, `texts`,
/// `args`) stay raw so that only the members before the first token are decoded.
#[derive(Debug, Deserialize)]
struct StreamRecord<'a> {
    #[serde(rename = "type", borrow)]
    record_type: Cow<'a, str>,
    #[serde(default)]
    time: Option<f64>,
    #[serde(default)]
    time0: Option<f64>,
    #[serde(borrow, default)]
    dt: Option<LazyValue<'a>>,
    #[serde(borrow, default)]
    texts: Option<LazyValue<'a>>,
    #[serde(borrow, default)]
    args: Option<LazyValue<'a>>,
    #[serde(borrow, default)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    chunk: Option<StreamChunk<'a>>,
}

/// Whether a raw chunk carries a token, per `isTokenDelta`.
fn is_token_delta(chunk: &StreamChunk<'_>) -> bool {
    match chunk.chunk_type.as_ref() {
        "text-delta" | "reasoning-delta" => chunk.text.as_deref() != Some(""),
        "tool-call-delta" => chunk.arguments_delta.as_deref() != Some("") || chunk.name.is_some(),
        _ => false,
    }
}

/// Index of the first non-empty string member, decoding members only up to it.
fn first_non_empty(members: &LazyValue<'_>) -> sonic_rs::Result<Option<usize>> {
    for (index, member) in to_array_iter(members.as_raw_str()).enumerate() {
        let text: Cow<'_, str> = sonic_rs::from_str(member?.as_raw_str())?;
        if !text.is_empty() {
            return Ok(Some(index));
        }
    }
    Ok(None)
}

/// Time of run member `index`: `time0` plus the first `index` gaps; a missing gap yields NaN,
/// as `undefined` arithmetic does.
fn member_time(time0: f64, dt: Option<&LazyValue<'_>>, index: usize) -> sonic_rs::Result<f64> {
    let mut time = time0;
    let mut gaps = dt.map(|dt| to_array_iter(dt.as_raw_str()));
    for _ in 0..index {
        let gap = match gaps.as_mut().and_then(Iterator::next) {
            Some(gap) => sonic_rs::from_str::<f64>(gap?.as_raw_str())?,
            None => f64::NAN,
        };
        time += gap;
    }
    Ok(time)
}

fn invalid(message: String) -> sonic_rs::Error {
    <sonic_rs::Error as serde::de::Error>::custom(message)
}

/// First-token time of one record, per `runFirstTokenTime` and `isTokenDelta`.
fn record_first_token_time(record: &StreamRecord<'_>) -> sonic_rs::Result<Option<f64>> {
    let missing = |field: &'static str| invalid(format!("{} record lacks {field}", record.record_type));
    let run = |time0: Option<f64>, members: Option<&LazyValue<'_>>, field: &'static str| {
        let time0 = time0.ok_or_else(|| missing("time0"))?;
        match first_non_empty(members.ok_or_else(|| missing(field))?)? {
            Some(index) => member_time(time0, record.dt.as_ref(), index).map(Some),
            None => Ok(None),
        }
    };
    match record.record_type.as_ref() {
        "chunk" => {
            let chunk = record.chunk.as_ref().ok_or_else(|| missing("chunk"))?;
            let time = record.time.ok_or_else(|| missing("time"))?;
            Ok(is_token_delta(chunk).then_some(time))
        }
        "tool-call-chunks" if record.name.is_some() => record.time0.map(Some).ok_or_else(|| missing("time0")),
        "tool-call-chunks" => run(record.time0, record.args.as_ref(), "args"),
        "text-chunks" | "reasoning-chunks" => run(record.time0, record.texts.as_ref(), "texts"),
        other => Err(invalid(format!("unknown Assistant stream record type {other}"))),
    }
}

/// Time of the first token in one compact stream, per `assistantStreamFirstTokenTime`.
/// Records and run members after the first token are not decoded; the caller supplies stream
/// text that was already validated as JSON, such as a field of an admitted Session row.
/// @param stream_json - the stream's JSON array text.
/// @returns the first token's time, `None` when the stream carries no token, or the decoding error.
pub fn assistant_stream_first_token_time(stream_json: &str) -> Result<Option<f64>, sonic_rs::Error> {
    for record in to_array_iter(stream_json) {
        let record = record?;
        let record: StreamRecord<'_> = sonic_rs::from_str(record.as_raw_str())?;
        if let Some(time) = record_first_token_time(&record)? {
            return Ok(Some(time));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(json: &str) -> Option<f64> {
        assistant_stream_first_token_time(json).unwrap()
    }

    #[test]
    fn skips_non_token_chunks_and_empty_members() {
        assert_eq!(
            first(
                r#"[{"type":"chunk","time":1,"chunk":{"type":"block-start","index":0,"blockType":"text"}},
                     {"type":"text-chunks","time0":10,"index":0,"dt":[2,3],"texts":["","","x"]}]"#
            ),
            Some(15.0)
        );
    }

    #[test]
    fn named_tool_call_runs_start_at_time0() {
        assert_eq!(first(r#"[{"type":"tool-call-chunks","time0":7,"index":0,"dt":[1],"id":"c","name":"f","args":["",""]}]"#), Some(7.0));
        assert_eq!(first(r#"[{"type":"tool-call-chunks","time0":7,"index":0,"dt":[1],"id":"c","args":["","{"]}]"#), Some(8.0));
    }

    #[test]
    fn raw_delta_chunks_count_when_non_empty() {
        assert_eq!(first(r#"[{"type":"chunk","time":4,"chunk":{"type":"text-delta","index":0,"text":""}}]"#), None);
        assert_eq!(first(r#"[{"type":"chunk","time":4,"chunk":{"type":"reasoning-delta","index":0,"text":"a"}}]"#), Some(4.0));
        assert_eq!(first("[]"), None);
    }

    #[test]
    fn field_order_does_not_matter_and_later_records_are_skipped() {
        assert_eq!(
            first(r#"[{"texts":["a"],"dt":[],"time0":3,"index":0,"type":"reasoning-chunks"},{"type":"bogus-but-skipped"}]"#),
            Some(3.0)
        );
    }

    #[test]
    fn malformed_records_before_the_first_token_fail() {
        assert!(assistant_stream_first_token_time(r#"[{"type":"text-chunks","dt":[],"texts":["a"]}]"#).is_err());
        assert!(assistant_stream_first_token_time(r#"[{"type":"other"}]"#).is_err());
        assert!(assistant_stream_first_token_time("{}").is_err());
    }
}
