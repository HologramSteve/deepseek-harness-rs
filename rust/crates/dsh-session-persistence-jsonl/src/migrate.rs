//! In-memory V0 → V1 → V2 → V3 → V4 migration on open.
//!
//! Port of `decodeStreamingMigration` and `MigratingJsonlRows` in
//! `packages/session/session-persistence-jsonl/src/generation.ts` with the chained migration
//! stream of `packages/session/session-format/src/chain.ts`: the rows are decoded by the released
//! V0, V1, V2, or V3 decoder, a V0 artifact passes through the V0 → V1 stage, a V0 or V1
//! artifact passes through the V1 → V2 stage, a V1 or V2 artifact
//! artifact passes through the V2 → V3 stage, every artifact passes through
//! the V3 → V4 stage, and the transformed artifact is validated by the native V4 scanner and
//! relationships, which cover `restoreReleasedV4Artifact`. Nothing is published; the source
//! generation stays unchanged.

use crate::{read_plain, zstd_frames, ReadError, Recovery, SessionLog};
use dsh_session_format_v0_to_v1::codec::{decode_legacy_header, Item, LegacyDecoder};
use dsh_session_format_v0_to_v1::migration::V0ToV1Stage;
use dsh_session_format_v0_to_v1::validation::assert_released_header;
use dsh_session_format_v1_to_v2::V1ToV2Stage;
use dsh_session_format_v2_to_v3::migration::{migrate_header, V2ToV3Stage};
use dsh_session_format_v2_to_v3::restore::restore_released_v3_artifact;
use dsh_session_format_v2_to_v3::{decode_v2_header, decode_v3_header, Recovery as V3Recovery, ReleasedDecoder, ReleasedHeader};
use dsh_session_format_v3_to_v4::facts::ChildSource;
use dsh_session_format_v3_to_v4::migration::{V3ToV4Stage, RELEASED_V3_EVENT_TYPES};
use dsh_session_format_v3_to_v4::SessionFormatError;
use serde_json::Value;

const V0_TO_V1: &str = "@deepseek-ai/dsh-session-format-v0-to-v1";
const V1_TO_V2: &str = "@deepseek-ai/dsh-session-format-v1-to-v2";
const V2_TO_V3: &str = "@deepseek-ai/dsh-session-format-v2-to-v3";
const V3_TO_V4: &str = "@deepseek-ai/dsh-session-format-v3-to-v4";

fn format_error(error: SessionFormatError) -> ReadError {
    if error.unsupported {
        ReadError::Unsupported(error.message)
    } else {
        ReadError::Corrupt(format!("SessionFormatError: {}", error.message))
    }
}

/// `throwUnsupportedRefusal`: a stage failure refuses the migration.
fn refusal(name: &str, from_version: u32, error: SessionFormatError) -> SessionFormatError {
    if error.unsupported {
        return error;
    }
    SessionFormatError::unsupported(format!("{name} refuses this format v{from_version} Session: {}", error.message))
}

/// `storedVersion` of the header line.
fn stored_version(header: &Value) -> Result<f64, ReadError> {
    let Some(header) = header.as_object() else {
        return Err(ReadError::Corrupt("corrupt session log: first line is not a JSON object".into()));
    };
    match header.get("version").and_then(Value::as_f64) {
        Some(version) if version.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&version) && !version.is_sign_negative() => {
            Ok(version)
        }
        _ => Err(ReadError::Corrupt("corrupt session log: header version is not a non-negative safe integer".into())),
    }
}

/// Row parsing with the migration's recovery: after the first unparsable row, a parsed `turn/end`
/// row fails the read and every other row is skipped without admission.
struct MigratingRows {
    decoder: Decoder,
    v2_stage: Option<V2ToV3Stage>,
    sink: Sink,
    row_index: usize,
    issue: Option<String>,
}

