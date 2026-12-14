//! JavaScript-compatible string helpers for ported folds whose output must match the TypeScript
//! implementation byte for byte.
//!
//! JavaScript strings are sequences of UTF-16 code units: `length`, `slice`, and the regular
//! expression `\s` class all operate on code units, and a slice may split a surrogate pair. Ported
//! code that measures or clips text therefore works on [`JsString`] values instead of Rust `str`
//! values, and serializes them with [`write_json_string`], which follows `JSON.stringify`
//! (including `\uXXXX` escapes for lone surrogates).

use std::fmt::Write as _;

/// A JavaScript string: an owned sequence of UTF-16 code units that may contain lone surrogates.
pub type JsString = Vec<u16>;

/// Whether one UTF-16 code unit belongs to the ECMAScript `WhiteSpace` or `LineTerminator`
/// productions, the set matched by the regular expression `\s` and removed by `String.prototype.trim`.
/// @param unit - one UTF-16 code unit.
/// @returns `true` for a whitespace or line-terminator unit.
#[inline]
pub fn is_js_whitespace(unit: u16) -> bool {
    matches!(
        unit,
        0x09..=0x0D | 0x20 | 0xA0 | 0x1680 | 0x2000..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
    )
}

/// Encode at most `limit` UTF-16 code units of `text`, reporting whether more units follow.
/// A surrogate pair crossing the limit is split, as `String.prototype.slice` splits it.
/// @param text - source text.
/// @param limit - maximum number of code units to return.
/// @returns the leading code units and whether `text` is longer than `limit` units.
pub fn utf16_prefix(text: &str, limit: usize) -> (JsString, bool) {
    let mut units = Vec::with_capacity(limit.min(text.len()));
    let mut iter = text.encode_utf16();
    for unit in iter.by_ref() {
        if units.len() == limit {
            return (units, true);
        }
        units.push(unit);
    }
    (units, false)
}

/// Encode a Rust string as a JavaScript string.
/// @param text - source text.
/// @returns its UTF-16 code units.
pub fn js_string(text: &str) -> JsString {
    text.encode_utf16().collect()
}

/// Apply `text.replace(/\s+/g, ' ').trim()`.
/// @param text - code units to normalize.
/// @returns the text with every whitespace run replaced by one space and both ends trimmed.
pub fn collapse_whitespace(text: &[u16]) -> JsString {
    let mut out = Vec::with_capacity(text.len());
    let mut pending_space = false;
    for &unit in text {
        if is_js_whitespace(unit) {
            pending_space = true;
            continue;
        }
        if pending_space && !out.is_empty() {
            out.push(0x20);
        }
        pending_space = false;
        out.push(unit);
    }
    out
}

/// Apply `String.prototype.trimEnd`.
/// @param text - code units to trim.
/// @returns the prefix of `text` without trailing whitespace units.
pub fn trim_end(text: &[u16]) -> &[u16] {
    let end = text.iter().rposition(|&unit| !is_js_whitespace(unit)).map_or(0, |index| index + 1);
    &text[..end]
}

/// Append `JSON.stringify(text)` to `out`, escaping lone surrogates as well-formed `JSON.stringify` does.
/// @param out - destination buffer.
/// @param text - the JavaScript string to serialize.
pub fn write_json_string(out: &mut String, text: &[u16]) {
    out.push('"');
    for decoded in char::decode_utf16(text.iter().copied()) {
        match decoded {
            Ok('"') => out.push_str("\\\""),
            Ok('\\') => out.push_str("\\\\"),
            Ok('\u{08}') => out.push_str("\\b"),
            Ok('\u{0C}') => out.push_str("\\f"),
            Ok('\n') => out.push_str("\\n"),
            Ok('\r') => out.push_str("\\r"),
            Ok('\t') => out.push_str("\\t"),
            Ok(ch) if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            Ok(ch) => out.push(ch),
            Err(error) => {
                let _ = write!(out, "\\u{:04x}", error.unpaired_surrogate());
            }
        }
    }
    out.push('"');
}

/// Append a JavaScript number as `JSON.stringify` writes it for finite values: integral values
/// below 10^21 print without a fraction, other values use the shortest round-trip decimal form.
/// Non-finite values print `null`, as `JSON.stringify` writes them.
/// @param out - destination buffer.
/// @param value - the number to serialize.
pub fn write_json_number(out: &mut String, value: f64) {
    if !value.is_finite() {
        out.push_str("null");
    } else if value == 0.0 {
        out.push('0');
    } else if value.fract() == 0.0 && value.abs() < 1e21 {
        let _ = write!(out, "{value:.0}");
    } else {
        let _ = write!(out, "{value}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(units: &[u16]) -> String {
        String::from_utf16(units).unwrap()
    }

    #[test]
    fn collapses_js_whitespace_runs_and_trims() {
        assert_eq!(s(&collapse_whitespace(&js_string("  a \u{00A0}\u{3000} b\n\t c  "))), "a b c");
        assert_eq!(s(&collapse_whitespace(&js_string("\u{FEFF}\u{2028}"))), "");
    }

    #[test]
    fn utf16_prefix_splits_surrogate_pairs_like_slice() {
        let (units, more) = utf16_prefix("a😀b", 2);
        assert_eq!(units, vec![0x61, 0xD83D]);
        assert!(more);
        let (units, more) = utf16_prefix("ab", 2);
        assert_eq!(units.len(), 2);
        assert!(!more);
    }

    #[test]
    fn json_strings_escape_like_json_stringify() {
        let mut out = String::new();
        write_json_string(&mut out, &[0x61, 0xD83D, 0x22, 0x01, 0x0A]);
        assert_eq!(out, "\"a\\ud83d\\\"\\u0001\\n\"");
    }

    #[test]
    fn json_numbers_print_like_javascript() {
        let mut out = String::new();
        for value in [0.0, -0.0, 126600.0, 1.5, -3.0, f64::NAN] {
            write_json_number(&mut out, value);
            out.push(',');
        }
        assert_eq!(out, "0,0,126600,1.5,-3,null,");
    }

    #[test]
    fn trim_end_removes_trailing_whitespace_only() {
        assert_eq!(s(trim_end(&js_string(" a b \u{00A0}"))), " a b");
        assert_eq!(trim_end(&js_string("   ")).len(), 0);
    }
}
