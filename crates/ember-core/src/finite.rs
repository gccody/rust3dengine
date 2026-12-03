//! Finds non-finite floats anywhere in a serialisable value.
//!
//! JSON has no infinity or NaN: `serde_json` writes them as `null`, which
//! then fails to load back as a number. A settings document that accepted
//! one `1e300` (an `f32` infinity) could therefore never be patched over
//! RPC again until the scene was reloaded. Listing the float fields by hand
//! misses the next field someone adds, so validation walks the value
//! through serde instead and reports the dotted path of every float that
//! is not finite ("environment.fog.max_opacity", "environment.sky_tint[1]").

use std::fmt;

use serde::Serialize;
use serde::ser::{self, Impossible};

/// The dotted paths of every non-finite `f32`/`f64` in `value`, in
/// serialisation order (empty when every float is finite).
pub fn non_finite_paths<T: Serialize + ?Sized>(value: &T) -> Vec<String> {
    let mut walk = Walk::default();
    // A failing `Serialize` impl ends the walk early; what was found so far
    // is still reported.
    let _ = value.serialize(Finder { path: &mut walk });
    walk.found
}

/// The dotted path of the first non-finite `f32`/`f64` in `value`, or
/// `None` when every float is finite.
pub fn first_non_finite<T: Serialize + ?Sized>(value: &T) -> Option<String> {
    non_finite_paths(value).into_iter().next()
}

/// The walk's state: the path to the current value and what was found.
#[derive(Default)]
struct Walk {
    path: Vec<String>,
    found: Vec<String>,
}

impl Walk {
    fn push(&mut self, segment: String) {
        self.path.push(segment);
    }

    fn pop(&mut self) {
        self.path.pop();
    }
}

/// Why a walk (or a key name) failed: the value's own `Serialize` failed.
#[derive(Debug)]
struct Stop(String);

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Stop {}

impl ser::Error for Stop {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Stop(msg.to_string())
    }
}

/// Path segments: field names, or `[index]` / `[key]`.
fn join(path: &[String]) -> String {
    let mut out = String::new();
    for seg in path {
        if !out.is_empty() && !seg.starts_with('[') {
            out.push('.');
        }
        out.push_str(seg);
    }
    out
}

struct Finder<'a> {
    path: &'a mut Walk,
}

impl Finder<'_> {
    fn float(self, v: f64) -> Result<(), Stop> {
        if !v.is_finite() {
            let at = join(&self.path.path);
            self.path.found.push(at);
        }
        Ok(())
    }
}

/// Walks one child at `segment`.
fn child<T: Serialize + ?Sized>(path: &mut Walk, segment: String, value: &T) -> Result<(), Stop> {
    path.push(segment);
    let r = value.serialize(Finder { path: &mut *path });
    path.pop();
    r
}

/// The walk inside a sequence, tuple, map or struct.
struct Compound<'a> {
    path: &'a mut Walk,
    index: usize,
    /// Whether a variant name was pushed (popped at the end).
    variant: bool,
    key: String,
}

impl<'a> Compound<'a> {
    fn new(path: &'a mut Walk, variant: Option<&'static str>) -> Self {
        if let Some(v) = variant {
            path.push(v.to_string());
        }
        Self {
            path,
            index: 0,
            variant: variant.is_some(),
            key: String::new(),
        }
    }

    fn element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Stop> {
        let seg = format!("[{}]", self.index);
        self.index += 1;
        child(self.path, seg, value)
    }

    fn finish(self) -> Result<(), Stop> {
        if self.variant {
            self.path.pop();
        }
        Ok(())
    }
}

impl<'a> ser::Serializer for Finder<'a> {
    type Ok = ();
    type Error = Stop;
    type SerializeSeq = Compound<'a>;
    type SerializeTuple = Compound<'a>;
    type SerializeTupleStruct = Compound<'a>;
    type SerializeTupleVariant = Compound<'a>;
    type SerializeMap = Compound<'a>;
    type SerializeStruct = Compound<'a>;
    type SerializeStructVariant = Compound<'a>;