/// Where the V3 events go.
enum Sink {
    /// Through the V3 → V4 stage into newline-terminated JSONL rows.
    V4 { stage: Box<V3ToV4Stage>, rows: Vec<u8> },
    /// Kept as logical V3 events for the historical V3 restore.
    V3(Vec<Value>),
}

/// A complete historical artifact migrated to V3 and restored by the historical V3 catalog.
#[derive(Debug)]
pub struct HistoricalArtifact {
    /// The logical V3 header fields.
    pub header: serde_json::Map<String, Value>,
    /// The inherited event count.
    pub inherited_event_count: u64,
    /// The dense logical V3 events.
    pub events: Vec<Value>,
}

impl MigratingRows {
    /// @param decoder - the source decoder, with the V1 → V2 stage for a V1 source.
    /// @param source - the V2 or V3 header the released stages start from.
    /// @param header - the V3 header: `source` itself, or its V2 → V3 migration.
    /// @param target - the format the rows migrate to: 3 or 4.
    fn new(decoder: Decoder, source: &ReleasedHeader, header: &ReleasedHeader, target: u32) -> Self {
        let v2 = source.fields.get("version").and_then(Value::as_u64) == Some(2);
        let sink =
            if target == 3 { Sink::V3(Vec::new()) } else { Sink::V4 { stage: Box::new(V3ToV4Stage::new(header)), rows: Vec::new() } };
        Self { decoder, v2_stage: v2.then(|| V2ToV3Stage::new(source)), sink, row_index: 0, issue: None }
    }

    /// Consume every newline-terminated row of `text`.
    /// @returns the length of the trailing record fragment.
    fn write(&mut self, text: &[u8]) -> Result<usize, ReadError> {
        let mut start = 0;
        for newline in memchr::memchr_iter(b'\n', text) {
            self.consume(&text[start..newline])?;
            start = newline + 1;
        }
        Ok(text.len() - start)
    }

    fn consume(&mut self, line: &[u8]) -> Result<(), ReadError> {
        self.row_index += 1;
        let parsed = match std::str::from_utf8(line) {
            Ok(text) => serde_json::from_str(text),
            Err(_) => serde_json::from_str(&String::from_utf8_lossy(line)),
        };
        let row: Value = match parsed {
            Ok(row) => row,
            Err(_) => {
                self.issue.get_or_insert_with(|| format!("corrupt session log: row {} is not valid JSON", self.row_index));
                return Ok(());
            }
        };
        if let Some(issue) = &self.issue {
            if row.get("type").and_then(Value::as_str) == Some("turn/end") {
                return Err(ReadError::Corrupt(issue.clone()));
            }
            return Ok(());
        }
        let (v2_stage, sink) = (&mut self.v2_stage, &mut self.sink);
        match &mut self.decoder {
            Decoder::Released(decoder) => decoder.decode_row(row, &mut |event| downstream(v2_stage, sink, event)),
            Decoder::Legacy { decoder, v0_stage, v1_stage, .. } => {
                let mut row = row;
                dsh_session_format::value::normalize(&mut row);
                let mut to_v2 = |item: Item| {
                    v1_stage.transform(item, &mut |event| downstream(v2_stage, sink, event)).map_err(|error| refusal(V1_TO_V2, 1, error))
                };
                match v0_stage {
                    Some(v0_stage) => decoder
                        .decode_row(row, &mut |item| v0_stage.transform(item, &mut to_v2).map_err(|error| refusal(V0_TO_V1, 0, error))),
                    None => decoder.decode_row(row, &mut to_v2),
                }
            }
        }
        .map_err(format_error)
    }

