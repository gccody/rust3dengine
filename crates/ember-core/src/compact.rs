//! Compact serialization: values with their default fields left out.
//!
//! Scene and prefab files are read by people and diffed by version control.
//! Writing every field of every component turns a 200-line hand-authored
//! scene into 1,100 lines of noise the first time the editor saves it, and
//! makes every later diff harder to review. Since every component struct is
//! `#[serde(default)]`, a field equal to its default carries no information:
//! this module removes those fields before the document is written.
//!
//! It works for any `Serialize` type without per-type code: a value is first
//! *captured* into a [`Node`] tree that records the exact serde calls (struct
//! and field names, enum variants, tuples), the type's `Default` is captured
//! the same way, fields equal to the default are pruned, and the tree is then
//! *replayed* into the real serializer (RON). Because pruning can only be
//! trusted if reading the result back yields the same value, [`compact`]
//! verifies every pruned value by a round trip through RON and falls back to
//! less pruning (and finally to the full value) when a type would not
//! restore an omitted field to the same value — for example an enum variant
//! whose fields have no defaults, or a nested struct whose own `Default`
//! differs from the default of the field that holds it.

use serde::de::DeserializeOwned;
use serde::ser::{self, Serialize, Serializer};

/// A captured serde value. Names are the `&'static str`s serde passes to the
/// serializer, so replaying a node produces byte-identical output to
/// serializing the original value (minus pruned fields).
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// `bool`.
    Bool(bool),
    /// Any signed integer.
    I64(i64),
    /// Any unsigned integer.
    U64(u64),
    /// `i128`.
    I128(i128),
    /// `u128`.
    U128(u128),
    /// `f32`.
    F32(f32),
    /// `f64`.
    F64(f64),
    /// `char`.
    Char(char),
    /// A string.
    Str(String),
    /// A byte buffer.
    Bytes(Vec<u8>),
    /// `Option::None`.
    None,
    /// `Option::Some`.
    Some(Box<Node>),
    /// `()`.
    Unit,
    /// A unit struct.
    UnitStruct(&'static str),
    /// A unit enum variant.
    UnitVariant(&'static str, u32, &'static str),
    /// A newtype struct.
    NewtypeStruct(&'static str, Box<Node>),
    /// A newtype enum variant.
    NewtypeVariant(&'static str, u32, &'static str, Box<Node>),
    /// A sequence.
    Seq(Vec<Node>),
    /// A tuple.
    Tuple(Vec<Node>),
    /// A tuple struct.
    TupleStruct(&'static str, Vec<Node>),
    /// A tuple enum variant.
    TupleVariant(&'static str, u32, &'static str, Vec<Node>),
    /// A map, in serialization order.
    Map(Vec<(Node, Node)>),
    /// A struct with its (non-skipped) fields in declaration order.
    Struct(&'static str, Vec<(&'static str, Node)>),
    /// A struct enum variant.
    StructVariant(&'static str, u32, &'static str, Vec<(&'static str, Node)>),
}

/// Error raised while capturing a value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct CaptureError(pub String);

impl ser::Error for CaptureError {
    fn custom<T: std::fmt::Display>(msg: T) -> Self {
        CaptureError(msg.to_string())
    }
}

/// Captures `value` into a [`Node`].
pub fn capture<T: Serialize + ?Sized>(value: &T) -> Result<Node, CaptureError> {
    value.serialize(Capture)
}

/// How aggressively [`compact`] prunes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Depth {
    /// Prune top-level struct fields and, recursively, fields of nested
    /// structs that are kept.
    Deep,
    /// Prune top-level struct fields only.
    Shallow,
}

/// Captures `value` with every struct field equal to the type's default
/// removed, verified to read back as `value` (see the module docs).
///
/// Returns the node to serialize; when no pruning reads back correctly this
/// is the full value.
pub fn compact<T>(value: &T) -> Result<Node, CaptureError>
where
    T: Serialize + DeserializeOwned + PartialEq + Default,
{
    let full = capture(value)?;
    let default = capture(&T::default())?;
    for depth in [Depth::Deep, Depth::Shallow] {
        let pruned = prune(&full, &default, depth);
        if pruned == full {
            return Ok(full);
        }
        if reads_back_as(&pruned, value) {
            return Ok(pruned);
        }
    }
    Ok(full)
}

/// Prunes `value` against `default` without verification. Callers that
/// cannot verify (no `DeserializeOwned` at hand) must only use this on types
/// known to be `#[serde(default)]` all the way down.
fn prune(value: &Node, default: &Node, depth: Depth) -> Node {
    match (value, default) {
        (Node::Struct(name, fields), Node::Struct(dname, dfields)) if name == dname => {
            let kept = fields
                .iter()
                .filter_map(|(k, v)| {
                    let d = dfields.iter().find(|(dk, _)| dk == k).map(|(_, d)| d);
                    match d {
                        Some(d) if d == v => None,
                        Some(d) if depth == Depth::Deep => Some((*k, prune(v, d, depth))),
                        _ => Some((*k, v.clone())),
                    }
                })
                .collect();
            Node::Struct(name, kept)
        }
        _ => value.clone(),
    }
}

/// Serializes `node` to RON and reads it back as a `T`.
fn reads_back_as<T: DeserializeOwned + PartialEq>(node: &Node, expected: &T) -> bool {
    let options =
        ron::Options::default().with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
    let Ok(text) = options.to_string(node) else {
        return false;
    };
    options
        .from_str::<T>(&text)
        .is_ok_and(|back| &back == expected)
}

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use ser::{
            SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
            SerializeTupleStruct, SerializeTupleVariant,
        };
        match self {
            Node::Bool(v) => s.serialize_bool(*v),
            Node::I64(v) => s.serialize_i64(*v),
            Node::U64(v) => s.serialize_u64(*v),
            Node::I128(v) => s.serialize_i128(*v),
            Node::U128(v) => s.serialize_u128(*v),
            Node::F32(v) => s.serialize_f32(*v),
            Node::F64(v) => s.serialize_f64(*v),
            Node::Char(v) => s.serialize_char(*v),
            Node::Str(v) => s.serialize_str(v),
            Node::Bytes(v) => s.serialize_bytes(v),
            Node::None => s.serialize_none(),
            Node::Some(v) => s.serialize_some(v.as_ref()),
            Node::Unit => s.serialize_unit(),
            Node::UnitStruct(n) => s.serialize_unit_struct(n),
            Node::UnitVariant(n, i, v) => s.serialize_unit_variant(n, *i, v),
            Node::NewtypeStruct(n, v) => s.serialize_newtype_struct(n, v.as_ref()),
            Node::NewtypeVariant(n, i, var, v) => {
                s.serialize_newtype_variant(n, *i, var, v.as_ref())
            }
            Node::Seq(items) => {
                let mut seq = s.serialize_seq(Some(items.len()))?;
                for i in items {
                    seq.serialize_element(i)?;
                }
                seq.end()
            }
            Node::Tuple(items) => {
                let mut t = s.serialize_tuple(items.len())?;
                for i in items {
                    t.serialize_element(i)?;
                }
                t.end()
            }
            Node::TupleStruct(n, items) => {
                let mut t = s.serialize_tuple_struct(n, items.len())?;
                for i in items {
                    t.serialize_field(i)?;
                }
                t.end()
            }
            Node::TupleVariant(n, idx, var, items) => {
                let mut t = s.serialize_tuple_variant(n, *idx, var, items.len())?;
                for i in items {
                    t.serialize_field(i)?;
                }
                t.end()
            }
            Node::Map(entries) => {
                let mut m = s.serialize_map(Some(entries.len()))?;
                for (k, v) in entries {
                    m.serialize_entry(k, v)?;
                }
                m.end()
            }
            Node::Struct(n, fields) => {
                let mut st = s.serialize_struct(n, fields.len())?;
                for (k, v) in fields {
                    st.serialize_field(k, v)?;
                }
                st.end()
            }
            Node::StructVariant(n, idx, var, fields) => {
                let mut st = s.serialize_struct_variant(n, *idx, var, fields.len())?;
                for (k, v) in fields {
                    st.serialize_field(k, v)?;
                }
                st.end()
            }
        }
    }
}