    fn serialize_bool(self, _: bool) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_i8(self, _: i8) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_i16(self, _: i16) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_i32(self, _: i32) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_i64(self, _: i64) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_u8(self, _: u8) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_u16(self, _: u16) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_u32(self, _: u32) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_u64(self, _: u64) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_f32(self, v: f32) -> Result<(), Stop> {
        self.float(f64::from(v))
    }
    fn serialize_f64(self, v: f64) -> Result<(), Stop> {
        self.float(v)
    }
    fn serialize_char(self, _: char) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_str(self, _: &str) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_bytes(self, _: &[u8]) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_none(self) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<(), Stop> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_unit_variant(self, _: &'static str, _: u32, _: &'static str) -> Result<(), Stop> {
        Ok(())
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<(), Stop> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<(), Stop> {
        child(self.path, variant.to_string(), value)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Compound<'a>, Stop> {
        Ok(Compound::new(self.path, None))
    }
    fn serialize_tuple(self, _: usize) -> Result<Compound<'a>, Stop> {
        Ok(Compound::new(self.path, None))
    }
    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Compound<'a>, Stop> {
        Ok(Compound::new(self.path, None))
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Compound<'a>, Stop> {
        Ok(Compound::new(self.path, Some(variant)))
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Compound<'a>, Stop> {
        Ok(Compound::new(self.path, None))
    }
    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Compound<'a>, Stop> {
        Ok(Compound::new(self.path, None))
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Compound<'a>, Stop> {
        Ok(Compound::new(self.path, Some(variant)))
    }
}

impl ser::SerializeSeq for Compound<'_> {
    type Ok = ();
    type Error = Stop;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Stop> {
        self.element(value)
    }
    fn end(self) -> Result<(), Stop> {
        self.finish()
    }
}

impl ser::SerializeTuple for Compound<'_> {
    type Ok = ();
    type Error = Stop;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Stop> {
        self.element(value)
    }
    fn end(self) -> Result<(), Stop> {
        self.finish()
    }
}

impl ser::SerializeTupleStruct for Compound<'_> {
    type Ok = ();
    type Error = Stop;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Stop> {
        self.element(value)
    }
    fn end(self) -> Result<(), Stop> {
        self.finish()
    }
}

impl ser::SerializeTupleVariant for Compound<'_> {
    type Ok = ();
    type Error = Stop;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Stop> {
        self.element(value)
    }
    fn end(self) -> Result<(), Stop> {
        self.finish()
    }
}

impl ser::SerializeMap for Compound<'_> {
    type Ok = ();
    type Error = Stop;
    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Stop> {
        // Keys are named by their text (string keys) or position.
        self.key = key
            .serialize(KeyName)
            .unwrap_or_else(|_| self.index.to_string());
        self.index += 1;
        Ok(())
    }
    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Stop> {
        let seg = format!("[{}]", self.key);
        child(self.path, seg, value)
    }
    fn end(self) -> Result<(), Stop> {
        self.finish()
    }
}

impl ser::SerializeStruct for Compound<'_> {
    type Ok = ();
    type Error = Stop;
    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Stop> {
        child(self.path, key.to_string(), value)
    }
    fn end(self) -> Result<(), Stop> {
        self.finish()
    }
}

impl ser::SerializeStructVariant for Compound<'_> {
    type Ok = ();
    type Error = Stop;
    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Stop> {
        child(self.path, key.to_string(), value)
    }
    fn end(self) -> Result<(), Stop> {
        self.finish()
    }
}

/// Names a map key: strings and integers as text, anything else fails
/// (and the key is named by its position).
struct KeyName;

impl ser::Serializer for KeyName {
    type Ok = String;
    type Error = Stop;
    type SerializeSeq = Impossible<String, Stop>;
    type SerializeTuple = Impossible<String, Stop>;
    type SerializeTupleStruct = Impossible<String, Stop>;
    type SerializeTupleVariant = Impossible<String, Stop>;
    type SerializeMap = Impossible<String, Stop>;
    type SerializeStruct = Impossible<String, Stop>;
    type SerializeStructVariant = Impossible<String, Stop>;

