//! The Spark static type system.

use std::fmt;

/// A Spark type.
///
/// Scalars, vectors, quaternions and entity handles are *value types* stored
/// inline in a VM register. `str` and arrays are reference-counted heap
/// values (see [`Value`](crate::Value)).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    /// No value (`unit`); the return type of functions without `-> T`.
    Unit,
    /// `bool`
    Bool,
    /// `int` — 64-bit signed integer.
    Int,
    /// `float` — 64-bit IEEE-754 float.
    Float,
    /// `str` — immutable UTF-8 string.
    Str,
    /// `vec2` — two `f32` components.
    Vec2,
    /// `vec3` — three `f32` components.
    Vec3,
    /// `quat` — rotation quaternion of four `f32` components.
    Quat,
    /// `entity` — opaque 64-bit handle owned by the host.
    Entity,
    /// `[T]` — growable array with reference semantics.
    Array(Box<Type>),
}

impl Type {
    /// Convenience constructor for `[elem]`.
    #[must_use]
    pub fn array(elem: Type) -> Type {
        Type::Array(Box::new(elem))
    }

    /// Resolves a named (non-array) type as written in source.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Type> {
        Some(match name {
            "unit" => Type::Unit,
            "bool" => Type::Bool,
            "int" => Type::Int,
            "float" => Type::Float,
            "str" => Type::Str,
            "vec2" => Type::Vec2,
            "vec3" => Type::Vec3,
            "quat" => Type::Quat,
            "entity" => Type::Entity,
            _ => return None,
        })
    }

    /// Returns `true` for `int` and `float`.
    #[must_use]
    pub fn is_numeric(&self) -> bool {
        matches!(self, Type::Int | Type::Float)
    }

    /// Returns `true` if values of this type are reference counted
    /// (`str` and arrays).
    #[must_use]
    pub fn is_heap(&self) -> bool {
        matches!(self, Type::Str | Type::Array(_))
    }

    /// Returns `true` for types whose values have `x`/`y`/... components.
    #[must_use]
    pub fn component_count(&self) -> Option<u8> {
        match self {
            Type::Vec2 => Some(2),
            Type::Vec3 => Some(3),
            Type::Quat => Some(4),
            _ => None,
        }
    }

    /// Returns the element type of an array type.
    #[must_use]
    pub fn element(&self) -> Option<&Type> {
        match self {
            Type::Array(e) => Some(e),
            _ => None,
        }
    }

    /// Returns `true` if the type can be used for an `export var`.
    #[must_use]
    pub fn is_exportable(&self) -> bool {
        matches!(
            self,
            Type::Bool
                | Type::Int
                | Type::Float
                | Type::Str
                | Type::Vec2
                | Type::Vec3
                | Type::Quat
                | Type::Entity
        )
    }

    /// The zero/default value of the type: `0`, `0.0`, `false`, `""`, zero
    /// vectors, the identity quaternion, the invalid entity, an empty array.
    #[must_use]
    pub fn default_value(&self) -> crate::Value {
        use crate::Value;
        match self {
            Type::Unit => Value::Unit,
            Type::Bool => Value::Bool(false),
            Type::Int => Value::Int(0),
            Type::Float => Value::Float(0.0),
            Type::Str => Value::str(""),
            Type::Vec2 => Value::Vec2(glam::Vec2::ZERO),
            Type::Vec3 => Value::Vec3(glam::Vec3::ZERO),
            Type::Quat => Value::Quat(glam::Quat::IDENTITY),
            Type::Entity => Value::Entity(crate::INVALID_ENTITY),
            Type::Array(_) => Value::array(Vec::new()),
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Unit => f.write_str("unit"),
            Type::Bool => f.write_str("bool"),
            Type::Int => f.write_str("int"),
            Type::Float => f.write_str("float"),
            Type::Str => f.write_str("str"),
            Type::Vec2 => f.write_str("vec2"),
            Type::Vec3 => f.write_str("vec3"),
            Type::Quat => f.write_str("quat"),
            Type::Entity => f.write_str("entity"),
            Type::Array(e) => write!(f, "[{e}]"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for name in [
            "unit", "bool", "int", "float", "str", "vec2", "vec3", "quat", "entity",
        ] {
            assert_eq!(Type::from_name(name).unwrap().to_string(), name);
        }
        assert_eq!(Type::from_name("nope"), None);
        assert_eq!(Type::array(Type::array(Type::Int)).to_string(), "[[int]]");
    }

    #[test]
    fn classification() {
        assert!(Type::Int.is_numeric() && Type::Float.is_numeric());
        assert!(!Type::Vec3.is_numeric());
        assert!(Type::Str.is_heap() && Type::array(Type::Int).is_heap());
        assert!(!Type::Vec3.is_heap());
        assert_eq!(Type::Quat.component_count(), Some(4));
        assert_eq!(Type::Int.component_count(), None);
        assert_eq!(Type::array(Type::Bool).element(), Some(&Type::Bool));
        assert!(Type::Entity.is_exportable());
        assert!(!Type::array(Type::Int).is_exportable());
        assert!(!Type::Unit.is_exportable());
    }

    #[test]
    fn defaults() {
        use crate::Value;
        assert_eq!(Type::Int.default_value(), Value::Int(0));
        assert_eq!(
            Type::Quat.default_value(),
            Value::Quat(glam::Quat::IDENTITY)
        );
        assert_eq!(
            Type::Entity.default_value(),
            Value::Entity(crate::INVALID_ENTITY)
        );
        assert_eq!(Type::Str.default_value(), Value::str(""));
    }
}
