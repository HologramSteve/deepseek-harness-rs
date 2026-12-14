//! Raw JSON value helpers with JavaScript `JSON.parse` value semantics. Port of the guards in
//! `packages/session/session-format/src/json.ts`.

use serde::{Deserialize, Deserializer};
use sonic_rs::LazyValue;
use std::borrow::Cow;

/// A field's raw JSON text: `None` when the key is absent, `Some` for any present value,
/// including `null`, so own-key checks match `Object.hasOwn`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Raw<'a>(pub Option<&'a str>);

impl<'de: 'a, 'a> Deserialize<'de> for Raw<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match LazyValue::deserialize(deserializer)?.as_raw_cow() {
            Cow::Borrowed(text) => Ok(Raw(Some(text))),
            Cow::Owned(_) => Err(serde::de::Error::custom("raw JSON must borrow from its input")),
        }
    }
}

impl<'a> Raw<'a> {
    fn first_byte(self) -> Option<u8> {
        self.0?.bytes().find(|byte| !byte.is_ascii_whitespace())
    }

    /// Whether the key is present.
    /// @returns `true` for any present value, including `null`.
    pub fn is_present(self) -> bool {
        self.0.is_some()
    }

    /// `isSessionFormatJsonObject`: a present non-null, non-array object.
    /// @returns `true` for a JSON object.
    pub fn is_object(self) -> bool {
        self.first_byte() == Some(b'{')
    }

    /// `Array.isArray`.
    /// @returns `true` for a JSON array.
    pub fn is_array(self) -> bool {
        self.first_byte() == Some(b'[')
    }

    /// The value as a string.
    /// @returns the decoded string, or `None` for any other value.
    pub fn as_str(self) -> Option<Cow<'a, str>> {
        if self.first_byte() != Some(b'"') {
            return None;
        }
        sonic_rs::from_str::<Cow<'a, str>>(self.0?).ok()
    }

    /// Whether the value is the string `expected`.
    /// @param expected - string to compare.
    /// @returns `true` on an exact match.
    pub fn is_str(self, expected: &str) -> bool {
        self.as_str().as_deref() == Some(expected)
    }

    /// `sessionFormatCount`: a non-negative safe integer other than `-0`.
    /// @returns the count, or `None` for any other value.
    pub fn as_count(self) -> Option<u64> {
        let text = self.0?;
        let number: f64 = sonic_rs::from_str(text).ok()?;
        // `JSON.parse` keeps the sign of `-0`; the decoded float may not.
        let negative_zero = number == 0.0 && text.trim_start().starts_with('-');
        let valid = number.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&number) && !negative_zero;
        valid.then_some(number as u64)
    }

    /// Decode an object value into a field view.
    /// @returns the view, or `None` when the value is absent or not an object.
    pub fn object<T: Deserialize<'a>>(self) -> Option<T> {
        if !self.is_object() {
            return None;
        }
        sonic_rs::from_str(self.0?).ok()
    }

    /// The elements of an array value.
    /// @returns each element's raw text, or an empty list when the value is not an array.
    pub fn elements(self) -> Vec<Raw<'a>> {
        if !self.is_array() {
            return Vec::new();
        }
        sonic_rs::from_str::<Vec<Raw<'a>>>(self.0.unwrap_or("[]")).unwrap_or_default()
    }
}