/// The capturing serializer.
struct Capture;

/// Collects sequence-like elements.
struct SeqCapture {
    kind: SeqKind,
    items: Vec<Node>,
}

enum SeqKind {
    Seq,
    Tuple,
    TupleStruct(&'static str),
    TupleVariant(&'static str, u32, &'static str),
}

/// Collects map entries.
struct MapCapture {
    entries: Vec<(Node, Node)>,
    key: Option<Node>,
}

/// Collects struct fields.
struct StructCapture {
    variant: Option<(&'static str, u32, &'static str)>,
    name: &'static str,
    fields: Vec<(&'static str, Node)>,
}

impl Serializer for Capture {
    type Ok = Node;
    type Error = CaptureError;
    type SerializeSeq = SeqCapture;
    type SerializeTuple = SeqCapture;
    type SerializeTupleStruct = SeqCapture;
    type SerializeTupleVariant = SeqCapture;
    type SerializeMap = MapCapture;
    type SerializeStruct = StructCapture;
    type SerializeStructVariant = StructCapture;

    fn serialize_bool(self, v: bool) -> Result<Node, CaptureError> {
        Ok(Node::Bool(v))
    }
    fn serialize_i8(self, v: i8) -> Result<Node, CaptureError> {
        Ok(Node::I64(v.into()))
    }
    fn serialize_i16(self, v: i16) -> Result<Node, CaptureError> {
        Ok(Node::I64(v.into()))
    }
    fn serialize_i32(self, v: i32) -> Result<Node, CaptureError> {
        Ok(Node::I64(v.into()))
    }
    fn serialize_i64(self, v: i64) -> Result<Node, CaptureError> {
        Ok(Node::I64(v))
    }
    fn serialize_i128(self, v: i128) -> Result<Node, CaptureError> {
        Ok(Node::I128(v))
    }
    fn serialize_u8(self, v: u8) -> Result<Node, CaptureError> {
        Ok(Node::U64(v.into()))
    }
    fn serialize_u16(self, v: u16) -> Result<Node, CaptureError> {
        Ok(Node::U64(v.into()))
    }
    fn serialize_u32(self, v: u32) -> Result<Node, CaptureError> {
        Ok(Node::U64(v.into()))
    }
    fn serialize_u64(self, v: u64) -> Result<Node, CaptureError> {
        Ok(Node::U64(v))
    }
    fn serialize_u128(self, v: u128) -> Result<Node, CaptureError> {
        Ok(Node::U128(v))
    }
    fn serialize_f32(self, v: f32) -> Result<Node, CaptureError> {
        Ok(Node::F32(v))
    }
    fn serialize_f64(self, v: f64) -> Result<Node, CaptureError> {
        Ok(Node::F64(v))
    }
    fn serialize_char(self, v: char) -> Result<Node, CaptureError> {
        Ok(Node::Char(v))
    }
    fn serialize_str(self, v: &str) -> Result<Node, CaptureError> {
        Ok(Node::Str(v.to_string()))
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<Node, CaptureError> {
        Ok(Node::Bytes(v.to_vec()))
    }
    fn serialize_none(self) -> Result<Node, CaptureError> {
        Ok(Node::None)
    }
    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Node, CaptureError> {
        Ok(Node::Some(Box::new(value.serialize(Capture)?)))
    }
    fn serialize_unit(self) -> Result<Node, CaptureError> {
        Ok(Node::Unit)
    }
    fn serialize_unit_struct(self, name: &'static str) -> Result<Node, CaptureError> {
        Ok(Node::UnitStruct(name))
    }
    fn serialize_unit_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
    ) -> Result<Node, CaptureError> {
        Ok(Node::UnitVariant(name, index, variant))
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<Node, CaptureError> {
        Ok(Node::NewtypeStruct(
            name,
            Box::new(value.serialize(Capture)?),
        ))
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Node, CaptureError> {
        Ok(Node::NewtypeVariant(
            name,
            index,
            variant,
            Box::new(value.serialize(Capture)?),
        ))
    }
    fn serialize_seq(self, len: Option<usize>) -> Result<SeqCapture, CaptureError> {
        Ok(SeqCapture {
            kind: SeqKind::Seq,
            items: Vec::with_capacity(len.unwrap_or(0)),
        })
    }
    fn serialize_tuple(self, len: usize) -> Result<SeqCapture, CaptureError> {
        Ok(SeqCapture {
            kind: SeqKind::Tuple,
            items: Vec::with_capacity(len),
        })
    }
    fn serialize_tuple_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<SeqCapture, CaptureError> {
        Ok(SeqCapture {
            kind: SeqKind::TupleStruct(name),
            items: Vec::with_capacity(len),
        })
    }
    fn serialize_tuple_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<SeqCapture, CaptureError> {
        Ok(SeqCapture {
            kind: SeqKind::TupleVariant(name, index, variant),
            items: Vec::with_capacity(len),
        })
    }
    fn serialize_map(self, len: Option<usize>) -> Result<MapCapture, CaptureError> {
        Ok(MapCapture {
            entries: Vec::with_capacity(len.unwrap_or(0)),
            key: None,
        })
    }
    fn serialize_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<StructCapture, CaptureError> {
        Ok(StructCapture {
            variant: None,
            name,
            fields: Vec::with_capacity(len),
        })
    }
    fn serialize_struct_variant(
        self,
        name: &'static str,
        index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<StructCapture, CaptureError> {
        Ok(StructCapture {
            variant: Some((name, index, variant)),
            name,
            fields: Vec::with_capacity(len),
        })
    }
}

impl SeqCapture {
    fn push<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), CaptureError> {
        self.items.push(value.serialize(Capture)?);
        Ok(())
    }

    fn finish(self) -> Node {
        match self.kind {
            SeqKind::Seq => Node::Seq(self.items),
            SeqKind::Tuple => Node::Tuple(self.items),
            SeqKind::TupleStruct(n) => Node::TupleStruct(n, self.items),
            SeqKind::TupleVariant(n, i, v) => Node::TupleVariant(n, i, v, self.items),
        }
    }
}

impl ser::SerializeSeq for SeqCapture {
    type Ok = Node;
    type Error = CaptureError;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), CaptureError> {
        self.push(value)
    }
    fn end(self) -> Result<Node, CaptureError> {
        Ok(self.finish())
    }
}

impl ser::SerializeTuple for SeqCapture {
    type Ok = Node;
    type Error = CaptureError;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), CaptureError> {
        self.push(value)
    }
    fn end(self) -> Result<Node, CaptureError> {
        Ok(self.finish())
    }
}

impl ser::SerializeTupleStruct for SeqCapture {
    type Ok = Node;
    type Error = CaptureError;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), CaptureError> {
        self.push(value)
    }
    fn end(self) -> Result<Node, CaptureError> {
        Ok(self.finish())
    }
}

impl ser::SerializeTupleVariant for SeqCapture {
    type Ok = Node;
    type Error = CaptureError;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), CaptureError> {
        self.push(value)
    }
    fn end(self) -> Result<Node, CaptureError> {
        Ok(self.finish())
    }
}

