//! Read path of the JSONL Session persistence backend.
//!
//! Port of the cold-open read of `@deepseek-ai/dsh-session-persistence-jsonl`: locate the
//! Session's newest canonical generation under the root, decode its Zstandard frames (or plain
//! JSONL), validate the header, and scan committed event rows into a [`SessionLog`].
//!
//! Recovery matches the TypeScript reader. Every row inside a complete frame must decode; a torn
//! final frame contributes its complete leading records and the byte offset the write path
//! truncates to. In a plaintext artifact the first undecodable row stops the committed prefix,
//! and a later decodable `turn/end` row turns that recoverable tail into a read failure.
//!
//! A format v0, v1, v2, or v3 generation is migrated to v4 in memory ([`migrate`]). Its parent
//! catalog is completed from the stored child artifacts that name it: each child is restored by
//! its own format's catalog, and a child that cannot be restored keeps an unavailable catalog
//! entry and a warning on stderr.

pub mod header;
pub mod layout;
pub mod migrate;
pub mod zstd_frames;

use dsh_session::{SessionEvent, SessionHeader, KNOWN_SESSION_EVENT_TYPES, SESSION_FORMAT_VERSION};
use dsh_session_format_v3_to_v4::facts::{historical_child_catalog_source, ChildSource};
use dsh_session_format_v3_to_v4::json::Js;
use dsh_session_format_v3_to_v4::{assert_v4_row_admission, decode_seq_ranges, RowFields};
use layout::{encode_segment, parse_generation_log_filename, JsonlCompression};
use std::borrow::Cow;
use std::fmt;
use std::path::{Path, PathBuf};

/// Failure to read a Session artifact.
#[derive(Debug)]
pub enum ReadError {
    /// The artifact violates the format.
    Corrupt(String),
    /// The artifact uses a format this build cannot read.
    Unsupported(String),
    /// No generation exists for the Session id.
    NotFound(String),
    /// Filesystem failure.
    Io(std::io::Error),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Corrupt(message) | Self::Unsupported(message) => f.write_str(message),
            Self::NotFound(id) => write!(f, "no JSONL session \"{id}\" exists"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ReadError {}

impl From<std::io::Error> for ReadError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Recovery policy for rows after the first invalid one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// Fail on the first invalid row.
    Strict,
    /// Keep the valid prefix unless a later `turn/end` row decodes.
    Recoverable,
}

#[derive(Debug, Clone)]
enum StoredType {
    Known(u8),
    Other(Box<str>),
}

#[derive(Debug, Clone)]
struct StoredEvent {
    event_type: StoredType,
    time: f64,
    ignorable: bool,
    data: Option<(u32, u32)>,
    surface_op: Option<(u32, u32)>,
    source_event_seqs: Option<(u32, u32)>,
    row: (u32, u32),
}

/// A validated Session log: the header plus its committed events, which borrow from one retained
/// plaintext buffer.
#[derive(Debug)]
pub struct SessionLog {
    header: SessionHeader,
    text: String,
    events: Vec<StoredEvent>,
    /// Byte length of the committed prefix, header included, in the decoded plaintext.
    pub committed_bytes: usize,
    /// Physical offset of a torn final Zstandard frame, which the write path truncates.
    pub torn_truncate_to: Option<usize>,
    /// Number of events recovered from the torn final frame.
    pub recovered_tail: usize,
}

impl SessionLog {
    /// The validated header.
    /// @returns the Session metadata.
    pub fn header(&self) -> &SessionHeader {
        &self.header
    }