    /// Finish the decoder and the stages up to V3.
    /// @returns the V3 inherited event count.
    fn finish_v3(&mut self) -> Result<u64, ReadError> {
        let (v2_stage, sink) = (&mut self.v2_stage, &mut self.sink);
        let mut cut = 0;
        match &mut self.decoder {
            Decoder::Released(decoder) => {
                cut = decoder.finish().map_err(format_error)?;
            }
            Decoder::Legacy { decoder, v0_stage, v1_stage, inherited_event_count } => {
                decoder.finish(*inherited_event_count).map_err(format_error)?;
                if let Some(v0_stage) = v0_stage {
                    if v0_stage.header_inherited_event_count() != *inherited_event_count {
                        return Err(ReadError::Corrupt(format!("SessionFormatError: {V0_TO_V1} changed its predeclared inherited cut")));
                    }
                }
                v1_stage
                    .finish(&mut |event| downstream(v2_stage, sink, event))
                    .map_err(|error| format_error(refusal(V1_TO_V2, 1, error)))?;
            }
        }
        if let Some(v2_stage) = &self.v2_stage {
            cut = v2_stage.finish().map_err(|error| format_error(refusal(V2_TO_V3, 2, error)))?;
            if v2_stage.header_inherited_event_count().is_some_and(|predeclared| predeclared != cut) {
                return Err(ReadError::Corrupt(format!("SessionFormatError: {V2_TO_V3} changed its predeclared inherited cut")));
            }
        }
        Ok(cut)
    }

    /// Finish a V4-target migration.
    /// @param header - the V3 header.
    /// @param children - the evidence of the Session's child artifacts.
    /// @returns the transformed log text.
    fn finish(mut self, header: &ReleasedHeader, children: &[ChildSource]) -> Result<Vec<u8>, ReadError> {
        self.finish_v3()?;
        let Sink::V4 { stage, rows } = &mut self.sink else {
            return Err(ReadError::Corrupt("SessionFormatError: a V3-target migration has no V4 log".into()));
        };
        let mut written = Ok(());
        let cut = stage
            .finish(children, &mut |event| {
                if written.is_ok() {
                    written = write_row(rows, &event);
                }
            })
            .map_err(|error| format_error(refusal(V3_TO_V4, 3, error)))?;
        written.map_err(format_error)?;
        if !header.is_seeded && cut != 0 {
            return Err(ReadError::Corrupt(format!("SessionFormatError: {V3_TO_V4} changed its predeclared inherited cut")));
        }
        let mut physical = serde_json::Map::new();
        physical.insert("type".into(), Value::from("session"));
        for (key, field) in &header.fields {
            physical.insert(key.clone(), if key == "version" { Value::from(4) } else { field.clone() });
        }
        let mut text = Vec::with_capacity(rows.len() + 256);
        write_row(&mut text, &Value::Object(physical)).map_err(format_error)?;
        text.append(rows);
        Ok(text)
    }
}

/// The source row decoder.
enum Decoder {
    /// The released V2 or V3 decoder.
    Released(ReleasedDecoder),
    /// The released V0 or V1 decoder with the stages it feeds: the V0 → V1 stage for a V0
    /// source, then the V1 → V2 stage.
    Legacy { decoder: LegacyDecoder, v0_stage: Option<Box<V0ToV1Stage>>, v1_stage: Box<V1ToV2Stage>, inherited_event_count: u64 },
}

/// Pass one V2 or V3 event through the released stages after the decoder.
fn downstream(v2_stage: &mut Option<V2ToV3Stage>, sink: &mut Sink, event: Value) -> Result<(), SessionFormatError> {
    let mut to_target = |event: Value| match sink {
        Sink::V3(events) => {
            events.push(event);
            Ok(())
        }
        Sink::V4 { stage, rows } => {
            let mut written = Ok(());
            stage
                .transform_event(event, &mut |target| {
                    if written.is_ok() {
                        written = write_row(rows, &target);
                    }
                })
                .map_err(|error| refusal(V3_TO_V4, 3, error))?;
            written
        }
    };
    match v2_stage {
        Some(v2_stage) => v2_stage.transform_event(event, &mut to_target).map_err(|error| refusal(V2_TO_V3, 2, error)),
        None => to_target(event),
    }
}

