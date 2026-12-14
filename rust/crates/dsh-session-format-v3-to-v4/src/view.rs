//! One-pass decoded views of a row's `data` payload. Row admission runs several independent rule
//! sets over the same message slots and stream chunks; the payload is decoded in a single pass
//! that keeps every other top-level property as raw text and descends only into the message
//! slots, content blocks, and stream chunks that the rules of the row's event type read. A later
//! duplicate key replaces an earlier one, as `JSON.parse` does.

use crate::json::{Obj, Raw};
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use std::borrow::Cow;
use std::fmt;
use std::marker::PhantomData;

/// Visitor methods for every scalar value, each producing `$value`.
macro_rules! scalars {
    ($value:expr) => {
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok($value)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok($value)
        }
    };
}

/// `visit_seq` that skips every element and produces `$value`.
macro_rules! skip_seq {
    ($value:expr) => {
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok($value)
        }
    };
}

/// `visit_map` that skips every entry and produces `$value`.
macro_rules! skip_map {
    ($value:expr) => {
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok($value)
        }
    };
}

/// A `Deserialize` impl for `$target` through `deserialize_any` with `$visitor`.
macro_rules! deserialize_any {
    ($target:ident, $visitor:ident) => {
        impl<'de: 'a, 'a> Deserialize<'de> for $target<'a> {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                deserializer.deserialize_any($visitor(PhantomData))
            }
        }
    };
}

/// An array member or property that may be an object, such as a content block.
#[derive(Default)]
pub(crate) struct Member<'a> {
    /// The properties when the value is an object.
    pub obj: Option<Obj<'a>>,
}

impl Member<'static> {
    /// An absent member.
    pub const ABSENT: Member<'static> = Member { obj: None };
}

impl<'a> Member<'a> {
    /// The members of an array value.
    /// @param value - raw value.
    /// @returns one view per member, or none when the value is not an array.
    pub fn list(value: Raw<'a>) -> Vec<Self> {
        value.elements().into_iter().map(|member| Member { obj: Obj::of(member) }).collect()
    }

    /// Read one own property.
    /// @param key - property name.
    /// @returns the property, or an absent value when the member is not an object or lacks it.
    pub fn get(&self, key: &str) -> Raw<'a> {
        self.obj.as_ref().map_or(Raw(None), |obj| obj.get(key))
    }
}

struct MemberVisitor<'a>(PhantomData<&'a ()>);

impl<'de: 'a, 'a> Visitor<'de> for MemberVisitor<'a> {
    type Value = Member<'a>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Member<'a>, A::Error> {
        let mut entries = Vec::new();
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            entries.push((key, map.next_value::<Raw<'a>>()?));
        }
        Ok(Member { obj: Some(Obj::from_entries(entries)) })
    }
    scalars!(Member::default());
    skip_seq!(Member::default());
}

deserialize_any!(Member, MemberVisitor);

/// Content blocks decoded in the same pass as their message.
#[derive(Default)]
pub(crate) struct Blocks<'a> {
    /// Whether `content` is an array.
    pub is_array: bool,
    /// The members of `content` when it is an array.
    pub members: Vec<Member<'a>>,
}

struct BlocksVisitor<'a>(PhantomData<&'a ()>);

impl<'de: 'a, 'a> Visitor<'de> for BlocksVisitor<'a> {
    type Value = Blocks<'a>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Blocks<'a>, A::Error> {
        let mut members = Vec::new();
        while let Some(member) = seq.next_element::<Member<'a>>()? {
            members.push(member);
        }
        Ok(Blocks { is_array: true, members })
    }
    scalars!(Blocks::default());
    skip_map!(Blocks::default());
}

deserialize_any!(Blocks, BlocksVisitor);

/// An object's properties as raw text, except `content`, which is decoded into blocks.
fn visit_with_blocks<'de: 'a, 'a, A: MapAccess<'de>>(mut map: A) -> Result<(Obj<'a>, Blocks<'a>), A::Error> {
    let mut entries = Vec::new();
    let mut blocks = Blocks::default();
    while let Some(key) = map.next_key::<Cow<'de, str>>()? {
        if key == "content" {
            blocks = map.next_value()?;
        } else {
            entries.push((key, map.next_value::<Raw<'a>>()?));
        }
    }
    Ok((Obj::from_entries(entries), blocks))
}

/// A message slot with its content blocks decoded.
#[derive(Default)]
pub(crate) struct Message<'a> {
    /// The message properties other than `content` when the message is an object.
    pub obj: Option<Obj<'a>>,
    /// The decoded `content`.
    pub content: Blocks<'a>,
}

impl<'a> Message<'a> {
    /// Read one own property of the message other than `content`.
    /// @param key - property name.
    /// @returns the property, or an absent value.
    pub fn get(&self, key: &str) -> Raw<'a> {
        debug_assert_ne!(key, "content");
        self.obj.as_ref().map_or(Raw(None), |obj| obj.get(key))
    }

    /// Whether the message is an object.
    /// @returns `true` for an object message.
    pub fn is_object(&self) -> bool {
        self.obj.is_some()
    }
}

