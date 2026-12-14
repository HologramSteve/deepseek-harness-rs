//! Structural Zstandard frame scanning and decoding. Port of `scanZstdFrames` in
//! `packages/session/session-persistence-jsonl/src/zstd.ts`: every append batch is one
//! independent frame, and a final frame cut short by an interrupted append is reported as a torn
//! tail instead of failing the read.

use crate::ReadError;
use std::io::Read;

const ZSTD_MAGIC: u32 = 0xFD2F_B528;

/// Byte range of one complete frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRange {
    /// First byte of the frame.
    pub start: usize,
    /// One past the last byte of the frame.
    pub end: usize,
}

/// Complete frames plus the start of an incomplete final frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameScan {
    /// Complete frames in file order.
    pub frames: Vec<FrameRange>,
    /// Start of the torn final frame, when the file ends inside one.
    pub torn_start: Option<usize>,
}

/// Find complete frame boundaries from frame and block headers without decompressing.
/// @param buffer - the whole artifact.
/// @returns complete frames and the torn tail start, or an error for a non-Zstandard or reserved header.
pub fn scan_zstd_frames(buffer: &[u8]) -> Result<FrameScan, ReadError> {
    let mut frames = Vec::new();
    let mut offset = 0usize;
    let torn = |frames: Vec<FrameRange>, start: usize| Ok(FrameScan { frames, torn_start: Some(start) });
    while offset < buffer.len() {
        let start = offset;
        if buffer.len() - offset < 4 {
            return torn(frames, start);
        }
        let magic = u32::from_le_bytes([buffer[offset], buffer[offset + 1], buffer[offset + 2], buffer[offset + 3]]);
        if magic != ZSTD_MAGIC {
            return Err(ReadError::Corrupt(format!("corrupt Zstandard session log: invalid frame magic at byte {offset}")));
        }
        offset += 4;
        if offset == buffer.len() {
            return torn(frames, start);
        }
        let descriptor = buffer[offset];
        offset += 1;
        if descriptor & 0x18 != 0 {
            return Err(ReadError::Corrupt(format!(
                "corrupt Zstandard session log: reserved frame-header bit at byte {}",
                offset - 1
            )));
        }
        let content_size_flag = descriptor >> 6;
        let single_segment = descriptor & 0x20 != 0;
        let checksum = descriptor & 0x04 != 0;
        let dictionary_flag = descriptor & 0x03;
        let dictionary_bytes = if dictionary_flag == 3 { 4 } else { dictionary_flag as usize };
        let content_size_bytes = match content_size_flag {
            0 => usize::from(single_segment),
            flag => 1usize << flag,
        };
        let remaining_header = usize::from(!single_segment) + dictionary_bytes + content_size_bytes;
        if buffer.len() - offset < remaining_header {
            return torn(frames, start);
        }
        offset += remaining_header;
        loop {
            if buffer.len() - offset < 3 {
                return torn(frames, start);
            }
            let header = u32::from(buffer[offset]) | (u32::from(buffer[offset + 1]) << 8) | (u32::from(buffer[offset + 2]) << 16);
            offset += 3;
            let last_block = header & 1 != 0;
            let block_type = (header >> 1) & 0x03;
            let block_size = (header >> 3) as usize;
            if block_type == 0x03 {
                return Err(ReadError::Corrupt(format!(
                    "corrupt Zstandard session log: reserved block type at byte {}",
                    offset - 3
                )));
            }
            let payload = if block_type == 0x01 { 1 } else { block_size };
            if buffer.len() - offset < payload {
                return torn(frames, start);
            }
            offset += payload;
            if last_block {
                break;
            }
        }
        if checksum {
            if buffer.len() - offset < 4 {
                return torn(frames, start);
            }
            offset += 4;
        }
        frames.push(FrameRange { start, end: offset });
    }
    Ok(FrameScan { frames, torn_start: None })
}

/// Decompress one complete frame.
/// @param frame - the frame bytes.
/// @returns its plaintext.
pub fn decode_frame(frame: &[u8]) -> Result<Vec<u8>, ReadError> {
    zstd::stream::decode_all(frame).map_err(|error| ReadError::Corrupt(format!("corrupt Zstandard session log: {error}")))
}

/// Decompress a run of consecutive complete frames, appending the plaintext to `out`.
/// @param frames - the concatenated frame bytes.
/// @param capacity_hint - expected plaintext size.
/// @param out - destination buffer.
pub fn decode_frames_into(frames: &[u8], capacity_hint: usize, out: &mut Vec<u8>) -> Result<(), ReadError> {
    out.reserve(capacity_hint);
    let mut decoder = zstd::stream::read::Decoder::with_buffer(frames)
        .map_err(|error| ReadError::Corrupt(format!("corrupt Zstandard session log: {error}")))?;
    decoder
        .read_to_end(out)
        .map_err(|error| ReadError::Corrupt(format!("corrupt Zstandard session log: {error}")))?;
    Ok(())
}

/// Decompress as much plaintext as a torn final frame yields. A frame that ends before any
/// plaintext can be produced yields an empty buffer, matching the TypeScript reader's recovery.
/// @param torn - bytes from the torn frame's start to the end of the file.
/// @returns the recoverable plaintext prefix.
pub fn decode_torn_prefix(torn: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let Ok(mut decoder) = zstd::stream::read::Decoder::with_buffer(torn) else { return out };
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match decoder.read(&mut chunk) {
            Ok(0) | Err(_) => return out,
            Ok(read) => out.extend_from_slice(&chunk[..read]),
        }
    }
}

/// Frame content size declared in a frame header, used to size the plaintext buffer.
/// @param frame - one complete frame.
/// @returns the declared size, or zero when the header omits it.
pub fn declared_content_size(frame: &[u8]) -> usize {
    match zstd::zstd_safe::get_frame_content_size(frame) {
        Ok(Some(size)) => usize::try_from(size).unwrap_or(0),
        _ => 0,
    }
}
