//! Raw JSON value helpers with JavaScript `JSON.parse` value semantics. Port of the guards in
//! `packages/session/session-format/src/json.ts`.

use serde::de::Visitor;
use serde::{Deserialize, Deserializer};
use std::borrow::Cow;
use std::cell::Cell;
use std::marker::PhantomData;

/// A field's raw JSON text: `None` when the key is absent, `Some` for any present value,
/// including `null`, so own-key checks match `Object.hasOwn`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Raw<'a>(pub Option<&'a str>);

impl<'de: 'a, 'a> Deserialize<'de> for Raw<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RawVisitor<'a>(PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for RawVisitor<'a> {
            type Value = Raw<'a>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_borrowed_str<E: serde::de::Error>(self, text: &'de str) -> Result<Raw<'a>, E> {
                Ok(Raw(Some(text)))
            }
            // sonic-rs passes the raw text of a string with escapes through `visit_str`.
            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Raw<'a>, E> {
                borrow_from_input(text).map(|text| Raw(Some(text))).ok_or_else(|| E::custom(UNBORROWED))
            }
        }
        // The name sonic-rs gives `LazyValue`: the deserializer then hands over the value's raw text.
        deserializer.deserialize_newtype_struct("$sonic_rs::LazyValue", RawVisitor(PhantomData))
    }
}

const UNBORROWED: &str = "raw JSON must borrow from the text passed to dsh_session::json::from_str";

thread_local! {
    /// Address range of the innermost text being decoded by [`from_str`] on this thread.
    static INPUT: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

/// Restores the enclosing [`INPUT`] range when a decode ends, including by unwinding.
struct InputScope((usize, usize));

impl Drop for InputScope {
    fn drop(&mut self) {
        INPUT.with(|input| input.set(self.0));
    }
}

/// Run `decode` while `text` is the registered input, so [`Raw`] values decoded from `text` borrow
/// it even when sonic-rs reports them without a borrowed lifetime.
/// @param text - the text that `decode` parses.
/// @param decode - the decoding step.
/// @returns the result of `decode`.
pub fn with_input<R>(text: &str, decode: impl FnOnce() -> R) -> R {
    let range = (text.as_ptr() as usize, text.len());
    let _scope = InputScope(INPUT.with(|input| input.replace(range)));
    decode()
}

/// Decode `text` with sonic-rs, letting [`Raw`] fields borrow every value, escaped strings included.
/// Every decode of a type that holds a [`Raw`] goes through this function or [`with_input`].
/// @param text - JSON text.
/// @returns the decoded value, or the sonic-rs error.
pub fn from_str<'a, T: Deserialize<'a>>(text: &'a str) -> sonic_rs::Result<T> {
    with_input(text, || sonic_rs::from_str(text))
}

/// The registered input's own slice at the address of `text`, when `text` lies inside it.
fn borrow_from_input<'a>(text: &str) -> Option<&'a str> {
    let (start, len) = INPUT.with(Cell::get);
    let address = text.as_ptr() as usize;
    let inside = address >= start && address.checked_add(text.len()).is_some_and(|end| end <= start + len);
    if !inside || start == 0 {
        return None;
    }
    // SAFETY: `with_input` registers `(start, len)` from a live `&str` for the duration of the decode
    // and restores the enclosing range on exit, so while it is registered those bytes are a valid,
    // immutable UTF-8 slice that outlives the decode. `text` lies inside that range and is itself
    // a `&str`, so the bytes at its address are the same valid UTF-8 slice. sonic-rs passes the raw
    // text of the value from its input, which is the registered text or a subslice of it, so the
    // returned lifetime is the deserializer's input lifetime.
    Some(unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(address as *const u8, text.len())) })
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
        from_str(self.0?).ok()
    }

    /// `Object.keys` of an object value: distinct own keys in first-occurrence order.
    /// @returns the keys, or an empty list when the value is not an object.
    pub fn keys(self) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        if !self.is_object() {
            return keys;
        }
        for (key, _) in sonic_rs::to_object_iter(self.0.unwrap_or("{}")).flatten() {
            if !keys.iter().any(|existing| *existing == key) {
                keys.push(key.into_owned());
            }
        }
        keys
    }

    /// The elements of an array value.
    /// @returns each element's raw text, or an empty list when the value is not an array.
    pub fn elements(self) -> Vec<Raw<'a>> {
        if !self.is_array() {
            return Vec::new();
        }
        from_str::<Vec<Raw<'a>>>(self.0.unwrap_or("[]")).unwrap_or_default()
    }
}