struct MessageVisitor<'a>(PhantomData<&'a ()>);

impl<'de: 'a, 'a> Visitor<'de> for MessageVisitor<'a> {
    type Value = Message<'a>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Message<'a>, A::Error> {
        let (obj, content) = visit_with_blocks(map)?;
        Ok(Message { obj: Some(obj), content })
    }
    scalars!(Message::default());
    skip_seq!(Message::default());
}

deserialize_any!(Message, MessageVisitor);

/// The message array of a multi-message slot.
#[derive(Default)]
struct Messages<'a>(Vec<Message<'a>>);

struct MessagesVisitor<'a>(PhantomData<&'a ()>);

impl<'de: 'a, 'a> Visitor<'de> for MessagesVisitor<'a> {
    type Value = Messages<'a>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Messages<'a>, A::Error> {
        let mut messages = Vec::new();
        while let Some(message) = seq.next_element::<Message<'a>>()? {
            messages.push(message);
        }
        Ok(Messages(messages))
    }
    scalars!(Messages::default());
    skip_map!(Messages::default());
}

deserialize_any!(Messages, MessagesVisitor);

/// A `chunk` entry of an assistant stream whose `chunk` is an object.
#[derive(Default)]
pub(crate) struct Chunk<'a> {
    /// `chunk.type`.
    pub chunk_type: Raw<'a>,
    /// `chunk.blockType`.
    pub block_type: Raw<'a>,
    /// `chunk.block`.
    pub block: Member<'a>,
}

/// A `chunk` property: `None` when it is not an object.
#[derive(Default)]
struct OptionalChunk<'a>(Option<Chunk<'a>>);

struct ChunkVisitor<'a>(PhantomData<&'a ()>);

impl<'de: 'a, 'a> Visitor<'de> for ChunkVisitor<'a> {
    type Value = OptionalChunk<'a>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OptionalChunk<'a>, A::Error> {
        let mut chunk = Chunk::default();
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match key.as_ref() {
                "type" => chunk.chunk_type = map.next_value()?,
                "blockType" => chunk.block_type = map.next_value()?,
                "block" => chunk.block = map.next_value()?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(OptionalChunk(Some(chunk)))
    }
    scalars!(OptionalChunk::default());
    skip_seq!(OptionalChunk::default());
}

deserialize_any!(OptionalChunk, ChunkVisitor);

/// One stream entry: its chunk when the entry is an object of type `chunk` with an object chunk.
#[derive(Default)]
struct Entry<'a>(Option<Chunk<'a>>);

struct EntryVisitor<'a>(PhantomData<&'a ()>);

impl<'de: 'a, 'a> Visitor<'de> for EntryVisitor<'a> {
    type Value = Entry<'a>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entry<'a>, A::Error> {
        let mut entry_type = Raw(None);
        let mut chunk = None;
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match key.as_ref() {
                "type" => entry_type = map.next_value()?,
                "chunk" => chunk = map.next_value::<OptionalChunk<'a>>()?.0,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Entry(chunk.filter(|_| entry_type.is_str("chunk"))))
    }
    scalars!(Entry::default());
    skip_seq!(Entry::default());
}

deserialize_any!(Entry, EntryVisitor);

/// The `chunk` entries of a `stream` array.
#[derive(Default)]
struct Stream<'a>(Vec<Chunk<'a>>);

struct StreamVisitor<'a>(PhantomData<&'a ()>);

impl<'de: 'a, 'a> Visitor<'de> for StreamVisitor<'a> {
    type Value = Stream<'a>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Stream<'a>, A::Error> {
        let mut chunks = Vec::new();
        while let Some(entry) = seq.next_element::<Entry<'a>>()? {
            chunks.extend(entry.0);
        }
        Ok(Stream(chunks))
    }
    scalars!(Stream::default());
    skip_map!(Stream::default());
}

deserialize_any!(Stream, StreamVisitor);

/// Which payload properties the admission rules of an event type descend into.
#[derive(Clone, Copy)]
enum Slots {
    /// The payload is itself the message (`user/message`).
    Payload,
    /// One message under `message`.
    Message,
    /// A message array under the named key.
    Messages(&'static str),
    /// No message slot.
    None,
}

/// A row payload decoded for admission.
pub(crate) struct Payload<'a> {
    /// The raw `data` value.
    pub raw: Raw<'a>,
    /// The payload's properties when it is an object. Properties decoded into
    /// [`Payload::messages`] or [`Payload::chunks`] are absent here.
    pub data: Option<Obj<'a>>,
    /// The interpreted message slots of the event type, in payload order.
    pub messages: Vec<Message<'a>>,
    /// The `chunk` entries of an assistant stream whose `chunk` is an object.
    pub chunks: Vec<Chunk<'a>>,
}