/// A JSON value with JavaScript comparison semantics. Objects and arrays carry their raw text;
/// two separately parsed objects are distinct references, so strict equality never holds for them.
#[derive(Debug, Clone, PartialEq)]
pub enum Js<'a> {
    /// An absent key (`undefined`).
    Undefined,
    /// `null`.
    Null,
    /// A boolean.
    Bool(bool),
    /// A number.
    Number(f64),
    /// A string.
    String(Cow<'a, str>),
    /// An object, by raw text.
    Object(&'a str),
    /// An array, by raw text.
    Array(&'a str),
}

impl<'a> Js<'a> {
    /// JavaScript `===`.
    /// @param other - value to compare.
    /// @returns `true` for equal primitives or two `undefined` values; never for objects or arrays.
    pub fn strict_eq(&self, other: &Js<'_>) -> bool {
        match (self, other) {
            (Js::Undefined, Js::Undefined) | (Js::Null, Js::Null) => true,
            (Js::Bool(left), Js::Bool(right)) => left == right,
            (Js::Number(left), Js::Number(right)) => left == right,
            (Js::String(left), Js::String(right)) => left == right,
            _ => false,
        }
    }

    /// Whether this value is the number `expected`.
    /// @param expected - number to compare.
    /// @returns `true` for an equal number.
    pub fn is_number(&self, expected: f64) -> bool {
        matches!(self, Js::Number(value) if *value == expected)
    }
}

/// A `Map` key with `SameValueZero` semantics; each object or array occurrence is a distinct key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum JsKey {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// A boolean.
    Bool(bool),
    /// A number by bit pattern, with `-0` folded into `0`.
    Number(u64),
    /// A string.
    String(String),
    /// One object or array occurrence.
    Reference(usize),
}

impl<'a> Raw<'a> {
    /// Read one own property of an object value.
    /// @param key - property name.
    /// @returns the property, or an absent value when this value is not an object or lacks the key.
    pub fn field(self, key: &str) -> Raw<'a> {
        if !self.is_object() {
            return Raw(None);
        }
        match self.0.map(|text| sonic_rs::get(text, [key])) {
            Some(Ok(value)) => match value.as_raw_cow() {
                Cow::Borrowed(text) => Raw(Some(text)),
                Cow::Owned(_) => Raw(None),
            },
            _ => Raw(None),
        }
    }

    /// Convert to a JavaScript value.
    /// @returns the value; malformed text reads as `undefined`.
    pub fn js(self) -> Js<'a> {
        let Some(text) = self.0 else { return Js::Undefined };
        match self.first_byte() {
            Some(b'n') => Js::Null,
            Some(b't') => Js::Bool(true),
            Some(b'f') => Js::Bool(false),
            Some(b'"') => self.as_str().map_or(Js::Undefined, Js::String),
            Some(b'{') => Js::Object(text),
            Some(b'[') => Js::Array(text),
            _ => sonic_rs::from_str::<f64>(text).map_or(Js::Undefined, Js::Number),
        }
    }

    /// `node:util` `isDeepStrictEqual` for JSON values: absent equals only absent, objects compare
    /// own keys regardless of order, and arrays compare element-wise.
    /// @param other - value to compare.
    /// @returns `true` for deeply equal values.
    pub fn deep_eq(self, other: Raw<'_>) -> bool {
        match (self.0, other.0) {
            (None, None) => true,
            (Some(left), Some(right)) => match (sonic_rs::from_str::<sonic_rs::Value>(left), sonic_rs::from_str::<sonic_rs::Value>(right)) {
                (Ok(left), Ok(right)) => deep_eq_values(&left, &right),
                _ => false,
            },
            _ => false,
        }
    }
}

fn deep_eq_values(left: &sonic_rs::Value, right: &sonic_rs::Value) -> bool {
    use sonic_rs::{JsonContainerTrait, JsonValueTrait};
    if let (Some(left), Some(right)) = (left.as_object(), right.as_object()) {
        return left.len() == right.len() && left.iter().all(|(key, value)| right.get(&key).is_some_and(|other| deep_eq_values(value, other)));
    }
    if let (Some(left), Some(right)) = (left.as_array(), right.as_array()) {
        return left.len() == right.len() && left.iter().zip(right.iter()).all(|(left, right)| deep_eq_values(left, right));
    }
    if let (Some(left), Some(right)) = (left.as_f64(), right.as_f64()) {
        return left == right;
    }
    if let (Some(left), Some(right)) = (left.as_str(), right.as_str()) {
        return left == right;
    }
    if let (Some(left), Some(right)) = (left.as_bool(), right.as_bool()) {
        return left == right;
    }
    left.is_null() && right.is_null()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct View<'a> {
        #[serde(borrow, default)]
        a: Raw<'a>,
        #[serde(borrow, default)]
        b: Raw<'a>,
    }

    #[test]
    fn distinguishes_absent_from_null() {
        let view: View<'_> = sonic_rs::from_str(r#"{"a":null}"#).unwrap();
        assert!(view.a.is_present());
        assert!(!view.a.is_object());
        assert!(!view.b.is_present());
    }

    #[test]
    fn counts_follow_safe_integer_rules() {
        for (text, expected) in [("3", Some(3)), ("3.0", Some(3)), ("-0", None), ("-1", None), ("1.5", None), ("\"3\"", None), ("9007199254740992", None)] {
            assert_eq!(Raw(Some(text)).as_count(), expected, "{text}");
        }
    }

    #[test]
    fn javascript_equality_semantics() {
        assert!(Raw(Some("1.0")).js().strict_eq(&Raw(Some("1")).js()));
        assert!(Raw(None).js().strict_eq(&Js::Undefined));
        assert!(!Raw(Some("null")).js().strict_eq(&Js::Undefined));
        assert!(!Raw(Some("{}")).js().strict_eq(&Raw(Some("{}")).js()));
        assert!(Raw(Some(r#"{"a":[1,{"b":2}],"c":"x"}"#)).deep_eq(Raw(Some(r#"{"c":"x","a":[1.0,{"b":2}]}"#))));
        assert!(!Raw(Some(r#"{"a":1}"#)).deep_eq(Raw(Some(r#"{"a":1,"b":null}"#))));
        assert_eq!(Raw(Some(r#"{"a":{"b":"c"}}"#)).field("a").field("b").as_str().as_deref(), Some("c"));
        assert!(!Raw(Some("[1]")).field("0").is_present());
    }

    #[test]
    fn reads_strings_and_arrays() {
        assert!(Raw(Some(r#""tool""#)).is_str("tool"));
        assert_eq!(Raw(Some("[1, {}, \"x\"]")).elements().len(), 3);
        assert!(Raw(Some("{}")).elements().is_empty());
    }
}
