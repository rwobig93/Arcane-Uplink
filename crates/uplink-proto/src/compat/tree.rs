//! A value as serde describes it, with structs told apart from maps.
//!
//! On the wire a struct, a map and an enum variant with content are all
//! MessagePack maps. Encoding a typed value into a [`Node`] keeps the
//! difference, and also the names of fields the type left out because they are
//! at their default. A `Node` read back from the wire only has maps.

use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{self, Serialize, SerializeMap, SerializeSeq, Serializer};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Node {
    Nil,
    Bool(bool),
    Int(i128),
    Float(f64),
    Str(String),
    Bytes(Vec<u8>),
    /// A list whose items can come and go.
    Seq(Vec<Node>),
    /// Items that belong to fixed positions.
    Tuple(Vec<Node>),
    Map(Vec<(Node, Node)>),
    Struct {
        fields: Vec<(&'static str, Node)>,
        left_out: Vec<&'static str>,
    },
    /// An enum variant with content; one without is a [`Node::Str`].
    Variant(&'static str, Box<Node>),
}

impl Node {
    pub fn of<T: Serialize + ?Sized>(value: &T) -> Result<Self, Unsupported> {
        value.serialize(TreeSerializer)
    }

    /// Calls `each` with the name of every field left out anywhere inside.
    pub fn for_each_left_out(&self, each: &mut impl FnMut(&'static str)) {
        match self {
            Node::Seq(items) | Node::Tuple(items) => {
                items.iter().for_each(|item| item.for_each_left_out(each));
            }
            Node::Map(entries) => entries
                .iter()
                .for_each(|(_, value)| value.for_each_left_out(each)),
            Node::Struct { fields, left_out } => {
                left_out.iter().for_each(|name| each(name));
                fields
                    .iter()
                    .for_each(|(_, value)| value.for_each_left_out(each));
            }
            Node::Variant(_, content) => content.for_each_left_out(each),
            _ => {}
        }
    }
}

/// Why a value has no [`Node`].
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Unsupported(String);

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unsupported {}

impl ser::Error for Unsupported {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self(message.to_string())
    }
}

struct TreeSerializer;

impl Serializer for TreeSerializer {
    type Ok = Node;
    type Error = Unsupported;
    type SerializeSeq = Items;
    type SerializeTuple = Items;
    type SerializeTupleStruct = Items;
    type SerializeTupleVariant = Items;
    type SerializeMap = Entries;
    type SerializeStruct = Fields;
    type SerializeStructVariant = Fields;

    /// Like the wire format, so that types with two encodings match it.
    fn is_human_readable(&self) -> bool {
        false
    }

    fn serialize_bool(self, value: bool) -> Result<Node, Unsupported> {
        Ok(Node::Bool(value))
    }

    fn serialize_i8(self, value: i8) -> Result<Node, Unsupported> {
        Ok(Node::Int(value.into()))
    }

    fn serialize_i16(self, value: i16) -> Result<Node, Unsupported> {
        Ok(Node::Int(value.into()))
    }

    fn serialize_i32(self, value: i32) -> Result<Node, Unsupported> {
        Ok(Node::Int(value.into()))
    }

    fn serialize_i64(self, value: i64) -> Result<Node, Unsupported> {
        Ok(Node::Int(value.into()))
    }

    fn serialize_u8(self, value: u8) -> Result<Node, Unsupported> {
        Ok(Node::Int(value.into()))
    }

    fn serialize_u16(self, value: u16) -> Result<Node, Unsupported> {
        Ok(Node::Int(value.into()))
    }

    fn serialize_u32(self, value: u32) -> Result<Node, Unsupported> {
        Ok(Node::Int(value.into()))
    }

    fn serialize_u64(self, value: u64) -> Result<Node, Unsupported> {
        Ok(Node::Int(value.into()))
    }

    fn serialize_f32(self, value: f32) -> Result<Node, Unsupported> {
        Ok(Node::Float(value.into()))
    }

    fn serialize_f64(self, value: f64) -> Result<Node, Unsupported> {
        Ok(Node::Float(value))
    }

    fn serialize_char(self, value: char) -> Result<Node, Unsupported> {
        Ok(Node::Str(value.into()))
    }

    fn serialize_str(self, value: &str) -> Result<Node, Unsupported> {
        Ok(Node::Str(value.into()))
    }

    fn serialize_bytes(self, value: &[u8]) -> Result<Node, Unsupported> {
        Ok(Node::Bytes(value.into()))
    }

    fn serialize_none(self) -> Result<Node, Unsupported> {
        Ok(Node::Nil)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Node, Unsupported> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<Node, Unsupported> {
        Ok(Node::Nil)
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<Node, Unsupported> {
        Ok(Node::Nil)
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
    ) -> Result<Node, Unsupported> {
        Ok(Node::Str(variant.into()))
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<Node, Unsupported> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Node, Unsupported> {
        Ok(Node::Variant(variant, Box::new(value.serialize(self)?)))
    }

    fn serialize_seq(self, _len: Option<usize>) -> Result<Items, Unsupported> {
        Ok(Items::new(None, false))
    }

    fn serialize_tuple(self, _len: usize) -> Result<Items, Unsupported> {
        Ok(Items::new(None, true))
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<Items, Unsupported> {
        Ok(Items::new(None, true))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<Items, Unsupported> {
        Ok(Items::new(Some(variant), true))
    }

    fn serialize_map(self, _len: Option<usize>) -> Result<Entries, Unsupported> {
        Ok(Entries::default())
    }

    fn serialize_struct(self, _name: &'static str, _len: usize) -> Result<Fields, Unsupported> {
        Ok(Fields::default())
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<Fields, Unsupported> {
        Ok(Fields {
            variant: Some(variant),
            ..Fields::default()
        })
    }
}

fn in_variant(variant: Option<&'static str>, content: Node) -> Node {
    match variant {
        Some(name) => Node::Variant(name, Box::new(content)),
        None => content,
    }
}

struct Items {
    variant: Option<&'static str>,
    fixed: bool,
    items: Vec<Node>,
}

impl Items {
    fn new(variant: Option<&'static str>, fixed: bool) -> Self {
        Self {
            variant,
            fixed,
            items: Vec::new(),
        }
    }

    fn push<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Unsupported> {
        self.items.push(Node::of(value)?);
        Ok(())
    }

    fn finish(self) -> Result<Node, Unsupported> {
        let content = if self.fixed {
            Node::Tuple(self.items)
        } else {
            Node::Seq(self.items)
        };
        Ok(in_variant(self.variant, content))
    }
}

impl SerializeSeq for Items {
    type Ok = Node;
    type Error = Unsupported;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Unsupported> {
        self.push(value)
    }

    fn end(self) -> Result<Node, Unsupported> {
        self.finish()
    }
}

impl ser::SerializeTuple for Items {
    type Ok = Node;
    type Error = Unsupported;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Unsupported> {
        self.push(value)
    }

    fn end(self) -> Result<Node, Unsupported> {
        self.finish()
    }
}

impl ser::SerializeTupleStruct for Items {
    type Ok = Node;
    type Error = Unsupported;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Unsupported> {
        self.push(value)
    }

    fn end(self) -> Result<Node, Unsupported> {
        self.finish()
    }
}

impl ser::SerializeTupleVariant for Items {
    type Ok = Node;
    type Error = Unsupported;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Unsupported> {
        self.push(value)
    }

    fn end(self) -> Result<Node, Unsupported> {
        self.finish()
    }
}

#[derive(Default)]
struct Entries {
    key: Option<Node>,
    entries: Vec<(Node, Node)>,
}

impl SerializeMap for Entries {
    type Ok = Node;
    type Error = Unsupported;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Unsupported> {
        self.key = Some(Node::of(key)?);
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Unsupported> {
        let key = self
            .key
            .take()
            .ok_or_else(|| ser::Error::custom("a map value without its key"))?;
        self.entries.push((key, Node::of(value)?));
        Ok(())
    }

    fn end(self) -> Result<Node, Unsupported> {
        Ok(Node::Map(self.entries))
    }
}

#[derive(Default)]
struct Fields {
    variant: Option<&'static str>,
    fields: Vec<(&'static str, Node)>,
    left_out: Vec<&'static str>,
}

impl Fields {
    fn push<T: Serialize + ?Sized>(
        &mut self,
        name: &'static str,
        value: &T,
    ) -> Result<(), Unsupported> {
        self.fields.push((name, Node::of(value)?));
        Ok(())
    }

    fn finish(self) -> Result<Node, Unsupported> {
        let content = Node::Struct {
            fields: self.fields,
            left_out: self.left_out,
        };
        Ok(in_variant(self.variant, content))
    }
}

impl ser::SerializeStruct for Fields {
    type Ok = Node;
    type Error = Unsupported;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        name: &'static str,
        value: &T,
    ) -> Result<(), Unsupported> {
        self.push(name, value)
    }

    fn skip_field(&mut self, name: &'static str) -> Result<(), Unsupported> {
        self.left_out.push(name);
        Ok(())
    }

    fn end(self) -> Result<Node, Unsupported> {
        self.finish()
    }
}

impl ser::SerializeStructVariant for Fields {
    type Ok = Node;
    type Error = Unsupported;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        name: &'static str,
        value: &T,
    ) -> Result<(), Unsupported> {
        self.push(name, value)
    }

    fn skip_field(&mut self, name: &'static str) -> Result<(), Unsupported> {
        self.left_out.push(name);
        Ok(())
    }

    fn end(self) -> Result<Node, Unsupported> {
        self.finish()
    }
}

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Node::Nil => serializer.serialize_unit(),
            Node::Bool(value) => serializer.serialize_bool(*value),
            Node::Int(value) => match (u64::try_from(*value), i64::try_from(*value)) {
                (Ok(value), _) => serializer.serialize_u64(value),
                (_, Ok(value)) => serializer.serialize_i64(value),
                _ => Err(ser::Error::custom("integer out of range")),
            },
            Node::Float(value) => serializer.serialize_f64(*value),
            Node::Str(value) => serializer.serialize_str(value),
            Node::Bytes(value) => serializer.serialize_bytes(value),
            Node::Seq(items) | Node::Tuple(items) => serializer.collect_seq(items),
            Node::Map(entries) => {
                serializer.collect_map(entries.iter().map(|(key, value)| (key, value)))
            }
            Node::Struct { fields, .. } => {
                serializer.collect_map(fields.iter().map(|(name, value)| (name, value)))
            }
            Node::Variant(name, content) => {
                serializer.collect_map(std::iter::once((name, content)))
            }
        }
    }
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NodeVisitor)
    }
}

struct NodeVisitor;

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = Node;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any value")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Node, E> {
        Ok(Node::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Node, E> {
        Ok(Node::Int(value.into()))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Node, E> {
        Ok(Node::Int(value.into()))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Node, E> {
        Ok(Node::Float(value))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Node, E> {
        Ok(Node::Str(value.into()))
    }

    fn visit_bytes<E: de::Error>(self, value: &[u8]) -> Result<Node, E> {
        Ok(Node::Bytes(value.into()))
    }

    fn visit_none<E: de::Error>(self) -> Result<Node, E> {
        Ok(Node::Nil)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Node, E> {
        Ok(Node::Nil)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Node, D::Error> {
        Node::deserialize(deserializer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Node::Seq(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node, A::Error> {
        let mut entries = Vec::new();
        while let Some(entry) = map.next_entry()? {
            entries.push(entry);
        }
        Ok(Node::Map(entries))
    }
}