    /// Number of committed events.
    /// @returns the next seq.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether the log has no events.
    /// @returns `true` for a header-only log.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Committed events in log order.
    /// @returns an iterator of borrowed events.
    pub fn events(&self) -> impl ExactSizeIterator<Item = SessionEvent<'_>> + '_ {
        self.events.iter().enumerate().map(|(seq, stored)| SessionEvent {
            event_type: match &stored.event_type {
                StoredType::Known(index) => Cow::Borrowed(KNOWN_SESSION_EVENT_TYPES[*index as usize]),
                StoredType::Other(name) => Cow::Borrowed(name.as_ref()),
            },
            seq: seq as u64,
            time: stored.time,
            data: stored.data.map(|(start, end)| &self.text[start as usize..end as usize]),
            ignorable: stored.ignorable,
            surface_op: stored.surface_op.map(|(start, end)| &self.text[start as usize..end as usize]),
            source_event_seqs: stored.source_event_seqs.map(|(start, end)| &self.text[start as usize..end as usize]),
            row: &self.text[stored.row.0 as usize..stored.row.1 as usize],
        })
    }
}

/// Scanner over committed event rows after the header.
struct RowScanner {
    recovery: Recovery,
    events: Vec<StoredEvent>,
    committed_bytes: usize,
    line_number: usize,
    issue: Option<String>,
}

fn known_index(event_type: &str) -> Option<u8> {
    KNOWN_SESSION_EVENT_TYPES.binary_search(&event_type).ok().map(|index| index as u8)
}

fn is_safe_time(time: f64) -> bool {
    time.fract() == 0.0 && time.abs() <= 9_007_199_254_740_991.0
}

impl RowScanner {
    fn new(recovery: Recovery, committed_bytes: usize, capacity: usize) -> Self {
        Self { recovery, events: Vec::with_capacity(capacity), committed_bytes, line_number: 0, issue: None }
    }

    /// Scan every newline-terminated row of `text`, which starts at byte `base` of the plaintext.
    fn scan(&mut self, text: &str, base: usize) -> Result<usize, ReadError> {
        let bytes = text.as_bytes();
        let mut line_start = 0usize;
        for newline in memchr::memchr_iter(b'\n', bytes) {
            self.consume(text, base, line_start, newline)?;
            line_start = newline + 1;
        }
        Ok(line_start)
    }

    /// Decode the row `text[start..end]`; `base` is the byte offset of `text` in the whole plaintext.
    fn consume(&mut self, text: &str, base: usize, start: usize, end: usize) -> Result<(), ReadError> {
        let end_byte = base + end + 1;
        self.line_number += 1;
        let line = &text[start..end];
        let row = match RowFields::parse(line) {
            Ok(row) => row,
            Err(_) => {
                let issue = format!("corrupt session log: unparsable committed event at line {}", self.line_number);
                if self.recovery == Recovery::Strict {
                    return Err(ReadError::Corrupt(issue));
                }
                self.issue.get_or_insert(issue);
                return Ok(());
            }
        };
        // Admission precedes recovery: a row that violates it fails the read even inside a recoverable tail.
        if let Some(row) = &row {
            assert_v4_row_admission(row).map_err(|error| match error.unsupported {
                true => ReadError::Unsupported(error.message),
                false => ReadError::Corrupt(format!("corrupt session log: {error}")),
            })?;
        }
        let is_turn_end = row.as_ref().is_some_and(|row| row.event_type.is_str("turn/end"));
        if let Some(issue) = &self.issue {
            if is_turn_end {
                return Err(ReadError::Corrupt(issue.clone()));
            }
            return Ok(());
        }
        let decoded = match row {
            Some(row) => decode_released_row(&row, self.events.len() as u64).map(|time| (row, time)),
            None => Err(format!("released v2 row {} must be an object", self.line_number - 1)),
        };
        let (row, time) = match decoded {
            Ok(decoded) => decoded,
            Err(detail) => return self.reject(detail, is_turn_end),
        };
        let ignorable = row.ignorable.is_present();
        let span = |raw: &str| {
            let offset = base + (raw.as_ptr() as usize - text.as_ptr() as usize);
            (offset as u32, (offset + raw.len()) as u32)
        };
        let data = row.data.0.map(span);
        let surface_op = row.surface_op.0.map(span);
        let source_event_seqs = row.source_event_seqs.0.map(span);
        let name = row.type_name().unwrap_or_default();
        let event_type = match known_index(&name) {
            Some(index) => StoredType::Known(index),
            None if ignorable => StoredType::Other(name.into()),
            None => {
                return Err(ReadError::Unsupported(format!(
                    "format v{SESSION_FORMAT_VERSION} contains unknown event type {:?} at seq {}",
                    name,
                    self.events.len()
                )))
            }
        };
        let row = ((base + start) as u32, (base + end) as u32);
        self.events.push(StoredEvent { event_type, time, ignorable, data, surface_op, source_event_seqs, row });
        self.committed_bytes = end_byte;
        Ok(())
    }