/// Append `value` to `text` as one JSONL row.
fn write_row(text: &mut Vec<u8>, value: &Value) -> Result<(), SessionFormatError> {
    serde_json::to_writer(&mut *text, value)
        .map_err(|error| SessionFormatError::invalid(format!("transformed event does not serialize: {error}")))?;
    text.push(b'\n');
    Ok(())
}

/// Decode the header line of a `source_version` artifact.
/// @returns the V3 header and the rows consumer.
fn start(header_line: &[u8], source_version: u32, target: u32) -> Result<(ReleasedHeader, MigratingRows), ReadError> {
    let text = String::from_utf8_lossy(header_line);
    let value: Value =
        serde_json::from_str(&text).map_err(|_| ReadError::Corrupt("corrupt session log: header line is not valid JSON".into()))?;
    let version = stored_version(&value)?;
    if version != f64::from(source_version) {
        return Err(ReadError::Corrupt(format!(
            "resolved JSONL source filename identifies v{source_version}, but its header identifies v{version}"
        )));
    }
    if source_version <= 1 {
        let decoded = decode_legacy_header(&value, source_version).map_err(format_error)?;
        let (legacy, v0_stage) = if source_version == 0 {
            let v1 = dsh_session_format_v0_to_v1::migration::migrate_header(&decoded);
            assert_released_header(&v1.fields, 1)
                .map_err(|error| ReadError::Unsupported(format!("{V0_TO_V1} refuses this format v0 Session header: {}", error.message)))?;
            (v1, Some(Box::new(V0ToV1Stage::new(&decoded))))
        } else {
            (decoded, None)
        };
        let source = ReleasedHeader { fields: dsh_session_format_v1_to_v2::migrate_header(&legacy), is_seeded: legacy.is_seeded };
        let header = migrate_header(&source);
        let v1_stage = Box::new(V1ToV2Stage::new(&legacy, legacy.inherited_event_count, v0_stage.is_none()));
        let inherited_event_count = legacy.inherited_event_count;
        let decoder = Decoder::Legacy { decoder: LegacyDecoder::new(true), v0_stage, v1_stage, inherited_event_count };
        let rows = MigratingRows::new(decoder, &source, &header, target);
        return Ok((header, rows));
    }
    if source_version == 2 {
        let source = decode_v2_header(&value).map_err(format_error)?;
        let header = migrate_header(&source);
        let rows = MigratingRows::new(Decoder::Released(ReleasedDecoder::new(&source, V3Recovery::Recoverable)), &source, &header, target);
        return Ok((header, rows));
    }
    let header = decode_v3_header(&value).map_err(format_error)?;
    let rows = MigratingRows::new(Decoder::Released(ReleasedDecoder::new(&header, V3Recovery::Recoverable)), &header, &header, target);
    Ok((header, rows))
}

/// Decode the header and every committed row of a `source_version` artifact into `target`.
fn decode_rows(bytes: &[u8], zstd: bool, source_version: u32, target: u32) -> Result<(ReleasedHeader, MigratingRows), ReadError> {
    if !zstd {
        let header_end = memchr::memchr(b'\n', bytes).ok_or_else(|| ReadError::Corrupt("empty or header-less session log".into()))?;
        let (header, mut rows) = start(&bytes[..header_end], source_version, target)?;
        rows.write(&bytes[header_end + 1..])?;
        return Ok((header, rows));
    }
    let scan = zstd_frames::scan_zstd_frames(bytes)?;
    let Some(first) = scan.frames.first() else {
        return Err(ReadError::Corrupt("empty or header-less Zstandard session log".into()));
    };
    let header_plain = zstd_frames::decode_frame(&bytes[first.start..first.end])?;
    if header_plain.is_empty() || memchr::memchr(b'\n', &header_plain) != Some(header_plain.len() - 1) {
        return Err(ReadError::Corrupt("corrupt Zstandard session log: first frame is not exactly one header line".into()));
    }
    let (header, mut rows) = start(&header_plain[..header_plain.len() - 1], source_version, target)?;
    let body_end = scan.frames.last().map_or(first.end, |frame| frame.end);
    let mut plain = Vec::new();
    if body_end > first.end {
        zstd_frames::decode_frames_into(&bytes[first.end..body_end], 0, &mut plain)?;
    }
    if rows.write(&plain)? != 0 {
        return Err(ReadError::Corrupt("corrupt Zstandard session log: complete frame contains a torn JSONL record".into()));
    }
    if let Some(torn_start) = scan.torn_start {
        rows.write(&zstd_frames::decode_torn_prefix(&bytes[torn_start..]))?;
    }
    Ok((header, rows))
}