    fn serialize_bool(self, v: bool) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_i8(self, v: i8) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_i16(self, v: i16) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_i32(self, v: i32) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_i64(self, v: i64) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_u8(self, v: u8) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_u16(self, v: u16) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_u32(self, v: u32) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_u64(self, v: u64) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_f32(self, v: f32) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_f64(self, v: f64) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_char(self, v: char) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_str(self, v: &str) -> Result<String, Stop> {
        Ok(v.to_string())
    }
    fn serialize_bytes(self, _: &[u8]) -> Result<String, Stop> {
        Err(Stop("bytes key".into()))
    }
    fn serialize_none(self) -> Result<String, Stop> {
        Err(Stop("none key".into()))
    }
    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<String, Stop> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<String, Stop> {
        Err(Stop("unit key".into()))
    }
    fn serialize_unit_struct(self, name: &'static str) -> Result<String, Stop> {
        Ok(name.to_string())
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<String, Stop> {
        Ok(variant.to_string())
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<String, Stop> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<String, Stop> {
        Err(Stop("compound key".into()))
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Stop> {
        Err(Stop("compound key".into()))
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Stop> {
        Err(Stop("compound key".into()))
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Stop> {
        Err(Stop("compound key".into()))
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Stop> {
        Err(Stop("compound key".into()))
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Stop> {
        Err(Stop("compound key".into()))
    }
    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct, Stop> {
        Err(Stop("compound key".into()))
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Stop> {
        Err(Stop("compound key".into()))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[derive(Serialize)]
    struct Inner {
        a: f32,
        list: Vec<f64>,
    }

    #[derive(Serialize)]
    enum Shape {
        Sphere { radius: f32 },
        Pair(f32, f32),
        Scale(f32),
        Unit,
    }

    #[derive(Serialize)]
    struct Outer {
        n: u32,
        name: String,
        inner: Inner,
        tint: glam::Vec3,
        maybe: Option<f32>,
        shape: Shape,
        map: BTreeMap<String, f32>,
    }

    fn sample() -> Outer {
        Outer {
            n: 3,
            name: "x".into(),
            inner: Inner {
                a: 1.0,
                list: vec![0.0, 2.0],
            },
            tint: glam::Vec3::ONE,
            maybe: Some(1.0),
            shape: Shape::Sphere { radius: 1.0 },
            map: BTreeMap::from([("k".to_string(), 1.0)]),
        }
    }

    #[test]
    fn finite_values_pass() {
        assert_eq!(first_non_finite(&sample()), None);
        let mut s = sample();
        s.shape = Shape::Unit;
        s.maybe = None;
        assert_eq!(first_non_finite(&s), None);
    }

    #[test]
    fn every_kind_of_float_is_found_with_its_path() {
        let cases: [(fn(&mut Outer), &str); 8] = [
            (|s| s.inner.a = f32::INFINITY, "inner.a"),
            (|s| s.inner.list[1] = f64::NAN, "inner.list[1]"),
            (|s| s.tint.y = f32::NEG_INFINITY, "tint[1]"),
            (|s| s.maybe = Some(f32::NAN), "maybe"),
            (
                |s| {
                    s.shape = Shape::Sphere {
                        radius: f32::INFINITY,
                    }
                },
                "shape.Sphere.radius",
            ),
            (|s| s.shape = Shape::Pair(0.0, f32::NAN), "shape.Pair[1]"),
            (|s| s.shape = Shape::Scale(f32::INFINITY), "shape.Scale"),
            (
                |s| {
                    s.map.insert("bad".into(), f32::INFINITY);
                },
                "map[bad]",
            ),
        ];
        for (break_it, path) in cases {
            let mut s = sample();
            break_it(&mut s);
            assert_eq!(first_non_finite(&s).as_deref(), Some(path));
        }
    }

    #[test]
    fn all_non_finite_floats_are_listed_in_order() {
        let mut s = sample();
        s.inner.a = f32::NAN;
        s.tint.z = f32::INFINITY;
        assert_eq!(non_finite_paths(&s), ["inner.a", "tint[2]"]);
    }
}