type Decoded<'a> = (Obj<'a>, Vec<Message<'a>>, Vec<Chunk<'a>>);

struct PayloadSeed<'a> {
    slots: Slots,
    stream: bool,
    lifetime: PhantomData<&'a ()>,
}

impl<'de: 'a, 'a> DeserializeSeed<'de> for PayloadSeed<'a> {
    type Value = Decoded<'a>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Decoded<'a>, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de: 'a, 'a> Visitor<'de> for PayloadSeed<'a> {
    type Value = Decoded<'a>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a payload object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Decoded<'a>, A::Error> {
        if let Slots::Payload = self.slots {
            let (obj, content) = visit_with_blocks(map)?;
            return Ok((obj.clone(), vec![Message { obj: Some(obj), content }], Vec::new()));
        }
        let mut entries = Vec::new();
        let mut messages = Vec::new();
        let mut chunks = Vec::new();
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match (self.slots, key.as_ref()) {
                (Slots::Message, "message") => messages = vec![map.next_value::<Message<'a>>()?],
                (Slots::Messages(name), other) if other == name => messages = map.next_value::<Messages<'a>>()?.0,
                (_, "stream") if self.stream => chunks = map.next_value::<Stream<'a>>()?.0,
                _ => entries.push((key, map.next_value::<Raw<'a>>()?)),
            }
        }
        Ok((Obj::from_entries(entries), messages, chunks))
    }
}

impl<'a> Payload<'a> {
    /// Decode the slots that the admission rules of `event_type` read.
    /// @param event_type - the row type.
    /// @param raw - the raw `data` value, already parsed as JSON by the row scanner.
    /// @returns the decoded payload.
    pub fn new(event_type: &str, raw: Raw<'a>) -> Self {
        let slots = match event_type {
            "user/message" => Slots::Payload,
            "developer/message" | "system/message" | "assistant/message" | "tool/result" | "team/message/queued" => Slots::Message,
            "agent/inbox/spliced" => Slots::Messages("inserted"),
            "session/title-llm-request" => Slots::Messages("messages"),
            _ => Slots::None,
        };
        let stream = matches!(event_type, "assistant/message" | "assistant/attempt");
        let decoded = match raw.0 {
            Some(text) if raw.is_object() => {
                let mut deserializer = sonic_rs::Deserializer::from_str(text);
                let seed = PayloadSeed { slots, stream, lifetime: PhantomData };
                crate::json::with_input(text, || seed.deserialize(&mut deserializer)).ok()
            }
            _ => None,
        };
        match decoded {
            Some((data, messages, chunks)) => Payload { raw, data: Some(data), messages, chunks },
            None => Payload { raw, data: None, messages: Vec::new(), chunks: Vec::new() },
        }
    }

    /// Read one own property of the payload that is not a decoded slot.
    /// @param key - property name.
    /// @returns the property, or an absent value when the payload is not an object or lacks it.
    pub fn get(&self, key: &str) -> Raw<'a> {
        self.data.as_ref().map_or(Raw(None), |data| data.get(key))
    }

    /// The single message slot of a one-message event type.
    /// @returns the slot; an absent message for other types or an absent `message`.
    pub fn message(&self) -> &Message<'a> {
        static ABSENT: Message<'static> = Message { obj: None, content: Blocks { is_array: false, members: Vec::new() } };
        self.messages.first().unwrap_or(&ABSENT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_slots_chunks_and_last_duplicates_in_one_pass() {
        let data = r#"{"turn":1,"message":{"role":"x","content":[{"type":"a"},2],"role":"assistant"},"stream":[{"type":"chunk","chunk":{"type":"block-end","block":{"type":"b"}}},{"type":"other","chunk":{}},{"type":"chunk","chunk":3},4]}"#;
        let payload = Payload::new("assistant/message", Raw(Some(data)));
        assert_eq!(payload.get("turn").0, Some("1"));
        assert!(!payload.get("message").is_present());
        let message = payload.message();
        assert!(message.get("role").is_str("assistant"));
        assert!(message.content.is_array);
        assert!(message.content.members[0].get("type").is_str("a"));
        assert!(message.content.members[1].obj.is_none());
        assert_eq!(payload.chunks.len(), 1);
        assert!(payload.chunks[0].block.get("type").is_str("b"));
    }

    #[test]
    fn non_object_slots_read_as_absent() {
        let payload = Payload::new("agent/inbox/spliced", Raw(Some(r#"{"inserted":[1,{"content":"x"}]}"#)));
        assert_eq!(payload.messages.len(), 2);
        assert!(!payload.messages[0].is_object());
        assert!(payload.messages[1].is_object() && !payload.messages[1].content.is_array);
        assert!(Payload::new("user/message", Raw(Some("[]"))).data.is_none());
        assert!(!Payload::new("tool/result", Raw(Some("{}"))).message().is_object());
    }
}