/// An object value's own properties, decoded in one pass so repeated lookups do not rescan the
/// text. A later duplicate key replaces an earlier one, as `JSON.parse` does.
#[derive(Debug, Default, Clone)]
pub struct Obj<'a>(Vec<(Cow<'a, str>, Raw<'a>)>);

impl<'de: 'a, 'a> Deserialize<'de> for Obj<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjVisitor<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> serde::de::Visitor<'de> for ObjVisitor<'a> {
            type Value = Obj<'a>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Obj<'a>, A::Error> {
                let mut entries = Vec::new();
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    entries.push((key, map.next_value::<Raw<'a>>()?));
                }
                Ok(Obj(entries))
            }
        }
        deserializer.deserialize_map(ObjVisitor(std::marker::PhantomData))
    }
}

impl<'a> Obj<'a> {
    /// Decode an object value.
    /// @param value - raw value.
    /// @returns the properties, or `None` when the value is absent or not an object.
    pub fn of(value: Raw<'a>) -> Option<Self> {
        value.object()
    }

    /// Wrap properties decoded by another visitor.
    /// @param entries - properties in document order, duplicates included.
    /// @returns the object.
    pub fn from_entries(entries: Vec<(Cow<'a, str>, Raw<'a>)>) -> Self {
        Obj(entries)
    }

    /// Read one own property.
    /// @param key - property name.
    /// @returns the last property with that name, or an absent value.
    pub fn get(&self, key: &str) -> Raw<'a> {
        self.0.iter().rev().find(|(name, _)| name == key).map_or(Raw(None), |(_, value)| *value)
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
            (Some(left), Some(right)) => {
                match (sonic_rs::from_str::<sonic_rs::Value>(left), sonic_rs::from_str::<sonic_rs::Value>(right)) {
                    (Ok(left), Ok(right)) => deep_eq_values(&left, &right),
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

/// Structural equality of two parsed JSON values: objects compare own keys regardless of order,
/// arrays element-wise, and numbers by value.
/// @param left - one value.
/// @param right - the other value.
/// @returns `true` for deeply equal values.
pub fn deep_eq_values(left: &sonic_rs::Value, right: &sonic_rs::Value) -> bool {
    use sonic_rs::{JsonContainerTrait, JsonValueTrait};
    if let (Some(left), Some(right)) = (left.as_object(), right.as_object()) {
        return left.len() == right.len()
            && left.iter().all(|(key, value)| right.get(&key).is_some_and(|other| deep_eq_values(value, other)));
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
    fn escaped_strings_borrow_their_raw_text() {
        let text = r#"["a\nb",{"t":"x\"y"}]"#;
        let members: Vec<Raw<'_>> = from_str(text).unwrap();
        assert_eq!(members[0].0, Some(r#""a\nb""#));
        assert_eq!(members[0].as_str().as_deref(), Some("a\nb"));
        assert_eq!(Obj::of(members[1]).unwrap().get("t").as_str().as_deref(), Some("x\"y"));
        assert_eq!(Raw(Some(r#"{"t":"x\ny"}"#)).field("t").as_str().as_deref(), Some("x\ny"));
        assert!(sonic_rs::from_str::<Vec<Raw<'_>>>(text).is_err(), "decodes outside from_str cannot borrow");
    }

    #[test]
    fn objects_decode_once_and_keep_the_last_duplicate() {
        let object = Obj::of(Raw(Some(r#"{"a":1,"b":{"c":2},"a":"x"}"#))).unwrap();
        assert_eq!(object.get("a").0, Some(r#""x""#));
        assert_eq!(object.get("b").0, Some(r#"{"c":2}"#));
        assert_eq!(object.get("z").0, None);
        assert!(Obj::of(Raw(Some("[1]"))).is_none());
        assert!(Obj::of(Raw(None)).is_none());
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
        for (text, expected) in
            [("3", Some(3)), ("3.0", Some(3)), ("-0", None), ("-1", None), ("1.5", None), ("\"3\"", None), ("9007199254740992", None)]
        {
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