/// Migrate a V0, V1, V2, or V3 artifact to the logical V4 log it restores to.
/// @param bytes - the artifact.
/// @param zstd - whether the artifact is Zstandard-framed.
/// @param source_version - the format version its filename names: 0, 1, 2, or 3.
/// @param children - the evidence of every child artifact whose header names this Session; the
///   V3 → V4 stage adds a catalog entry for each child the parent's catalog lacks.
/// @returns the transformed log, validated as V4.
pub fn read_migrating(bytes: &[u8], zstd: bool, source_version: u32, children: &[ChildSource]) -> Result<SessionLog, ReadError> {
    let (header, rows) = decode_rows(bytes, zstd, source_version, 4)?;
    let text = rows.finish(&header, children)?;
    read_plain(text, Recovery::Strict).map_err(|error| match error {
        ReadError::Corrupt(detail) | ReadError::Unsupported(detail) => {
            ReadError::Unsupported(format!("Session migration from v{source_version} to v4 refuses the transformed artifact: {detail}"))
        }
        other => other,
    })
}

/// Read a V0, V1, V2, or V3 artifact the way the historical V3 catalog restores it: migrate it
/// to V3 in memory, then run `restoreReleasedV3Artifact` with the released V3 vocabulary.
/// @param bytes - the artifact.
/// @param zstd - whether the artifact is Zstandard-framed.
/// @param source_version - the format version its filename names: 0, 1, 2, or 3.
/// @returns the restored V3 artifact.
pub fn read_historical_v3(bytes: &[u8], zstd: bool, source_version: u32) -> Result<HistoricalArtifact, ReadError> {
    let (header, mut rows) = decode_rows(bytes, zstd, source_version, 3)?;
    let inherited_event_count = rows.finish_v3()?;
    let Sink::V3(events) = std::mem::replace(&mut rows.sink, Sink::V3(Vec::new())) else {
        return Err(ReadError::Corrupt("SessionFormatError: a V4-target migration has no V3 events".into()));
    };
    restore_released_v3_artifact(&header.fields, inherited_event_count, &events, &RELEASED_V3_EVENT_TYPES).map_err(format_error)?;
    Ok(HistoricalArtifact { header: header.fields, inherited_event_count, events })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = r#"{"type":"session","version":3,"id":"s","createdAt":1,"cwd":"/w","isSeeded":false,"delegationDepth":0}"#;

    fn plain(rows: &[&str]) -> Vec<u8> {
        let mut text = format!("{HEADER}\n");
        for row in rows {
            text.push_str(row);
            text.push('\n');
        }
        text.into_bytes()
    }

    const TURN: [&str; 2] = [
        r#"{"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}"#,
        r#"{"type":"turn/end","seq":1,"time":2,"data":{"turn":1,"reason":{"kind":"done"}}}"#,
    ];

    fn read_v3_bytes(bytes: &[u8], zstd: bool) -> Result<SessionLog, ReadError> {
        read_migrating(bytes, zstd, 3, &[])
    }

    #[test]
    fn migrates_a_plain_v2_log_with_system_heads() {
        let header = HEADER.replace(r#""version":3"#, r#""version":2"#);
        let rows = [
            r#"{"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}"#,
            r#"{"type":"step/start","seq":1,"time":2,"data":{"turn":1,"step":1}}"#,
            r#"{"type":"request/header","seq":2,"time":3,"data":{"header":{"config":{"provider":"p","model":"m"},"system":"s"},"reason":"initial"}}"#,
            r#"{"type":"step/end","seq":3,"time":4,"data":{"turn":1,"step":1}}"#,
            r#"{"type":"turn/end","seq":4,"time":5,"data":{"turn":1,"reason":{"kind":"done"}}}"#,
        ];
        let text = format!("{header}\n{}\n", rows.join("\n"));
        let log = read_migrating(text.as_bytes(), false, 2, &[]).unwrap();
        assert_eq!(log.header().version, 4);
        assert_eq!(log.len(), 7);
        let misnamed = read_migrating(text.as_bytes(), false, 3, &[]).unwrap_err();
        assert!(misnamed.to_string().contains("filename identifies v3, but its header identifies v2"), "{misnamed}");
    }

    #[test]
    fn a_missing_child_gains_a_catalog_entry_and_a_conflicting_one_refuses() {
        let child = |mode: &str| ChildSource {
            child_id: "c".into(),
            child_created_at: 5,
            descriptor_count: 1,
            descriptor: serde_json::json!({"version": 3, "mode": mode, "provider": "spawn"}),
            source_path: Some("/c".into()),
        };
        let log = read_migrating(&plain(&TURN), false, 3, &[child("one-shot")]).unwrap();
        assert_eq!(log.len(), 3);
        let last = log.events().last().unwrap();
        assert_eq!(last.event_type, "subagent/catalog");
        assert!(last.data.unwrap().contains(r#""mode":"one-shot""#), "{:?}", last.data);
        let catalog = r#"{"type":"subagent/catalog","seq":2,"time":3,"data":{"version":0,"childId":"c","childCreatedAt":5,"mode":"continuable","label":"l"}}"#;
        let error = read_migrating(&plain(&[TURN[0], TURN[1], catalog]), false, 3, &[child("one-shot")]).unwrap_err();
        assert!(error.to_string().contains("conflicts with its parent catalog"), "{error}");
    }

    #[test]
    fn restores_a_historical_v3_artifact_without_migrating_it_to_v4() {
        let artifact = read_historical_v3(&plain(&TURN), false, 3).unwrap();
        assert_eq!(artifact.header.get("version"), Some(&Value::from(3)));
        assert_eq!((artifact.inherited_event_count, artifact.events.len()), (0, 2));
    }

    #[test]
    fn migrates_a_plain_v3_log_in_memory() {
        let log = read_v3_bytes(&plain(&TURN), false).unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log.header().version, 4);
    }

    #[test]
    fn migrates_zstd_frames_and_their_torn_tail() {
        let mut bytes = zstd::stream::encode_all(format!("{HEADER}\n").as_bytes(), 3).unwrap();
        bytes.extend(zstd::stream::encode_all(format!("{}\n", TURN[0]).as_bytes(), 3).unwrap());
        let torn = zstd::stream::encode_all(format!("{}\n", TURN[1]).as_bytes(), 3).unwrap();
        bytes.extend(&torn[..torn.len() - 2]);
        let log = read_v3_bytes(&bytes, true).unwrap();
        assert!(!log.is_empty());
    }

    #[test]
    fn a_turn_end_after_an_unparsable_row_fails() {
        assert!(matches!(read_v3_bytes(&plain(&["{not json", TURN[1]]), false), Err(ReadError::Corrupt(_))));
        assert_eq!(read_v3_bytes(&plain(&["{not json", TURN[0]]), false).unwrap().len(), 0);
    }

    #[test]
    fn stage_failures_refuse_the_migration() {
        let unknown = r#"{"type":"vendor/thing","seq":0,"time":1,"data":{}}"#;
        assert!(matches!(read_v3_bytes(&plain(&[unknown]), false), Err(ReadError::Unsupported(_))));
    }
}
