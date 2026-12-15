//! Guards over decoded JSON values with `JSON.parse` semantics. Port of the helpers in
//! `packages/session/session-format/src/json.ts` for owned values that migration rewrites.

use dsh_session::format_error::SessionFormatError;
use serde_json::{Map, Value};
use std::fmt::Display;

/// A decoded JSON object, keys in first-occurrence order with the last duplicate's value.
pub type Object = Map<String, Value>;

/// The result of a format rule.
pub type Check<T = ()> = Result<T, SessionFormatError>;

/// Fail with a malformed-value error.
/// @param message - diagnostic text.
/// @returns the error.
pub fn fail<T>(message: impl Into<String>) -> Check<T> {
    Err(SessionFormatError::invalid(message))
}

/// Fail with a refusal of syntax this reader cannot convert.
/// @param message - diagnostic text.
/// @returns the error.
pub fn refuse<T>(message: impl Into<String>) -> Check<T> {
    Err(SessionFormatError::unsupported(message))
}

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The value as a JavaScript number.
/// @param value - candidate.
/// @returns the number, or `None` for any other value.
pub fn number(value: Option<&Value>) -> Option<f64> {
    value?.as_f64()
}

/// `sessionFormatCount`: a non-negative safe integer.
/// @param value - candidate.
/// @param label - diagnostic subject, formatted only on failure.
/// @returns the count, or the error.
pub fn count(value: Option<&Value>, label: impl Display) -> Check<u64> {
    match number(value) {
        Some(number) if number.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&number) && !number.is_sign_negative() => {
            Ok(number as u64)
        }
        _ => fail(format!("{label} must be a non-negative safe integer")),
    }
}

/// `sessionFormatSafeInteger`.
/// @param value - candidate.
/// @param label - diagnostic subject, formatted only on failure.
/// @returns the integer, or the error.
pub fn safe_integer(value: Option<&Value>, label: impl Display) -> Check<f64> {
    match number(value) {
        Some(number) if number.fract() == 0.0 && number.abs() <= MAX_SAFE_INTEGER && !(number == 0.0 && number.is_sign_negative()) => {
            Ok(number)
        }
        _ => fail(format!("{label} must be a safe integer")),
    }
}

/// `isSessionFormatJsonObject`.
/// @param value - candidate.
/// @returns the object, or `None` for an absent or non-object value.
pub fn object(value: Option<&Value>) -> Option<&Object> {
    value?.as_object()
}

/// Require an object.
/// @param value - candidate.
/// @param label - diagnostic subject, formatted only on failure.
/// @returns the object, or the error `<label> must be an object`.
pub fn record(value: Option<&Value>, label: impl Display) -> Check<&Object> {
    object(value).map_or_else(|| fail(format!("{label} must be an object")), Ok)
}

/// The value as a string.
/// @param value - candidate.
/// @returns the string, or `None` for any other value.
pub fn string(value: Option<&Value>) -> Option<&str> {
    value?.as_str()
}

/// Whether the value is the string `expected`.
/// @param value - candidate.
/// @param expected - string to compare.
/// @returns `true` on an exact match.
pub fn is_str(value: Option<&Value>, expected: &str) -> bool {
    string(value) == Some(expected)
}

/// JavaScript `===` between two values; objects and arrays compare by identity, so two
/// distinct decoded containers are never equal.
/// @param left - left operand, `None` for `undefined`.
/// @param right - right operand.
/// @returns the comparison.
pub fn strict_eq(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(Value::Null), Some(Value::Null)) => true,
        (Some(Value::Bool(left)), Some(Value::Bool(right))) => left == right,
        (Some(Value::Number(left)), Some(Value::Number(right))) => left.as_f64() == right.as_f64(),
        (Some(Value::String(left)), Some(Value::String(right))) => left == right,
        _ => false,
    }
}

/// Reject a missing required key or a key outside the admitted set.
/// @param value - object to inspect.
/// @param required - keys that must be present.
/// @param optional - additional admitted keys.
/// @param label - diagnostic subject, formatted only on failure.
/// @returns `Ok`, or `<label> lacks required field <key>` / `<label> has unexpected field <key>`.
pub fn keys(value: &Object, required: &[&str], optional: &[&str], label: impl Display) -> Check {
    if let Some(missing) = required.iter().find(|key| !value.contains_key(**key)) {
        return fail(format!("{label} lacks required field {missing}"));
    }
    if let Some(unexpected) = value.keys().find(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str())) {
        return fail(format!("{label} has unexpected field {unexpected}"));
    }
    Ok(())
}

/// `JSON.stringify` of a value that is a string or `undefined`, for diagnostics.
/// @param value - candidate.
/// @returns the quoted text.
pub fn quoted(value: Option<&Value>) -> String {
    value.map_or_else(|| "undefined".into(), Value::to_string)
}

/// JavaScript template-literal text of a value, for diagnostics that interpolate `${value}`.
/// @param value - candidate.
/// @returns `String(value)`.
pub fn js_text(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => js_number(number.as_f64().unwrap_or(f64::NAN)),
        Some(Value::Array(items)) => {
            items.iter().map(|item| if item.is_null() { String::new() } else { js_text(Some(item)) }).collect::<Vec<_>>().join(",")
        }
        Some(Value::Object(_)) => "[object Object]".into(),
        Some(other) => other.to_string(),
    }
}

fn js_number(number: f64) -> String {
    if number == 0.0 {
        "0".into()
    } else if number.fract() == 0.0 && number.abs() < 1e21 {
        format!("{number:.0}")
    } else {
        number.to_string()
    }
}

/// Rewrite integral floats to integers, as `JSON.parse` keeps no distinction between `1` and `1.0`.
/// Negative zero stays a float so the count and safe-integer rules still reject it.
/// @param value - a parsed value.
/// @returns the value with integral numbers stored as integers.
pub fn normalize(value: &mut Value) {
    match value {
        Value::Number(number) if number.is_f64() => {
            let float = number.as_f64().unwrap_or(f64::NAN);
            if float.fract() == 0.0 && !(float == 0.0 && float.is_sign_negative()) && float.abs() < 9.2e18 {
                *value = Value::from(float as i64);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalize),
        Value::Object(object) => object.values_mut().for_each(normalize),
        _ => {}
    }
}

/// `snapshotJsonValue` admission of a parsed value: it survives a JSON round trip, so it holds no
/// negative zero.
/// @param value - a parsed value.
/// @returns whether the value is lossless JSON.
pub fn is_lossless_json(value: &Value) -> bool {
    match value {
        Value::Number(number) => number.as_f64().is_none_or(|number| !(number == 0.0 && number.is_sign_negative())),
        Value::Array(items) => items.iter().all(is_lossless_json),
        Value::Object(members) => members.values().all(is_lossless_json),
        _ => true,
    }
}