impl ser::SerializeMap for MapCapture {
    type Ok = Node;
    type Error = CaptureError;
    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), CaptureError> {
        self.key = Some(key.serialize(Capture)?);
        Ok(())
    }
    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), CaptureError> {
        let key = self
            .key
            .take()
            .ok_or_else(|| CaptureError("map value without a key".into()))?;
        self.entries.push((key, value.serialize(Capture)?));
        Ok(())
    }
    fn end(self) -> Result<Node, CaptureError> {
        Ok(Node::Map(self.entries))
    }
}

impl ser::SerializeStruct for StructCapture {
    type Ok = Node;
    type Error = CaptureError;
    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), CaptureError> {
        self.fields.push((key, value.serialize(Capture)?));
        Ok(())
    }
    fn end(self) -> Result<Node, CaptureError> {
        Ok(match self.variant {
            Some((n, i, v)) => Node::StructVariant(n, i, v, self.fields),
            None => Node::Struct(self.name, self.fields),
        })
    }
}

impl ser::SerializeStructVariant for StructCapture {
    type Ok = Node;
    type Error = CaptureError;
    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), CaptureError> {
        ser::SerializeStruct::serialize_field(self, key, value)
    }
    fn end(self) -> Result<Node, CaptureError> {
        ser::SerializeStruct::end(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::*;
    use glam::{Vec3, Vec4};
    use serde::{Deserialize, Serialize};

    fn ron(node: &Node) -> String {
        ron::to_string(node).unwrap()
    }

    #[test]
    fn replay_matches_direct_serialization() {
        let mr = MeshRenderer {
            material: Material {
                base_color_texture: Some("t.png".into()),
                alpha_mode: AlphaMode::Mask(0.3),
                ..Material::default()
            },
            ..MeshRenderer::primitive(Primitive::Sphere, Material::default())
        };
        let c = Collider {
            shape: ColliderShape::Capsule {
                half_height: 1.0,
                radius: 0.5,
            },
            ..Collider::default()
        };
        let mut s = Script::new("a.spk");
        s.fields.insert("x".into(), FieldValue::Vec3(Vec3::X));
        assert_eq!(ron(&capture(&mr).unwrap()), ron::to_string(&mr).unwrap());
        assert_eq!(ron(&capture(&c).unwrap()), ron::to_string(&c).unwrap());
        assert_eq!(ron(&capture(&s).unwrap()), ron::to_string(&s).unwrap());
        assert_eq!(
            ron(&capture(&Name("n".into())).unwrap()),
            ron::to_string(&Name("n".into())).unwrap()
        );
    }

    #[test]
    fn defaults_are_omitted_and_values_read_back() {
        let t = Transform::from_translation(Vec3::new(1.0, 2.0, 3.0));
        let text = ron(&compact(&t).unwrap());
        assert_eq!(text, "(translation:(1.0,2.0,3.0))");
        assert_eq!(ron::from_str::<Transform>(&text).unwrap(), t);

        // Nested structs prune against the outer default.
        let mr = MeshRenderer::primitive(
            Primitive::Plane,
            Material {
                base_color: Vec4::new(0.5, 0.5, 0.5, 1.0),
                ..Material::default()
            },
        );
        let text = ron(&compact(&mr).unwrap());
        assert_eq!(
            text,
            "(mesh:Primitive(Plane),material:(base_color:(0.5,0.5,0.5,1.0)))"
        );
        assert_eq!(ron::from_str::<MeshRenderer>(&text).unwrap(), mr);

        // A value equal to its default becomes an empty struct.
        let text = ron(&compact(&AudioListener::default()).unwrap());
        assert_eq!(text, "()");
        assert_eq!(
            ron::from_str::<AudioListener>(&text).unwrap(),
            AudioListener::default()
        );
    }

    #[test]
    fn enum_struct_variants_keep_their_fields() {
        let c = Collider {
            shape: ColliderShape::Box {
                half_extents: Vec3::splat(0.5),
            },
            friction: 0.9,
            ..Collider::default()
        };
        let text = ron(&compact(&c).unwrap());
        assert_eq!(text, "(friction:0.9)");
        let c2 = Collider {
            shape: ColliderShape::Sphere { radius: 2.0 },
            ..Collider::default()
        };
        let text = ron(&compact(&c2).unwrap());
        assert_eq!(text, "(shape:Sphere(radius:2.0))");
        assert_eq!(ron::from_str::<Collider>(&text).unwrap(), c2);
    }

    /// A struct whose nested field default differs from the nested type's
    /// own default: deep pruning would lose data and must be rejected by the
    /// round-trip check.
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    struct Inner {
        a: i32,
        b: i32,
    }
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    struct Outer {
        inner: Inner,
        c: i32,
    }
    impl Default for Outer {
        fn default() -> Self {
            Self {
                inner: Inner { a: 5, b: 0 },
                c: 0,
            }
        }
    }

    #[test]
    fn unsafe_deep_pruning_falls_back() {
        let v = Outer {
            inner: Inner { a: 5, b: 1 },
            c: 0,
        };
        let text = ron(&compact(&v).unwrap());
        assert_eq!(ron::from_str::<Outer>(&text).unwrap(), v, "{text}");
        assert_eq!(text, "(inner:(a:5,b:1))");
    }

    /// A struct without `#[serde(default)]`: nothing may be omitted.
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    struct Strict {
        a: i32,
        b: i32,
    }

    #[test]
    fn structs_without_defaults_are_written_in_full() {
        let v = Strict { a: 0, b: 2 };
        let text = ron(&compact(&v).unwrap());
        assert_eq!(text, "(a:0,b:2)");
    }
}