    /// Record an invalid row; a `turn/end` row or strict recovery fails the read.
    fn reject(&mut self, detail: String, is_turn_end: bool) -> Result<(), ReadError> {
        let issue = format!("corrupt session log: invalid committed event at line {}: {detail}", self.line_number);
        if self.recovery == Recovery::Strict || is_turn_end {
            return Err(ReadError::Corrupt(issue));
        }
        self.issue = Some(issue);
        Ok(())
    }
}

/// `decodeEvent` of the released V2 codec plus its decoder's density and end-seed checks.
/// @param row - the parsed row.
/// @param expected_seq - the number of events already admitted.
/// @returns the event time, or the diagnostic for a row the decoder refuses.
fn decode_released_row(row: &RowFields<'_>, expected_seq: u64) -> Result<f64, String> {
    let index = expected_seq;
    for (key, value) in [("type", row.event_type), ("seq", row.seq), ("time", row.time), ("data", row.data)] {
        if !value.is_present() {
            return Err(format!("released v2 row {index} lacks required field {key}"));
        }
    }
    if let Some(key) = &row.unexpected {
        return Err(format!("released v2 row {index} has unexpected field {key}"));
    }
    if row.type_name().is_none() {
        return Err(format!("released v2 row {index} type must be a string"));
    }
    let time = match row.time.js() {
        Js::Number(time) if is_safe_time(time) => time,
        _ => return Err(format!("released v2 row {index} time must be a safe integer")),
    };
    if row.ignorable.is_present() && row.ignorable.js() != Js::Bool(true) {
        return Err(format!("released v2 row {index} ignorable must be true when present"));
    }
    if row.source_event_seqs.is_present() {
        let seq = row.seq.as_count().ok_or_else(|| format!("released v2 row {index} seq must be a non-negative safe integer"))?;
        decode_seq_ranges(row.source_event_seqs, seq).map_err(|error| error.message)?;
    }
    if !row.seq.js().is_number(expected_seq as f64) {
        return Err(format!("event {expected_seq} is not dense"));
    }
    if row.event_type.is_str("session/end-seed") && !row.data.is_object() {
        return Err(format!("session/end-seed {expected_seq} data must be an object"));
    }
    Ok(time)
}

fn into_text(bytes: Vec<u8>) -> String {
    match String::from_utf8(bytes) {
        Ok(text) => text,
        // `Buffer#toString('utf8')` replaces invalid sequences; newline positions are unchanged.
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    }
}

fn split_header(plaintext: &[u8]) -> Result<usize, ReadError> {
    memchr::memchr(b'\n', plaintext).map(|index| index + 1).ok_or_else(|| ReadError::Corrupt("empty or header-less session log".into()))
}

/// Read a plaintext current-generation artifact.
/// @param bytes - the artifact.
/// @param recovery - row recovery policy.
/// @returns the validated log.
pub fn read_plain(bytes: Vec<u8>, recovery: Recovery) -> Result<SessionLog, ReadError> {
    let header_end = split_header(&bytes)?;
    let header = header::parse_header_record(&bytes[..header_end])?;
    let text = into_text(bytes);
    let mut scanner = RowScanner::new(recovery, header_end, text.len() / 256);
    scanner.scan(&text[header_end..], header_end)?;
    finish(header, text, scanner, None, 0)
}

/// Read a Zstandard current-generation artifact.
/// @param bytes - the artifact.
/// @param recovery - row recovery policy.
/// @returns the validated log, with torn-tail facts when the final frame is incomplete.
pub fn read_zstd(bytes: &[u8], recovery: Recovery) -> Result<SessionLog, ReadError> {
    let scan = zstd_frames::scan_zstd_frames(bytes)?;
    let Some(first) = scan.frames.first() else {
        return Err(ReadError::Corrupt("empty or header-less Zstandard session log".into()));
    };
    let header_plain = zstd_frames::decode_frame(&bytes[first.start..first.end])?;
    if header_plain.is_empty() || memchr::memchr(b'\n', &header_plain) != Some(header_plain.len() - 1) {
        return Err(ReadError::Corrupt("corrupt Zstandard session log: first frame is not exactly one header line".into()));
    }
    let header = header::parse_header_record(&header_plain)?;
    let body_end = scan.frames.last().map_or(first.end, |frame| frame.end);
    let hint: usize = scan.frames[1..].iter().map(|frame| zstd_frames::declared_content_size(&bytes[frame.start..frame.end])).sum();
    let mut plain = header_plain;
    let header_len = plain.len();
    if body_end > first.end {
        zstd_frames::decode_frames_into(&bytes[first.end..body_end], hint, &mut plain)?;
    }
    let complete_len = plain.len();
    if let Some(torn_start) = scan.torn_start {
        plain.extend(zstd_frames::decode_torn_prefix(&bytes[torn_start..]));
    }
    let text = into_text(plain);
    let mut scanner = RowScanner::new(recovery, header_len, text.len() / 256);
    let consumed = scanner.scan(&text[header_len..complete_len], header_len)?;
    if header_len + consumed != complete_len || scanner.committed_bytes != complete_len {
        return Err(ReadError::Corrupt("corrupt Zstandard session log: complete frame contains a torn JSONL record".into()));
    }
    let complete_events = scanner.events.len();
    if scan.torn_start.is_some() {
        scanner.scan(&text[complete_len..], complete_len)?;
    }
    let recovered = scanner.events.len() - complete_events;
    finish(header, text, scanner, scan.torn_start, recovered)
}

fn finish(
    header: SessionHeader,
    text: String,
    scanner: RowScanner,
    torn_truncate_to: Option<usize>,
    recovered_tail: usize,
) -> Result<SessionLog, ReadError> {
    if text.len() > u32::MAX as usize {
        return Err(ReadError::Unsupported("session log plaintext exceeds 4 GiB".into()));
    }
    let log =
        SessionLog { header, text, events: scanner.events, committed_bytes: scanner.committed_bytes, torn_truncate_to, recovered_tail };
    let events: Vec<SessionEvent<'_>> = log.events().collect();
    if let Err(error) = dsh_session_format_v3_to_v4::assert_released_v4_relationships(&log.header, &events) {
        return Err(ReadError::Corrupt(format!("stored log is corrupt: SessionFormatError: {error}")));
    }
    drop(events);
    Ok(log)
}

fn same_file(expected: Option<&Path>, actual: &Path) -> bool {
    let Some(expected) = expected else { return false };
    match (std::fs::canonicalize(expected), std::fs::canonicalize(actual)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Read-only JSONL backend rooted at one directory.
#[derive(Debug, Clone)]
pub struct JsonlReader {
    root: PathBuf,
    compression: JsonlCompression,
}

/// Why a child artifact contributes no catalog evidence.
enum ChildFailure {
    /// The child cannot be restored or interpreted; the parent keeps an unavailable fact.
    Unavailable(String),
    /// The child's restored header no longer names the parent the listing found.
    Changed,
}

/// The newest canonical generation of one Session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedGeneration {
    /// Artifact path.
    pub path: PathBuf,
    /// Format version.
    pub version: u64,
}

impl JsonlReader {
    /// Create a reader.
    /// @param root - backend root directory.
    /// @param compression - physical encoding the root uses.
    pub fn new(root: impl Into<PathBuf>, compression: JsonlCompression) -> Self {
        Self { root: root.into(), compression }
    }

    fn latest_generation(&self, dir: &Path, compression: JsonlCompression) -> Result<Option<ResolvedGeneration>, ReadError> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut latest: Option<ResolvedGeneration> = None;
        for entry in entries {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
            if let Some(version) = parse_generation_log_filename(&name, compression) {
                if latest.as_ref().is_none_or(|current| version > current.version) {
                    latest = Some(ResolvedGeneration { path: dir.join(name), version });
                }
            }
        }
        Ok(latest)
    }

    /// Find the unique newest generation for a Session id across project directories.
    /// @param id - Session id.
    /// @returns the generation, or `None` when no project directory holds the Session.
    pub fn find(&self, id: &str) -> Result<Option<ResolvedGeneration>, ReadError> {
        let segment = encode_segment(id).ok_or_else(|| ReadError::NotFound(id.into()))?;
        let projects = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut matches = Vec::new();
        for project in projects {
            let project = project?;
            if !project.file_type()?.is_dir() {
                continue;
            }
            let dir = project.path().join(&segment);
            if let Some(mismatch) = self.latest_generation(&dir, self.compression.opposite())? {
                return Err(ReadError::Unsupported(format!(
                    "{} uses the other JSONL compression than this root is configured for",
                    mismatch.path.display()
                )));
            }
            if let Some(found) = self.latest_generation(&dir, self.compression)? {
                matches.push(found);
            }
        }
        if matches.len() > 1 {
            return Err(ReadError::Corrupt(format!("duplicate JSONL session id \"{id}\" appears in multiple project directories")));
        }
        Ok(matches.pop())
    }

    /// Every stored generation whose header names `id` as the parent of a subagent child.
    /// @returns the newest generation of each child, sorted by path.
    fn child_artifacts(&self, id: &str) -> Result<Vec<ResolvedGeneration>, ReadError> {
        let projects = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut children = Vec::new();
        for project in projects {
            let project = project?;
            if !project.file_type()?.is_dir() {
                continue;
            }
            for session in std::fs::read_dir(project.path())? {
                let session = session?;
                if !session.file_type()?.is_dir() {
                    continue;
                }
                let Some(found) = self.latest_generation(&session.path(), self.compression)? else { continue };
                let Some(header) = self.header_value(&found.path) else { continue };
                let child = header.get("origin").and_then(serde_json::Value::as_str) == Some("subagent")
                    && header.get("parentSession").and_then(serde_json::Value::as_str) == Some(id);
                if child {
                    children.push(found);
                }
            }
        }
        children.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(children)
    }

    /// `prepareCatalogFacts`: the catalog evidence of each child artifact of `id`. A child that
    /// cannot be restored, or whose descriptor cannot be interpreted, contributes an unavailable
    /// fact and a warning; a child whose restored header no longer names this parent fails the
    /// read.
    /// @param id - the parent Session id.
    /// @returns the facts and the warnings to report.
    fn catalog_facts(&self, id: &str) -> Result<(Vec<ChildSource>, Vec<String>), ReadError> {
        let mut facts = Vec::new();
        let mut warnings = Vec::new();
        for child in self.child_artifacts(id)? {
            let path = child.path.display().to_string();
            let Some(listed) = self.header_value(&child.path) else { continue };
            let child_id = listed.get("id").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
            let child_created_at = listed.get("createdAt").and_then(serde_json::Value::as_u64).unwrap_or_default();
            let restored = self.restore_child(&child).and_then(|(header, descriptors)| {
                let names_parent = header.get("origin").and_then(serde_json::Value::as_str) == Some("subagent")
                    && header.get("parentSession").and_then(serde_json::Value::as_str) == Some(id)
                    && header.get("id").and_then(serde_json::Value::as_str) == Some(child_id.as_str());
                if !names_parent {
                    return Err(ChildFailure::Changed);
                }
                historical_child_catalog_source(&header, &descriptors, &path).map_err(|error| ChildFailure::Unavailable(error.to_string()))
            });
            match restored {
                Ok(source) => facts.push(source),
                Err(ChildFailure::Changed) => {
                    return Err(ReadError::Corrupt(format!("historical session generation changed during migration: \"{path}\"")));
                }
                Err(ChildFailure::Unavailable(error)) => {
                    warnings.push(format!("session \"{id}\" catalog retained a child with unknown descriptor (raw log: {path}): {error}"));
                    facts.push(ChildSource::unavailable(child_id, child_created_at, path));
                }
            }
        }
        Ok((facts, warnings))
    }

    /// Restore one child artifact the way its format's catalog does: V0–V3 through the historical
    /// V3 restore, V4 through the current reader.
    /// @returns the restored header fields and the payloads of the `subagent/descriptor` events
    ///   after the inherited cut.
    fn restore_child(
        &self,
        child: &ResolvedGeneration,
    ) -> Result<(serde_json::Map<String, serde_json::Value>, Vec<serde_json::Value>), ChildFailure> {
        let unavailable = |error: ReadError| ChildFailure::Unavailable(error.to_string());
        let bytes = std::fs::read(&child.path).map_err(|error| unavailable(error.into()))?;
        let zstd = self.compression == JsonlCompression::Zstd;
        if child.version <= 3 {
            let artifact = migrate::read_historical_v3(&bytes, zstd, child.version as u32).map_err(unavailable)?;
            let descriptors = artifact
                .events
                .into_iter()
                .enumerate()
                .filter(|(seq, event)| {
                    *seq as u64 >= artifact.inherited_event_count
                        && event.get("type").and_then(serde_json::Value::as_str) == Some("subagent/descriptor")
                })
                .map(|(_, mut event)| event.get_mut("data").map(serde_json::Value::take).unwrap_or_default())
                .collect();
            return Ok((artifact.header, descriptors));
        }
        let log =
            if zstd { read_zstd(&bytes, Recovery::Recoverable) } else { read_plain(bytes, Recovery::Recoverable) }.map_err(unavailable)?;
        let header = self.header_value(&child.path).and_then(|value| value.as_object().cloned()).unwrap_or_default();
        let cut = log
            .events()
            .filter(|event| {
                event.event_type == "session/end-seed"
                    && event
                        .data
                        .and_then(|data| serde_json::from_str::<serde_json::Value>(data).ok())
                        .and_then(|data| data.get("inherited").cloned())
                        == Some(serde_json::Value::Bool(true))
            })
            .map(|event| event.seq)
            .last()
            .unwrap_or(0);
        let mut descriptors = Vec::new();
        for event in log.events().filter(|event| event.seq >= cut && event.event_type == "subagent/descriptor") {
            descriptors.push(match event.data {
                Some(text) => serde_json::from_str(text).map_err(|error| ChildFailure::Unavailable(error.to_string()))?,
                None => serde_json::Value::Null,
            });
        }
        Ok((header, descriptors))
    }

    /// The parsed header line of an artifact, or `None` when it cannot be read.
    fn header_value(&self, path: &Path) -> Option<serde_json::Value> {
        let bytes = std::fs::read(path).ok()?;
        let line = match self.compression {
            JsonlCompression::Zstd => {
                let scan = zstd_frames::scan_zstd_frames(&bytes).ok()?;
                let first = scan.frames.first()?;
                zstd_frames::decode_frame(&bytes[first.start..first.end]).ok()?
            }
            JsonlCompression::None => bytes[..memchr::memchr(b'\n', &bytes)?].to_vec(),
        };
        serde_json::from_slice(line.strip_suffix(b"\n").unwrap_or(&line)).ok()
    }

    /// Open a Session for reading.
    /// @param id - Session id.
    /// @returns the validated current-generation log.
    pub fn open(&self, id: &str) -> Result<SessionLog, ReadError> {
        let found = self.find(id)?.ok_or_else(|| ReadError::NotFound(id.into()))?;
        if found.version > u64::from(SESSION_FORMAT_VERSION) {
            return Err(ReadError::Unsupported(format!(
                "session {id} uses format version {}, which this build cannot read; upgrade the harness",
                found.version
            )));
        }
        let bytes = std::fs::read(&found.path)?;
        let zstd = self.compression == JsonlCompression::Zstd;
        let log = match found.version {
            4 if zstd => read_zstd(&bytes, Recovery::Recoverable)?,
            4 => read_plain(bytes, Recovery::Recoverable)?,
            version => {
                self.assert_source_identity(&found, id).map_err(|error| match error {
                    ReadError::Corrupt(detail) => ReadError::Corrupt(format!(
                        "session \"{id}\": stored log is corrupt: Error: {detail} (raw log: {})",
                        found.path.display()
                    )),
                    other => other,
                })?;
                let (children, warnings) = self.catalog_facts(id)?;
                for warning in &warnings {
                    eprintln!("dsh-session-persistence-jsonl: {warning}");
                }
                migrate::read_migrating(&bytes, zstd, version as u32, &children).map_err(|error| match error {
                    ReadError::Unsupported(detail) => ReadError::Unsupported(format!(
                        "{detail}; source v{version} artifact remains unchanged (raw log: {})",
                        found.path.display()
                    )),
                    ReadError::Corrupt(detail) => {
                        ReadError::Corrupt(format!("session \"{id}\": stored log is corrupt: {detail} (raw log: {})", found.path.display()))
                    }
                    other => other,
                })?
            }
        };
        self.assert_stored_identity(&found, id, &log.header.id, log.header.cwd.as_deref())?;
        Ok(log)
    }

    /// `assertStoredIdentity`: the header id and cwd must name the selected generation path.
    fn assert_stored_identity(&self, found: &ResolvedGeneration, id: &str, header_id: &str, cwd: Option<&str>) -> Result<(), ReadError> {
        if header_id != id {
            return Err(ReadError::Corrupt(format!(
                "corrupt session log \"{}\": requested id \"{id}\" does not match header id \"{header_id}\"",
                found.path.display()
            )));
        }
        let expected = layout::session_dir(&self.root, cwd, header_id)
            .map(|dir| dir.join(layout::generation_log_filename(found.version, self.compression)));
        if expected.as_deref() != Some(found.path.as_path()) && !same_file(expected.as_deref(), &found.path) {
            return Err(ReadError::Corrupt(format!(
                "corrupt session log \"{}\": header id \"{header_id}\" and cwd identify another path",
                found.path.display()
            )));
        }
        Ok(())
    }

    /// `validateSourceIdentity`: a migrating generation whose header decodes must name its own
    /// path before any row is read.
    fn assert_source_identity(&self, found: &ResolvedGeneration, id: &str) -> Result<(), ReadError> {
        let Some(value) = self.header_value(&found.path) else { return Ok(()) };
        let fields = match found.version {
            version @ (0 | 1) => {
                dsh_session_format_v0_to_v1::codec::decode_legacy_header(&value, version as u32).map(|header| header.fields)
            }
            2 => dsh_session_format_v2_to_v3::decode_v2_header(&value).map(|header| header.fields),
            _ => dsh_session_format_v2_to_v3::decode_v3_header(&value).map(|header| header.fields),
        };
        let Ok(fields) = fields else { return Ok(()) };
        let field = |key: &str| fields.get(key).and_then(serde_json::Value::as_str);
        self.assert_stored_identity(found, id, field("id").unwrap_or_default(), field("cwd"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = r#"{"type":"session","version":4,"id":"s","createdAt":1,"cwd":"/w","isSeeded":false,"delegationDepth":0}"#;

    fn plain(rows: &[&str]) -> Vec<u8> {
        let mut text = format!("{HEADER}\n");
        for row in rows {
            text.push_str(row);
            text.push('\n');
        }
        text.into_bytes()
    }

    fn compress(text: &str) -> Vec<u8> {
        zstd::stream::encode_all(text.as_bytes(), 3).unwrap()
    }

    #[test]
    fn reads_plain_rows_and_drops_an_unterminated_tail() {
        let mut bytes = plain(&[
            r#"{"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}"#,
            r#"{"type":"x/ext","seq":1,"time":2,"data":{},"ignorable":true}"#,
        ]);
        bytes.extend_from_slice(br#"{"type":"turn/end","seq":2"#);
        let log = read_plain(bytes, Recovery::Recoverable).unwrap();
        assert_eq!(log.len(), 2);
        let events: Vec<_> = log.events().collect();
        assert_eq!(events[1].event_type, "x/ext");
        assert!(events[1].ignorable);
        assert_eq!(events[0].data.unwrap(), r#"{"turn":1}"#);
    }

    #[test]
    fn a_recoverable_issue_fails_once_a_later_turn_end_decodes() {
        let tail_only = plain(&[
            r#"{"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}"#,
            "{not json",
            r#"{"type":"step/start","seq":2,"time":2}"#,
        ]);
        assert_eq!(read_plain(tail_only, Recovery::Recoverable).unwrap().len(), 1);
        let ended =
            plain(&[r#"{"type":"turn/start","seq":0,"time":1,"data":{"turn":1}}"#, "{not json", r#"{"type":"turn/end","seq":2,"time":2}"#]);
        assert!(matches!(read_plain(ended, Recovery::Recoverable), Err(ReadError::Corrupt(_))));
        let strict = plain(&["{not json"]);
        assert!(matches!(read_plain(strict, Recovery::Strict), Err(ReadError::Corrupt(_))));
    }

    #[test]
    fn rejects_unknown_required_types_and_sparse_seqs() {
        let unknown = plain(&[r#"{"type":"future/event","seq":0,"time":1,"data":{}}"#]);
        assert!(matches!(read_plain(unknown, Recovery::Recoverable), Err(ReadError::Unsupported(_))));
        // The released decoder refuses a row without `data` before its type is interpreted.
        let no_data = plain(&[r#"{"type":"future/event","seq":0,"time":1}"#]);
        assert_eq!(read_plain(no_data, Recovery::Recoverable).unwrap().len(), 0);
        let extra = plain(&[r#"{"type":"turn/start","seq":0,"time":1,"data":{"turn":1},"note":1}"#]);
        assert_eq!(read_plain(extra, Recovery::Recoverable).unwrap().len(), 0);
        let retired = plain(&["{not json", r#"{"type":"tool/code-dispatch","seq":5,"time":1,"data":{}}"#]);
        assert!(matches!(read_plain(retired, Recovery::Recoverable), Err(ReadError::Unsupported(_))));
        let sparse = plain(&[r#"{"type":"turn/start","seq":1,"time":1,"data":{"turn":1}}"#]);
        assert_eq!(read_plain(sparse, Recovery::Recoverable).unwrap().len(), 0);
    }

    #[test]
    fn reads_zstd_frames_and_recovers_a_torn_final_frame() {
        let mut bytes = compress(&format!("{HEADER}\n"));
        bytes.extend(compress("{\"type\":\"turn/start\",\"seq\":0,\"time\":1,\"data\":{\"turn\":1}}\n"));
        let complete = bytes.len();
        let torn = compress("{\"type\":\"step/start\",\"seq\":1,\"time\":2,\"data\":{\"turn\":1,\"step\":1}}\n{\"type\":\"step/end\"");
        bytes.extend_from_slice(&torn[..torn.len() - 2]);
        let log = read_zstd(&bytes, Recovery::Recoverable).unwrap();
        assert_eq!(log.torn_truncate_to, Some(complete));
        assert!(!log.is_empty() && log.len() <= 2);
        assert_eq!(log.recovered_tail, log.len() - 1);
    }

    #[test]
    fn reads_a_header_only_zstd_log() {
        let log = read_zstd(&compress(&format!("{HEADER}\n")), Recovery::Recoverable).unwrap();
        assert!(log.is_empty());
        assert_eq!(log.torn_truncate_to, None);
    }

    #[test]
    fn admission_failures_are_not_recoverable() {
        let rows = plain(&["{not json", r#"{"type":"user/message","seq":1,"time":1,"data":{"role":"developer","content":[]}}"#]);
        assert!(matches!(read_plain(rows, Recovery::Recoverable), Err(ReadError::Corrupt(message)) if message.contains("developer role")));
    }

    #[test]
    fn open_checks_that_the_header_names_its_storage_path() {
        let root = std::env::temp_dir().join(format!("dsh-jsonl-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let right = root.join("--w--").join("s");
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(right.join("session.v4.jsonl"), plain(&[])).unwrap();
        let reader = JsonlReader::new(&root, JsonlCompression::None);
        assert!(reader.open("s").is_ok());
        std::fs::rename(root.join("--w--"), root.join("--elsewhere--")).unwrap();
        assert!(matches!(reader.open("s"), Err(ReadError::Corrupt(message)) if message.contains("identify another path")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_complete_frame_with_a_bad_row_fails() {
        let mut bytes = compress(&format!("{HEADER}\n"));
        bytes.extend(compress("{bad\n"));
        assert!(matches!(read_zstd(&bytes, Recovery::Recoverable), Err(ReadError::Corrupt(_))));
        let mut bytes = compress(&format!("{HEADER}\n"));
        bytes.extend(compress("{\"type\":\"turn/start\",\"seq\":0,\"time\":1}"));
        assert!(matches!(read_zstd(&bytes, Recovery::Recoverable), Err(ReadError::Corrupt(_))));
    }
}
