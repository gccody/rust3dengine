//! Built-in functions, module functions and methods.
//!
//! Every builtin is identified by a [`Builtin`] variant which the compiler
//! embeds directly in a `CallBuiltin` instruction, so dispatch is a single
//! jump-table `match` with no name lookup. Overloads (e.g. `math.abs` on
//! `int` vs `float`) are resolved at compile time into distinct variants.

use crate::map::KeyRef;
use crate::meter::Meter;
use crate::rng::Rng;
use crate::types::Type;
use crate::value::{Array, INVALID_ENTITY, Value};
use glam::{EulerRot, Mat3, Quat, Vec2, Vec3};
use std::rc::Rc;

/// Maximum number of elements an array may hold.
pub const MAX_ARRAY_LEN: usize = 1 << 24;
/// Maximum length in bytes of a string produced at runtime.
pub const MAX_STRING_LEN: usize = 1 << 24;

/// Names of the built-in modules (`math.sin(x)`, `quat.identity()`, ...).
pub(crate) const BUILTIN_MODULES: &[&str] = &["math", "vec2", "vec3", "quat"];

/// Names of the built-in free functions.
pub(crate) const BUILTIN_FUNCTIONS: &[&str] = &[
    "print",
    "vec2",
    "vec3",
    "quat",
    "int",
    "float",
    "str",
    "assert",
    "assert_eq",
    "assert_ne",
    "broadcast",
];

/// Maximum number of entries a map may hold.
pub const MAX_MAP_LEN: usize = 1 << 24;

/// Names of the functions of each builtin module (for suggestions).
pub(crate) fn module_fn_names(module: &str) -> &'static [&'static str] {
    match module {
        "math" => &[
            "sin",
            "cos",
            "tan",
            "asin",
            "acos",
            "atan",
            "atan2",
            "sqrt",
            "abs",
            "floor",
            "ceil",
            "round",
            "min",
            "max",
            "clamp",
            "lerp",
            "pow",
            "exp",
            "ln",
            "log10",
            "sign",
            "radians",
            "degrees",
            "random",
            "random_range",
            "seed",
            "pi",
            "tau",
            "e",
            "infinity",
        ],
        "vec2" => &["zero", "one"],
        "vec3" => &[
            "zero", "one", "up", "down", "left", "right", "forward", "back",
        ],
        "quat" => &["identity", "from_euler", "from_axis_angle", "look_rotation"],
        _ => &[],
    }
}

/// Names of the builtin methods of `ty` (for suggestions).
pub(crate) fn method_names(ty: &Type) -> &'static [&'static str] {
    match ty {
        Type::Vec2 => &[
            "length",
            "length_squared",
            "normalized",
            "dot",
            "distance",
            "lerp",
        ],
        Type::Vec3 => &[
            "length",
            "length_squared",
            "normalized",
            "dot",
            "cross",
            "distance",
            "lerp",
        ],
        Type::Quat => &["normalized", "inverse", "slerp", "to_euler", "rotate"],
        Type::Str => &[
            "len",
            "contains",
            "starts_with",
            "ends_with",
            "to_upper",
            "to_lower",
            "find",
            "substring",
            "replace",
            "split",
        ],
        // `join` only exists on `[str]` and `sort`/`sorted_indices` on
        // `[int]`, `[float]` and `[str]`; callers check with [`method`].
        Type::Array(_) => &[
            "len",
            "push",
            "pop",
            "clear",
            "insert",
            "remove",
            "contains",
            "join",
            "copy",
            "sort",
            "sorted_indices",
            "reverse",
        ],
        Type::Map(..) => &[
            "len", "has", "get", "set", "remove", "keys", "values", "clear", "copy",
        ],
        Type::Entity => &["valid", "send"],
        _ => &[],
    }
}

/// Identifies a builtin operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Builtin {
    // Constructors / conversions / misc.
    Vec2New,
    Vec3New,
    QuatNew,
    FloatToInt,
    BoolToInt,
    StrToInt,
    BoolToFloat,
    StrToFloat,
    ToStr,
    /// `str` with a number of decimals (`f"{x:.2}"`): `[value, digits]`.
    ToStrPrec,
    Assert,
    AssertMsg,
    /// `assert_eq(a, b)`: `[a, b]` of one type.
    AssertEq,
    /// `assert_ne(a, b)`.
    AssertNe,
    /// `assert_eq(a, b, message)`.
    AssertEqMsg,
    /// `assert_ne(a, b, message)`.
    AssertNeMsg,
    // math
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Sqrt,
    AbsInt,
    AbsFloat,
    Floor,
    Ceil,
    Round,
    MinInt,
    MinFloat,
    MaxInt,
    MaxFloat,
    ClampInt,
    ClampFloat,
    Lerp,
    Pow,
    Exp,
    Ln,
    Log10,
    SignInt,
    SignFloat,
    Radians,
    Degrees,
    Random,
    RandomRangeInt,
    RandomRangeFloat,
    Seed,
    // vec2 methods
    Vec2Length,
    Vec2LengthSq,
    Vec2Normalized,
    Vec2Dot,
    Vec2Distance,
    Vec2Lerp,
    // vec3 methods
    Vec3Length,
    Vec3LengthSq,
    Vec3Normalized,
    Vec3Dot,
    Vec3Cross,
    Vec3Distance,
    Vec3Lerp,
    // quat
    QuatFromEuler,
    QuatFromAxisAngle,
    QuatLookRotation,
    QuatNormalized,
    QuatInverse,
    QuatSlerp,
    QuatToEuler,
    QuatRotate,
    // str methods
    StrLen,
    StrContains,
    StrStartsWith,
    StrEndsWith,
    StrToUpper,
    StrToLower,
    StrFind,
    StrSubstring,
    StrReplace,
    StrSplit,
    // array methods
    ArrayLen,
    ArrayPush,
    ArrayPop,
    ArrayClear,
    ArrayInsert,
    ArrayRemove,
    ArrayContains,
    ArrayJoin,
    ArrayCopy,
    ArraySort,
    ArraySortedIndices,
    ArrayReverse,
    // map methods
    MapLen,
    MapHas,
    MapGet,
    MapSet,
    MapRemove,
    MapKeys,
    MapValues,
    MapClear,
    MapCopy,
    // entity methods
    EntityValid,
}

/// The resolved signature of a builtin call.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Sig {
    /// A call to a builtin operation. For methods, `params` excludes the
    /// receiver (which is passed as the first argument at runtime).
    Call {
        builtin: Builtin,
        params: Vec<Type>,
        ret: Type,
    },
    /// A zero-argument builtin that is a compile-time constant
    /// (`math.pi()`, `vec3.up()`, `quat.identity()`).
    Const(Value, Type),
}

fn call(builtin: Builtin, params: &[Type], ret: Type) -> Sig {
    Sig::Call {
        builtin,
        params: params.to_vec(),
        ret,
    }
}

fn all_int(args: &[Type]) -> bool {
    !args.is_empty() && args.iter().all(|t| *t == Type::Int)
}

/// Resolves a call of a free builtin function (other than `print` and the
/// `int`/`float`/`str` conversions, which the checker handles itself).
pub(crate) fn global_fn(name: &str, argc: usize) -> Option<Sig> {
    use Type::{Bool, Float, Str};
    Some(match name {
        "vec2" => call(Builtin::Vec2New, &[Float, Float], Type::Vec2),
        "vec3" => call(Builtin::Vec3New, &[Float, Float, Float], Type::Vec3),
        "quat" => call(Builtin::QuatNew, &[Float, Float, Float, Float], Type::Quat),
        "assert" if argc == 2 => call(Builtin::AssertMsg, &[Bool, Str], Type::Unit),
        "assert" => call(Builtin::Assert, &[Bool], Type::Unit),
        _ => return None,
    })
}

/// Resolves `module.name(args)` for the builtin modules.
pub(crate) fn module_fn(module: &str, name: &str, args: &[Type]) -> Option<Sig> {
    use Type::{Float, Int};
    let f1 = |b| call(b, &[Float], Float);
    Some(match (module, name) {
        ("math", "sin") => f1(Builtin::Sin),
        ("math", "cos") => f1(Builtin::Cos),
        ("math", "tan") => f1(Builtin::Tan),
        ("math", "asin") => f1(Builtin::Asin),
        ("math", "acos") => f1(Builtin::Acos),
        ("math", "atan") => f1(Builtin::Atan),
        ("math", "atan2") => call(Builtin::Atan2, &[Float, Float], Float),
        ("math", "sqrt") => f1(Builtin::Sqrt),
        ("math", "abs") if all_int(args) => call(Builtin::AbsInt, &[Int], Int),
        ("math", "abs") => f1(Builtin::AbsFloat),
        ("math", "floor") => f1(Builtin::Floor),
        ("math", "ceil") => f1(Builtin::Ceil),
        ("math", "round") => f1(Builtin::Round),
        ("math", "min") if all_int(args) => call(Builtin::MinInt, &[Int, Int], Int),
        ("math", "min") => call(Builtin::MinFloat, &[Float, Float], Float),
        ("math", "max") if all_int(args) => call(Builtin::MaxInt, &[Int, Int], Int),
        ("math", "max") => call(Builtin::MaxFloat, &[Float, Float], Float),
        ("math", "clamp") if all_int(args) => call(Builtin::ClampInt, &[Int, Int, Int], Int),
        ("math", "clamp") => call(Builtin::ClampFloat, &[Float, Float, Float], Float),
        ("math", "lerp") => call(Builtin::Lerp, &[Float, Float, Float], Float),
        ("math", "pow") => call(Builtin::Pow, &[Float, Float], Float),
        ("math", "exp") => f1(Builtin::Exp),
        ("math", "ln") => f1(Builtin::Ln),
        ("math", "log10") => f1(Builtin::Log10),
        ("math", "sign") if all_int(args) => call(Builtin::SignInt, &[Int], Int),
        ("math", "sign") => f1(Builtin::SignFloat),
        ("math", "radians") => f1(Builtin::Radians),
        ("math", "degrees") => f1(Builtin::Degrees),
        ("math", "random") => call(Builtin::Random, &[], Float),
        ("math", "random_range") if all_int(args) => {
            call(Builtin::RandomRangeInt, &[Int, Int], Int)
        }
        ("math", "random_range") => call(Builtin::RandomRangeFloat, &[Float, Float], Float),
        ("math", "seed") => call(Builtin::Seed, &[Int], Type::Unit),
        ("math", "pi") => Sig::Const(Value::Float(std::f64::consts::PI), Float),
        ("math", "tau") => Sig::Const(Value::Float(std::f64::consts::TAU), Float),
        ("math", "e") => Sig::Const(Value::Float(std::f64::consts::E), Float),
        ("math", "infinity") => Sig::Const(Value::Float(f64::INFINITY), Float),
        ("vec2", "zero") => Sig::Const(Value::Vec2(Vec2::ZERO), Type::Vec2),
        ("vec2", "one") => Sig::Const(Value::Vec2(Vec2::ONE), Type::Vec2),
        ("vec3", "zero") => Sig::Const(Value::Vec3(Vec3::ZERO), Type::Vec3),
        ("vec3", "one") => Sig::Const(Value::Vec3(Vec3::ONE), Type::Vec3),
        ("vec3", "up") => Sig::Const(Value::Vec3(Vec3::Y), Type::Vec3),
        ("vec3", "down") => Sig::Const(Value::Vec3(Vec3::NEG_Y), Type::Vec3),
        ("vec3", "left") => Sig::Const(Value::Vec3(Vec3::NEG_X), Type::Vec3),
        ("vec3", "right") => Sig::Const(Value::Vec3(Vec3::X), Type::Vec3),
        ("vec3", "forward") => Sig::Const(Value::Vec3(Vec3::NEG_Z), Type::Vec3),
        ("vec3", "back") => Sig::Const(Value::Vec3(Vec3::Z), Type::Vec3),
        ("quat", "identity") => Sig::Const(Value::from(Quat::IDENTITY), Type::Quat),
        ("quat", "from_euler") => call(Builtin::QuatFromEuler, &[Float, Float, Float], Type::Quat),
        ("quat", "from_axis_angle") => {
            call(Builtin::QuatFromAxisAngle, &[Type::Vec3, Float], Type::Quat)
        }
        ("quat", "look_rotation") => call(
            Builtin::QuatLookRotation,
            &[Type::Vec3, Type::Vec3],
            Type::Quat,
        ),
        _ => return None,
    })
}

/// Resolves a builtin method on a receiver type. `params` exclude the
/// receiver.
pub(crate) fn method(receiver: &Type, name: &str) -> Option<Sig> {
    use Type::{Bool, Float, Int, Str};
    Some(match (receiver, name) {
        (Type::Vec2, "length") => call(Builtin::Vec2Length, &[], Float),
        (Type::Vec2, "length_squared") => call(Builtin::Vec2LengthSq, &[], Float),
        (Type::Vec2, "normalized") => call(Builtin::Vec2Normalized, &[], Type::Vec2),
        (Type::Vec2, "dot") => call(Builtin::Vec2Dot, &[Type::Vec2], Float),
        (Type::Vec2, "distance") => call(Builtin::Vec2Distance, &[Type::Vec2], Float),
        (Type::Vec2, "lerp") => call(Builtin::Vec2Lerp, &[Type::Vec2, Float], Type::Vec2),
        (Type::Vec3, "length") => call(Builtin::Vec3Length, &[], Float),
        (Type::Vec3, "length_squared") => call(Builtin::Vec3LengthSq, &[], Float),
        (Type::Vec3, "normalized") => call(Builtin::Vec3Normalized, &[], Type::Vec3),
        (Type::Vec3, "dot") => call(Builtin::Vec3Dot, &[Type::Vec3], Float),
        (Type::Vec3, "cross") => call(Builtin::Vec3Cross, &[Type::Vec3], Type::Vec3),
        (Type::Vec3, "distance") => call(Builtin::Vec3Distance, &[Type::Vec3], Float),
        (Type::Vec3, "lerp") => call(Builtin::Vec3Lerp, &[Type::Vec3, Float], Type::Vec3),
        (Type::Quat, "normalized") => call(Builtin::QuatNormalized, &[], Type::Quat),
        (Type::Quat, "inverse") => call(Builtin::QuatInverse, &[], Type::Quat),
        (Type::Quat, "slerp") => call(Builtin::QuatSlerp, &[Type::Quat, Float], Type::Quat),
        (Type::Quat, "to_euler") => call(Builtin::QuatToEuler, &[], Type::Vec3),
        (Type::Quat, "rotate") => call(Builtin::QuatRotate, &[Type::Vec3], Type::Vec3),
        (Str, "len") => call(Builtin::StrLen, &[], Int),
        (Str, "contains") => call(Builtin::StrContains, &[Str], Bool),
        (Str, "starts_with") => call(Builtin::StrStartsWith, &[Str], Bool),
        (Str, "ends_with") => call(Builtin::StrEndsWith, &[Str], Bool),
        (Str, "to_upper") => call(Builtin::StrToUpper, &[], Str),
        (Str, "to_lower") => call(Builtin::StrToLower, &[], Str),
        (Str, "find") => call(Builtin::StrFind, &[Str], Int),
        (Str, "substring") => call(Builtin::StrSubstring, &[Int, Int], Str),
        (Str, "replace") => call(Builtin::StrReplace, &[Str, Str], Str),
        (Str, "split") => call(Builtin::StrSplit, &[Str], Type::array(Str)),
        (Type::Array(_), "len") => call(Builtin::ArrayLen, &[], Int),
        (Type::Array(e), "push") => call(Builtin::ArrayPush, &[(**e).clone()], Type::Unit),
        (Type::Array(e), "pop") => call(Builtin::ArrayPop, &[], (**e).clone()),
        (Type::Array(_), "clear") => call(Builtin::ArrayClear, &[], Type::Unit),
        (Type::Array(e), "insert") => call(Builtin::ArrayInsert, &[Int, (**e).clone()], Type::Unit),
        (Type::Array(e), "remove") => call(Builtin::ArrayRemove, &[Int], (**e).clone()),
        (Type::Array(e), "contains") => call(Builtin::ArrayContains, &[(**e).clone()], Bool),
        (Type::Array(e), "join") if **e == Str => call(Builtin::ArrayJoin, &[Str], Str),
        (Type::Array(_), "copy") => call(Builtin::ArrayCopy, &[], receiver.clone()),
        (Type::Array(e), "sort") if sortable(e) => call(Builtin::ArraySort, &[], Type::Unit),
        (Type::Array(e), "sorted_indices") if sortable(e) => {
            call(Builtin::ArraySortedIndices, &[], Type::array(Int))
        }
        (Type::Array(_), "reverse") => call(Builtin::ArrayReverse, &[], Type::Unit),
        (Type::Map(..), "len") => call(Builtin::MapLen, &[], Int),
        (Type::Map(kv), "has") => call(Builtin::MapHas, std::slice::from_ref(&kv.0), Bool),
        (Type::Map(kv), "get") => {
            call(Builtin::MapGet, &[kv.0.clone(), kv.1.clone()], kv.1.clone())
        }
        (Type::Map(kv), "set") => call(Builtin::MapSet, &[kv.0.clone(), kv.1.clone()], Type::Unit),
        (Type::Map(kv), "remove") => call(Builtin::MapRemove, std::slice::from_ref(&kv.0), Bool),
        (Type::Map(kv), "keys") => call(Builtin::MapKeys, &[], Type::array(kv.0.clone())),
        (Type::Map(kv), "values") => call(Builtin::MapValues, &[], Type::array(kv.1.clone())),
        (Type::Map(..), "clear") => call(Builtin::MapClear, &[], Type::Unit),
        (Type::Map(..), "copy") => call(Builtin::MapCopy, &[], receiver.clone()),
        (Type::Entity, "valid") => call(Builtin::EntityValid, &[], Bool),
        _ => return None,
    })
}

/// Element types `sort` and `sorted_indices` order: the numbers and
/// strings.
fn sortable(elem: &Type) -> bool {
    matches!(elem, Type::Int | Type::Float | Type::Str)
}

/// Names of builtin methods available on `ty` (used to reject conflicting
/// host registrations). `entity.send` is reserved for messages and
/// `entity.script` for script handles.
pub(crate) fn has_method(ty: &Type, name: &str) -> bool {
    method(ty, name).is_some() || (*ty == Type::Entity && matches!(name, "send" | "script"))
}

/// Returns `true` if `name` is a component field of `ty` (`x`, `y`, ...).
pub(crate) fn component_index(ty: &Type, name: &str) -> Option<u8> {
    let idx = match name {
        "x" => 0,
        "y" => 1,
        "z" => 2,
        "w" => 3,
        _ => return None,
    };
    let count = ty.component_count()?;
    (idx < count).then_some(idx)
}

impl Builtin {
    /// Display name used in disassembly and error messages.
    pub(crate) fn name(self) -> &'static str {
        use Builtin as B;
        match self {
            B::Vec2New => "vec2",
            B::Vec3New => "vec3",
            B::QuatNew => "quat",
            B::FloatToInt | B::BoolToInt | B::StrToInt => "int",
            B::BoolToFloat | B::StrToFloat => "float",
            B::ToStr | B::ToStrPrec => "str",
            B::Assert | B::AssertMsg => "assert",
            B::AssertEq | B::AssertEqMsg => "assert_eq",
            B::AssertNe | B::AssertNeMsg => "assert_ne",
            B::Sin => "math.sin",
            B::Cos => "math.cos",
            B::Tan => "math.tan",
            B::Asin => "math.asin",
            B::Acos => "math.acos",
            B::Atan => "math.atan",
            B::Atan2 => "math.atan2",
            B::Sqrt => "math.sqrt",
            B::AbsInt | B::AbsFloat => "math.abs",
            B::Floor => "math.floor",
            B::Ceil => "math.ceil",
            B::Round => "math.round",
            B::MinInt | B::MinFloat => "math.min",
            B::MaxInt | B::MaxFloat => "math.max",
            B::ClampInt | B::ClampFloat => "math.clamp",
            B::Lerp => "math.lerp",
            B::Pow => "math.pow",
            B::Exp => "math.exp",
            B::Ln => "math.ln",
            B::Log10 => "math.log10",
            B::SignInt | B::SignFloat => "math.sign",
            B::Radians => "math.radians",
            B::Degrees => "math.degrees",
            B::Random => "math.random",
            B::RandomRangeInt | B::RandomRangeFloat => "math.random_range",
            B::Seed => "math.seed",
            B::Vec2Length | B::Vec3Length => "length",
            B::Vec2LengthSq | B::Vec3LengthSq => "length_squared",
            B::Vec2Normalized | B::Vec3Normalized | B::QuatNormalized => "normalized",
            B::Vec2Dot | B::Vec3Dot => "dot",
            B::Vec3Cross => "cross",
            B::Vec2Distance | B::Vec3Distance => "distance",
            B::Vec2Lerp | B::Vec3Lerp => "lerp",
            B::QuatFromEuler => "quat.from_euler",
            B::QuatFromAxisAngle => "quat.from_axis_angle",
            B::QuatLookRotation => "quat.look_rotation",
            B::QuatInverse => "inverse",
            B::QuatSlerp => "slerp",
            B::QuatToEuler => "to_euler",
            B::QuatRotate => "rotate",
            B::StrLen | B::ArrayLen | B::MapLen => "len",
            B::StrContains | B::ArrayContains => "contains",
            B::MapHas => "has",
            B::MapGet => "get",
            B::MapSet => "set",
            B::MapRemove => "remove",
            B::MapKeys => "keys",
            B::MapValues => "values",
            B::MapClear => "clear",
            B::StrStartsWith => "starts_with",
            B::StrEndsWith => "ends_with",
            B::StrToUpper => "to_upper",
            B::StrToLower => "to_lower",
            B::StrFind => "find",
            B::StrSubstring => "substring",
            B::StrReplace => "replace",
            B::StrSplit => "split",
            B::ArrayJoin => "join",
            B::ArrayCopy | B::MapCopy => "copy",
            B::ArrayPush => "push",
            B::ArrayPop => "pop",
            B::ArrayClear => "clear",
            B::ArrayInsert => "insert",
            B::ArrayRemove => "remove",
            B::ArraySort => "sort",
            B::ArraySortedIndices => "sorted_indices",
            B::ArrayReverse => "reverse",
            B::EntityValid => "valid",
        }
    }

    /// Returns `true` if the builtin has observable side effects or depends
    /// on VM state (used to reject it in constant initializers).
    pub(crate) fn is_pure(self) -> bool {
        !matches!(
            self,
            Builtin::Random
                | Builtin::RandomRangeInt
                | Builtin::RandomRangeFloat
                | Builtin::Seed
                | Builtin::Assert
                | Builtin::AssertMsg
                | Builtin::AssertEq
                | Builtin::AssertNe
                | Builtin::AssertEqMsg
                | Builtin::AssertNeMsg
                | Builtin::ArrayPush
                | Builtin::ArrayPop
                | Builtin::ArrayClear
                | Builtin::ArrayInsert
                | Builtin::ArrayRemove
                | Builtin::ArraySort
                | Builtin::ArrayReverse
                | Builtin::StrToInt
                | Builtin::StrToFloat
                | Builtin::MapSet
                | Builtin::MapRemove
                | Builtin::MapClear
        )
    }
}

impl Builtin {
    /// The number of arguments of a builtin that computes its result from
    /// plain-data arguments alone (numbers, vectors, quaternions, bools):
    /// no allocation, no metering, no random state, no failure for
    /// well-typed arguments. These are evaluated by [`pure1`], [`pure2`]
    /// and [`pure_window`], which the interpreter calls inline; `None` for
    /// every other builtin.
    pub(crate) fn plain_arity(self) -> Option<u8> {
        use Builtin as B;
        Some(match self {
            B::FloatToInt
            | B::BoolToInt
            | B::BoolToFloat
            | B::Sin
            | B::Cos
            | B::Tan
            | B::Asin
            | B::Acos
            | B::Atan
            | B::Sqrt
            | B::AbsInt
            | B::AbsFloat
            | B::Floor
            | B::Ceil
            | B::Round
            | B::Exp
            | B::Ln
            | B::Log10
            | B::SignInt
            | B::SignFloat
            | B::Radians
            | B::Degrees
            | B::Vec2Length
            | B::Vec2LengthSq
            | B::Vec2Normalized
            | B::Vec3Length
            | B::Vec3LengthSq
            | B::Vec3Normalized
            | B::QuatNormalized
            | B::QuatInverse
            | B::QuatToEuler => 1,
            B::Atan2
            | B::MinInt
            | B::MinFloat
            | B::MaxInt
            | B::MaxFloat
            | B::Pow
            | B::Vec2New
            | B::Vec2Dot
            | B::Vec2Distance
            | B::Vec3Dot
            | B::Vec3Cross
            | B::Vec3Distance
            | B::QuatRotate => 2,
            B::Vec3New | B::ClampInt | B::ClampFloat | B::Lerp | B::Vec2Lerp | B::Vec3Lerp => 3,
            B::QuatNew => 4,
            _ => return None,
        })
    }
}

/// The result of a plain-data builtin, before it becomes a [`Value`]: the
/// interpreter stores it into its destination register in place.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Plain {
    Int(i64),
    Float(f64),
    Vec2(Vec2),
    Vec3(Vec3),
    Quat(crate::value::PackedQuat),
}

impl Plain {
    #[inline(always)]
    fn quat(q: Quat) -> Plain {
        Plain::Quat(q.into())
    }

    /// The result as a value.
    #[inline(always)]
    pub(crate) fn value(self) -> Value {
        match self {
            Plain::Int(x) => Value::Int(x),
            Plain::Float(x) => Value::Float(x),
            Plain::Vec2(x) => Value::Vec2(x),
            Plain::Vec3(x) => Value::Vec3(x),
            Plain::Quat(x) => Value::Quat(x),
        }
    }
}

/// [`plain1`] as a value.
#[inline]
pub(crate) fn pure1(b: Builtin, x: &Value) -> Option<Value> {
    plain1(b, x).map(Plain::value)
}

/// [`plain2`] as a value.
#[inline]
pub(crate) fn pure2(b: Builtin, x: &Value, y: &Value) -> Option<Value> {
    plain2(b, x, y).map(Plain::value)
}

/// A one-argument builtin of [`Builtin::plain_arity`] 1 applied to `x`;
/// `None` for other builtins or an argument of the wrong type (the caller
/// then reports the fault).
#[inline(always)]
pub(crate) fn plain1(b: Builtin, x: &Value) -> Option<Plain> {
    use Builtin as B;
    use Plain as P;
    use Value as V;
    Some(match (b, x) {
        #[allow(clippy::cast_possible_truncation)]
        (B::FloatToInt, V::Float(x)) => P::Int(*x as i64),
        (B::BoolToInt, V::Bool(x)) => P::Int(i64::from(*x)),
        (B::BoolToFloat, V::Bool(x)) => P::Float(if *x { 1.0 } else { 0.0 }),
        (B::Sin, V::Float(x)) => P::Float(x.sin()),
        (B::Cos, V::Float(x)) => P::Float(x.cos()),
        (B::Tan, V::Float(x)) => P::Float(x.tan()),
        (B::Asin, V::Float(x)) => P::Float(x.asin()),
        (B::Acos, V::Float(x)) => P::Float(x.acos()),
        (B::Atan, V::Float(x)) => P::Float(x.atan()),
        (B::Sqrt, V::Float(x)) => P::Float(x.sqrt()),
        (B::AbsInt, V::Int(x)) => P::Int(x.wrapping_abs()),
        (B::AbsFloat, V::Float(x)) => P::Float(x.abs()),
        (B::Floor, V::Float(x)) => P::Float(x.floor()),
        (B::Ceil, V::Float(x)) => P::Float(x.ceil()),
        (B::Round, V::Float(x)) => P::Float(x.round()),
        (B::Exp, V::Float(x)) => P::Float(x.exp()),
        (B::Ln, V::Float(x)) => P::Float(x.ln()),
        (B::Log10, V::Float(x)) => P::Float(x.log10()),
        (B::SignInt, V::Int(x)) => P::Int(x.signum()),
        (B::SignFloat, V::Float(x)) => P::Float(if *x > 0.0 {
            1.0
        } else if *x < 0.0 {
            -1.0
        } else {
            *x
        }),
        (B::Radians, V::Float(x)) => P::Float(x.to_radians()),
        (B::Degrees, V::Float(x)) => P::Float(x.to_degrees()),
        (B::Vec2Length, V::Vec2(v)) => P::Float(f64::from(v.length())),
        (B::Vec2LengthSq, V::Vec2(v)) => P::Float(f64::from(v.length_squared())),
        (B::Vec2Normalized, V::Vec2(v)) => P::Vec2(v.normalize_or_zero()),
        (B::Vec3Length, V::Vec3(v)) => P::Float(f64::from(v.length())),
        (B::Vec3LengthSq, V::Vec3(v)) => P::Float(f64::from(v.length_squared())),
        (B::Vec3Normalized, V::Vec3(v)) => P::Vec3(v.normalize_or_zero()),
        (B::QuatNormalized, V::Quat(q)) => P::quat(safe_normalize_quat(q.get())),
        (B::QuatInverse, V::Quat(q)) => {
            let quat = q.get();
            let len_sq = quat.length_squared();
            if len_sq > 0.0 && len_sq.is_finite() {
                P::quat(quat.conjugate() * len_sq.recip())
            } else {
                P::quat(Quat::IDENTITY)
            }
        }
        (B::QuatToEuler, V::Quat(q)) => {
            let (y, x, z) = q.get().to_euler(EulerRot::YXZ);
            P::Vec3(Vec3::new(x, y, z))
        }
        _ => return None,
    })
}

/// A builtin of [`Builtin::plain_arity`] 2 applied to `x` and `y`; `None`
/// for other builtins or arguments of the wrong type.
#[inline(always)]
pub(crate) fn plain2(b: Builtin, x: &Value, y: &Value) -> Option<Plain> {
    use Builtin as B;
    use Plain as P;
    use Value as V;
    Some(match (b, x, y) {
        (B::Atan2, V::Float(x), V::Float(y)) => P::Float(x.atan2(*y)),
        (B::MinInt, V::Int(x), V::Int(y)) => P::Int(*x.min(y)),
        (B::MinFloat, V::Float(x), V::Float(y)) => P::Float(x.min(*y)),
        (B::MaxInt, V::Int(x), V::Int(y)) => P::Int(*x.max(y)),
        (B::MaxFloat, V::Float(x), V::Float(y)) => P::Float(x.max(*y)),
        (B::Pow, V::Float(x), V::Float(y)) => P::Float(x.powf(*y)),
        (B::Vec2New, V::Float(x), V::Float(y)) => P::Vec2(Vec2::new(f32_of(*x), f32_of(*y))),
        (B::Vec2Dot, V::Vec2(a), V::Vec2(b)) => P::Float(f64::from(a.dot(*b))),
        (B::Vec2Distance, V::Vec2(a), V::Vec2(b)) => P::Float(f64::from(a.distance(*b))),
        (B::Vec3Dot, V::Vec3(a), V::Vec3(b)) => P::Float(f64::from(a.dot(*b))),
        (B::Vec3Cross, V::Vec3(a), V::Vec3(b)) => P::Vec3(a.cross(*b)),
        (B::Vec3Distance, V::Vec3(a), V::Vec3(b)) => P::Float(f64::from(a.distance(*b))),
        (B::QuatRotate, V::Quat(q), V::Vec3(v)) => P::Vec3(*q * *v),
        _ => return None,
    })
}

/// A builtin of [`Builtin::plain_arity`] 3 or 4 applied to the arguments
/// at the start of `args` (an argument window); `None` for other builtins
/// or arguments of the wrong type.
#[inline]
pub(crate) fn pure_window(b: Builtin, args: &[Value]) -> Option<Value> {
    use Builtin as B;
    use Value as V;
    let clamp = |x, lo, hi| {
        if x < lo {
            lo
        } else if x > hi {
            hi
        } else {
            x
        }
    };
    Some(match (b, args) {
        (B::Vec3New, [V::Float(x), V::Float(y), V::Float(z), ..]) => {
            V::Vec3(Vec3::new(f32_of(*x), f32_of(*y), f32_of(*z)))
        }
        (B::QuatNew, [V::Float(x), V::Float(y), V::Float(z), V::Float(w), ..]) => V::from(
            Quat::from_xyzw(f32_of(*x), f32_of(*y), f32_of(*z), f32_of(*w)),
        ),
        (B::ClampInt, [V::Int(x), V::Int(lo), V::Int(hi), ..]) => V::Int(clamp(*x, *lo, *hi)),
        (B::ClampFloat, [V::Float(x), V::Float(lo), V::Float(hi), ..]) => V::Float(if x < lo {
            *lo
        } else if x > hi {
            *hi
        } else {
            *x
        }),
        (B::Lerp, [V::Float(a), V::Float(b), V::Float(t), ..]) => V::Float(a + (b - a) * t),
        (B::Vec2Lerp, [V::Vec2(a), V::Vec2(b), V::Float(t), ..]) => V::Vec2(a.lerp(*b, f32_of(*t))),
        (B::Vec3Lerp, [V::Vec3(a), V::Vec3(b), V::Float(t), ..]) => V::Vec3(a.lerp(*b, f32_of(*t))),
        _ => return None,
    })
}

/// Error used when a register does not hold the type the compiler proved it
/// holds. This can only happen if a host function violates its declared
/// signature (e.g. returns an array with elements of the wrong type).
pub(crate) const TYPE_FAULT: &str =
    "internal type mismatch (a host function returned a value that violates its signature)";

fn fault<T>() -> Result<T, String> {
    Err(TYPE_FAULT.to_string())
}

fn f(args: &[Value], i: usize) -> Result<f64, String> {
    match args.get(i) {
        Some(Value::Float(v)) => Ok(*v),
        _ => fault(),
    }
}

fn int(args: &[Value], i: usize) -> Result<i64, String> {
    match args.get(i) {
        Some(Value::Int(v)) => Ok(*v),
        _ => fault(),
    }
}

/// `Some(true)` for the `assert_eq` builtins, `Some(false)` for
/// `assert_ne`.
fn b_kind(b: Builtin) -> Option<bool> {
    match b {
        Builtin::AssertEq | Builtin::AssertEqMsg => Some(true),
        Builtin::AssertNe | Builtin::AssertNeMsg => Some(false),
        _ => None,
    }
}

/// Longest value shown in an `assert_eq`/`assert_ne` failure, in bytes.
const MAX_ASSERT_SHOWN: usize = 300;

/// A value as an assertion failure shows it: strings quoted, long values
/// cut.
fn assert_shown(v: &Value) -> String {
    let mut text = match v {
        Value::Str(s) => format!("{:?}", &**s),
        other => other.to_string(),
    };
    if text.len() > MAX_ASSERT_SHOWN {
        let mut end = MAX_ASSERT_SHOWN;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("...");
    }
    text
}

/// The failure of `assert_eq(left, right)` (`equal`) or `assert_ne`:
/// what was expected and both values, one per line.
pub(crate) fn assert_cmp_message(
    equal: bool,
    left: &Value,
    right: &Value,
    message: Option<&str>,
) -> String {
    let what = if equal {
        "assert_eq failed: the values differ"
    } else {
        "assert_ne failed: the values are equal"
    };
    let head = match message {
        Some(m) => format!("{what}: {m}"),
        None => what.to_string(),
    };
    format!(
        "{head}\n  left:  {}\n  right: {}",
        assert_shown(left),
        assert_shown(right)
    )
}

fn boolean(args: &[Value], i: usize) -> Result<bool, String> {
    match args.get(i) {
        Some(Value::Bool(v)) => Ok(*v),
        _ => fault(),
    }
}

fn v3(args: &[Value], i: usize) -> Result<Vec3, String> {
    match args.get(i) {
        Some(Value::Vec3(v)) => Ok(*v),
        _ => fault(),
    }
}

fn q(args: &[Value], i: usize) -> Result<Quat, String> {
    match args.get(i) {
        Some(Value::Quat(v)) => Ok(v.get()),
        _ => fault(),
    }
}

fn s(args: &[Value], i: usize) -> Result<&str, String> {
    match args.get(i) {
        Some(Value::Str(v)) => Ok(v),
        _ => fault(),
    }
}

/// The work of sorting `items`: `log n` passes over the elements, each
/// element charged as one plus, for strings, their size as `contains`
/// charges it (a comparison may read the whole string).
fn sort_work(items: &Array) -> usize {
    let n = items.len();
    let log = (usize::BITS - n.leading_zeros()) as usize;
    let bytes: usize = items
        .as_values()
        .map_or(0, |v| v.iter().map(value_size).sum::<usize>());
    n.saturating_add(bytes).saturating_mul(log.max(1))
}

fn arr(args: &[Value], i: usize) -> Result<&crate::value::ArrayRef, String> {
    match args.get(i) {
        Some(Value::Array(a)) => Ok(a),
        _ => fault(),
    }
}

fn map(args: &[Value], i: usize) -> Result<&crate::value::MapRef, String> {
    match args.get(i) {
        Some(Value::Map(m)) => Ok(m),
        _ => fault(),
    }
}

/// The map key in `args[i]`.
pub(crate) fn key(args: &[Value], i: usize) -> Result<KeyRef<'_>, String> {
    args.get(i)
        .and_then(KeyRef::from_value)
        .ok_or_else(|| TYPE_FAULT.to_string())
}

/// Error for a missing map key (`m[k]` reads).
pub(crate) fn missing_key(key: &Value) -> String {
    let mut shown = String::new();
    let full = key.write_bounded(&mut shown, 64);
    let shown = match key {
        Value::Str(_) if full => format!("{shown:?}"),
        _ if full => shown,
        _ => format!("{shown}..."),
    };
    format!("key {shown} not found in map (use `has` or `get` with a default)")
}

/// Sets `m[key] = value`, charging a new entry and enforcing
/// [`MAX_MAP_LEN`].
pub(crate) fn map_set(
    m: &crate::value::MapRef,
    key: &Value,
    value: Value,
    meter: &mut Meter,
) -> Result<(), String> {
    let mut entries = m.try_borrow_mut().map_err(|_| borrow_err())?;
    entries.set_with(key, value, |len| {
        if len >= MAX_MAP_LEN {
            return Err(format!(
                "map too large (the limit is {MAX_MAP_LEN} entries)"
            ));
        }
        meter.alloc(2 * size_of::<Value>())
    })
}

/// Formats `v` with `digits` decimals for floats and vector components.
fn format_precision(v: &Value, digits: usize) -> String {
    let p = |x: f32| format!("{:.digits$}", f64::from(x));
    match v {
        Value::Float(x) => format!("{x:.digits$}"),
        Value::Vec2(v) => format!("vec2({}, {})", p(v.x), p(v.y)),
        Value::Vec3(v) => format!("vec3({}, {}, {})", p(v.x), p(v.y), p(v.z)),
        Value::Quat(q) => format!("quat({}, {}, {}, {})", p(q.x), p(q.y), p(q.z), p(q.w)),
        other => other.to_string(),
    }
}

#[allow(clippy::cast_possible_truncation)]
fn f32_of(v: f64) -> f32 {
    v as f32
}

/// Normalizes a quaternion; a zero or non-finite quaternion becomes identity.
pub(crate) fn safe_normalize_quat(q: Quat) -> Quat {
    let len_sq = q.length_squared();
    if len_sq > 0.0 && len_sq.is_finite() {
        q * len_sq.sqrt().recip()
    } else {
        Quat::IDENTITY
    }
}

/// Builds the rotation that turns local `-Z` towards `forward` and local
/// `+Y` towards `up`.
pub(crate) fn look_rotation(forward: Vec3, up: Vec3) -> Quat {
    let f = forward.normalize_or_zero();
    if f == Vec3::ZERO {
        return Quat::IDENTITY;
    }
    let mut right = f.cross(up).normalize_or_zero();
    if right == Vec3::ZERO {
        // `up` is parallel to `forward`: pick any perpendicular axis.
        let alt = if f.y.abs() < 0.999 { Vec3::Y } else { Vec3::X };
        right = f.cross(alt).normalize_or_zero();
    }
    let up = right.cross(f);
    safe_normalize_quat(Quat::from_mat3(&Mat3::from_cols(right, up, -f)))
}

fn check_str_len(len: usize) -> Result<(), String> {
    if len > MAX_STRING_LEN {
        Err(format!(
            "string too large ({len} bytes; the limit is {MAX_STRING_LEN})"
        ))
    } else {
        Ok(())
    }
}

/// Creates a string value, enforcing [`MAX_STRING_LEN`].
pub(crate) fn make_str(s: String) -> Result<Value, String> {
    check_str_len(s.len())?;
    Ok(Value::Str(Rc::from(s)))
}

/// Approximate work units for comparing against `v` (string bytes / 4,
/// array elements).
fn value_size(v: &Value) -> usize {
    match v {
        Value::Str(s) => s.len() / 4,
        Value::Array(a) => a.try_borrow().map_or(0, |a| a.len()),
        _ => 0,
    }
}

/// Formats a value as `str()`/`print` show it, charging the allocation and
/// failing (without ever building an oversized string) beyond
/// [`MAX_STRING_LEN`].
pub(crate) fn format_value(v: &Value, meter: &mut Meter) -> Result<Value, String> {
    if let Value::Int(i) = v {
        return int_to_str(*i, meter);
    }
    let mut out = String::new();
    if !v.write_bounded(&mut out, MAX_STRING_LEN) {
        return Err(format!(
            "string too large (the limit is {MAX_STRING_LEN} bytes)"
        ));
    }
    meter.alloc(out.len())?;
    Ok(Value::Str(Rc::from(out)))
}

thread_local! {
    /// The buffer strings are built in before they are copied, once, into
    /// their final allocation (see [`build_str`]).
    static SCRATCH: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Builds a string with `f` in a reusable buffer and copies it into an
/// exactly sized allocation: one heap allocation per string, where
/// building a `String` and converting it takes two (and a copy of each).
pub(crate) fn build_str(f: impl FnOnce(&mut String)) -> Rc<str> {
    SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(mut buf) => {
            buf.clear();
            f(&mut buf);
            let s: Rc<str> = Rc::from(buf.as_str());
            if buf.capacity() > 1 << 16 {
                // Do not hold on to the memory of one huge string.
                *buf = String::new();
            }
            s
        }
        Err(_) => {
            let mut buf = String::new();
            f(&mut buf);
            Rc::from(buf)
        }
    })
}

/// `str(i)`: the decimal digits of `i`, charged like any formatted value.
pub(crate) fn int_to_str(i: i64, meter: &mut Meter) -> Result<Value, String> {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    let mut n = i.unsigned_abs();
    loop {
        at -= 1;
        #[allow(clippy::cast_possible_truncation)]
        {
            digits[at] = b'0' + (n % 10) as u8;
        }
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if i < 0 {
        at -= 1;
        digits[at] = b'-';
    }
    let text = std::str::from_utf8(&digits[at..]).unwrap_or_default();
    meter.alloc(text.len())?;
    Ok(Value::Str(Rc::from(text)))
}

fn index_of(i: i64, len: usize, allow_end: bool) -> Result<usize, String> {
    let limit = if allow_end { len + 1 } else { len };
    match usize::try_from(i) {
        Ok(idx) if idx < limit => Ok(idx),
        _ => Err(format!("index {i} out of bounds for array of length {len}")),
    }
}

/// Executes a builtin. `args` holds the receiver (for methods) followed by
/// the arguments, already coerced to the parameter types.
#[allow(
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss
)]
#[inline(never)]
pub(crate) fn exec(
    b: Builtin,
    args: &[Value],
    rng: &mut Rng,
    meter: &mut Meter,
) -> Result<Value, String> {
    use Builtin as B;
    if let Some(n) = b.plain_arity() {
        let v = match n {
            1 => pure1(b, args.first().ok_or_else(|| TYPE_FAULT.to_string())?),
            2 => match args {
                [x, y, ..] => pure2(b, x, y),
                _ => None,
            },
            _ => pure_window(b, args),
        };
        return v.ok_or_else(|| TYPE_FAULT.to_string());
    }
    Ok(match b {
        B::StrToInt => {
            let text = s(args, 0)?;
            meter.charge_work(text.len())?;
            match text.trim().parse::<i64>() {
                Ok(v) => Value::Int(v),
                Err(_) => return Err(format!("cannot convert {text:?} to int")),
            }
        }
        B::StrToFloat => {
            let text = s(args, 0)?;
            meter.charge_work(text.len())?;
            match text.trim().parse::<f64>() {
                Ok(v) => Value::Float(v),
                Err(_) => return Err(format!("cannot convert {text:?} to float")),
            }
        }
        B::ToStr => match args.first() {
            Some(Value::Str(v)) => Value::Str(v.clone()),
            Some(v) => format_value(v, meter)?,
            None => return fault(),
        },
        B::ToStrPrec => {
            let v = args.first().ok_or_else(|| TYPE_FAULT.to_string())?;
            let digits = usize::try_from(int(args, 1)?.clamp(0, 17)).unwrap_or(0);
            let text = format_precision(v, digits);
            meter.alloc(text.len())?;
            make_str(text)?
        }
        B::Assert => {
            if !boolean(args, 0)? {
                return Err("assertion failed".to_string());
            }
            Value::Unit
        }
        B::AssertMsg => {
            if !boolean(args, 0)? {
                return Err(format!("assertion failed: {}", s(args, 1)?));
            }
            Value::Unit
        }
        B::AssertEq | B::AssertNe | B::AssertEqMsg | B::AssertNeMsg => {
            let (left, right) = match args {
                [x, y, ..] => (x, y),
                _ => return Err(TYPE_FAULT.to_string()),
            };
            let want_equal = matches!(b_kind(b), Some(true));
            if meter.compare(left, right)? != want_equal {
                let message = match b {
                    B::AssertEqMsg | B::AssertNeMsg => Some(s(args, 2)?),
                    _ => None,
                };
                return Err(assert_cmp_message(want_equal, left, right, message));
            }
            Value::Unit
        }
        B::Random => Value::Float(rng.next_f64()),
        B::RandomRangeInt => {
            let (lo, hi) = (int(args, 0)?, int(args, 1)?);
            if lo >= hi {
                return Err(format!(
                    "math.random_range: empty range {lo}..{hi} (the end is exclusive)"
                ));
            }
            Value::Int(rng.range_int(lo, hi))
        }
        B::RandomRangeFloat => {
            let (lo, hi) = (f(args, 0)?, f(args, 1)?);
            Value::Float(lo + (hi - lo) * rng.next_f64())
        }
        B::Seed => {
            *rng = Rng::new(int(args, 0)?.cast_unsigned());
            Value::Unit
        }
        B::QuatFromEuler => {
            let (x, y, z) = (f(args, 0)?, f(args, 1)?, f(args, 2)?);
            Value::from(Quat::from_euler(
                EulerRot::YXZ,
                f32_of(y),
                f32_of(x),
                f32_of(z),
            ))
        }
        B::QuatFromAxisAngle => {
            let axis = v3(args, 0)?.normalize_or_zero();
            if axis == Vec3::ZERO {
                Value::from(Quat::IDENTITY)
            } else {
                Value::from(Quat::from_axis_angle(axis, f32_of(f(args, 1)?)))
            }
        }
        B::QuatLookRotation => Value::from(look_rotation(v3(args, 0)?, v3(args, 1)?)),
        B::QuatSlerp => {
            let a = safe_normalize_quat(q(args, 0)?);
            let b = safe_normalize_quat(q(args, 1)?);
            Value::from(a.slerp(b, f32_of(f(args, 2)?)))
        }
        B::StrLen => {
            let text = s(args, 0)?;
            meter.charge_work(text.len())?;
            Value::Int(i64::try_from(text.chars().count()).unwrap_or(i64::MAX))
        }
        B::StrContains | B::StrStartsWith | B::StrEndsWith => {
            let (hay, needle) = (s(args, 0)?, s(args, 1)?);
            meter.charge_work(hay.len() + needle.len())?;
            Value::Bool(match b {
                B::StrContains => hay.contains(needle),
                B::StrStartsWith => hay.starts_with(needle),
                _ => hay.ends_with(needle),
            })
        }
        B::StrToUpper | B::StrToLower => {
            let text = s(args, 0)?;
            // Charge the expected size up front, then any growth.
            meter.alloc(text.len())?;
            let out = if b == B::StrToUpper {
                text.to_uppercase()
            } else {
                text.to_lowercase()
            };
            meter.alloc(out.len().saturating_sub(text.len()))?;
            make_str(out)?
        }
        B::StrFind => {
            let (hay, needle) = (s(args, 0)?, s(args, 1)?);
            meter.charge_work(hay.len() + needle.len())?;
            match hay.find(needle) {
                Some(byte) => {
                    Value::Int(i64::try_from(hay[..byte].chars().count()).unwrap_or(i64::MAX))
                }
                None => Value::Int(-1),
            }
        }
        B::StrSubstring => {
            let text = s(args, 0)?;
            let (start, end) = (int(args, 1)?, int(args, 2)?);
            meter.charge_work(text.len())?;
            let count = text.chars().count();
            let range = usize::try_from(start)
                .ok()
                .zip(usize::try_from(end).ok())
                .filter(|(a, b)| a <= b && *b <= count);
            let Some((a, b)) = range else {
                return Err(format!(
                    "substring range {start}..{end} out of bounds for a string of {count} characters"
                ));
            };
            let out: String = text.chars().skip(a).take(b - a).collect();
            meter.alloc(out.len())?;
            make_str(out)?
        }
        B::StrReplace => {
            let (text, from, to) = (s(args, 0)?, s(args, 1)?, s(args, 2)?);
            if from.is_empty() {
                return Err("replace: the text to replace must not be empty".to_string());
            }
            meter.charge_work(text.len() + from.len())?;
            let hits = text.matches(from).count();
            let len =
                (text.len() - hits * from.len()).saturating_add(hits.saturating_mul(to.len()));
            check_str_len(len)?;
            meter.alloc(len)?;
            make_str(text.replace(from, to))?
        }
        B::StrSplit => {
            let (text, sep) = (s(args, 0)?, s(args, 1)?);
            if sep.is_empty() {
                return Err("split: the separator must not be empty".to_string());
            }
            meter.charge_work(text.len() + sep.len())?;
            let parts = text.matches(sep).count() + 1;
            if parts > MAX_ARRAY_LEN {
                return Err(format!(
                    "array too large (the limit is {MAX_ARRAY_LEN} elements)"
                ));
            }
            meter.alloc(
                parts
                    .saturating_mul(size_of::<Value>())
                    .saturating_add(text.len()),
            )?;
            Value::array(text.split(sep).map(Value::str).collect())
        }
        B::ArrayJoin => {
            let a = arr(args, 0)?;
            let sep = s(args, 1)?;
            let items = a.try_borrow().map_err(|_| borrow_err())?;
            // Strings are always stored as values (an empty array may have
            // any storage kind).
            let items: &[Value] = match &*items {
                Array::Values(v) => v,
                typed if typed.is_empty() => &[],
                _ => return fault(),
            };
            let mut len = sep.len().saturating_mul(items.len().saturating_sub(1));
            for v in items {
                match v {
                    Value::Str(p) => len = len.saturating_add(p.len()),
                    _ => return fault(),
                }
            }
            check_str_len(len)?;
            meter.charge_work(items.len())?;
            meter.alloc(len)?;
            let mut out = String::with_capacity(len);
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(sep);
                }
                if let Value::Str(p) = v {
                    out.push_str(p);
                }
            }
            make_str(out)?
        }
        B::ArrayCopy | B::MapCopy => {
            let v = args.first().ok_or_else(|| TYPE_FAULT.to_string())?;
            // The copy shares nothing mutable with the original: nested
            // arrays and maps (also inside structs and enums) are copied.
            meter.alloc_deep(v)?;
            v.deep_clone()
        }
        B::ArrayLen => {
            let a = arr(args, 0)?;
            let len = a.try_borrow().map_err(|_| borrow_err())?.len();
            Value::Int(i64::try_from(len).unwrap_or(i64::MAX))
        }
        B::ArrayPush => {
            let item = args.get(1).cloned().ok_or_else(|| TYPE_FAULT.to_string())?;
            array_push(args.first(), item, meter)?;
            Value::Unit
        }
        B::ArrayPop => {
            let a = arr(args, 0)?;
            let mut items = a.try_borrow_mut().map_err(|_| borrow_err())?;
            match items.pop() {
                Some(v) => v,
                None => return Err("pop from an empty array".to_string()),
            }
        }
        B::ArrayClear => {
            let a = arr(args, 0)?;
            let mut items = a.try_borrow_mut().map_err(|_| borrow_err())?;
            meter.charge_work(items.len())?;
            items.clear();
            Value::Unit
        }
        B::ArrayInsert => {
            let a = arr(args, 0)?;
            let i = int(args, 1)?;
            let item = args.get(2).cloned().ok_or_else(|| TYPE_FAULT.to_string())?;
            let mut items = a.try_borrow_mut().map_err(|_| borrow_err())?;
            let idx = index_of(i, items.len(), true)?;
            if items.len() >= MAX_ARRAY_LEN {
                return Err(format!(
                    "array too large (the limit is {MAX_ARRAY_LEN} elements)"
                ));
            }
            meter.charge_work(items.len() - idx)?;
            meter.alloc_elems(1, items.kind_after_store(&item).elem_size())?;
            items.insert(idx, item);
            Value::Unit
        }
        B::ArrayRemove => {
            let a = arr(args, 0)?;
            let i = int(args, 1)?;
            let mut items = a.try_borrow_mut().map_err(|_| borrow_err())?;
            let idx = index_of(i, items.len(), false)?;
            meter.charge_work(items.len() - idx)?;
            match items.remove(idx) {
                Some(v) => v,
                None => return fault(),
            }
        }
        B::ArrayContains => {
            let a = arr(args, 0)?;
            let needle = args.get(1).ok_or_else(|| TYPE_FAULT.to_string())?;
            let items = a.try_borrow().map_err(|_| borrow_err())?;
            if matches!(needle, Value::Struct(_) | Value::Enum(_)) {
                // Structured comparisons charge the work as they go.
                let mut found = false;
                for v in items.iter() {
                    if meter.compare(&v, needle)? {
                        found = true;
                        break;
                    }
                }
                Value::Bool(found)
            } else {
                // Each comparison may itself be linear in the needle's size.
                let per_item = 1 + value_size(needle) / 16;
                meter.charge_work(items.len().saturating_mul(per_item))?;
                Value::Bool(items.contains(needle))
            }
        }
        B::ArraySort => {
            let a = arr(args, 0)?;
            let mut items = a.try_borrow_mut().map_err(|_| borrow_err())?;
            meter.charge_work(sort_work(&items))?;
            items.sort()?;
            Value::Unit
        }
        B::ArraySortedIndices => {
            let a = arr(args, 0)?;
            let items = a.try_borrow().map_err(|_| borrow_err())?;
            meter.charge_work(sort_work(&items))?;
            meter.alloc_elems(items.len(), size_of::<i64>())?;
            Value::from_array(Array::Int(items.sorted_indices()?))
        }
        B::ArrayReverse => {
            let a = arr(args, 0)?;
            let mut items = a.try_borrow_mut().map_err(|_| borrow_err())?;
            meter.charge_work(items.len())?;
            items.reverse();
            Value::Unit
        }
        B::MapLen => {
            let m = map(args, 0)?;
            let len = m.try_borrow().map_err(|_| borrow_err())?.len();
            Value::Int(i64::try_from(len).unwrap_or(i64::MAX))
        }
        B::MapHas => {
            let k = key(args, 1)?;
            let m = map(args, 0)?.try_borrow().map_err(|_| borrow_err())?;
            Value::Bool(m.get_ref(k).is_some())
        }
        B::MapGet => {
            let k = key(args, 1)?;
            let m = map(args, 0)?.try_borrow().map_err(|_| borrow_err())?;
            match m.get_ref(k) {
                Some(v) => v.clone(),
                None => args.get(2).cloned().ok_or_else(|| TYPE_FAULT.to_string())?,
            }
        }
        B::MapSet => {
            let v = args.get(2).cloned().ok_or_else(|| TYPE_FAULT.to_string())?;
            let k = args.get(1).ok_or_else(|| TYPE_FAULT.to_string())?;
            map_set(map(args, 0)?, k, v, meter)?;
            Value::Unit
        }
        B::MapRemove => {
            let k = key(args, 1)?;
            let mut m = map(args, 0)?.try_borrow_mut().map_err(|_| borrow_err())?;
            Value::Bool(m.remove_ref(k).is_some())
        }
        B::MapKeys | B::MapValues => {
            let mut m = map(args, 0)?.try_borrow_mut().map_err(|_| borrow_err())?;
            meter.alloc(m.len().saturating_mul(size_of::<Value>()))?;
            let items = if b == B::MapKeys {
                m.keys_sorted()
            } else {
                m.values_sorted()
            };
            Value::array(items)
        }
        B::MapClear => {
            let mut m = map(args, 0)?.try_borrow_mut().map_err(|_| borrow_err())?;
            meter.charge_work(m.len())?;
            m.clear();
            Value::Unit
        }
        // Handled by `pure1`, `pure2` and `pure_window` above.
        B::FloatToInt
        | B::BoolToInt
        | B::BoolToFloat
        | B::Sin
        | B::Cos
        | B::Tan
        | B::Asin
        | B::Acos
        | B::Atan
        | B::Sqrt
        | B::AbsInt
        | B::AbsFloat
        | B::Floor
        | B::Ceil
        | B::Round
        | B::Exp
        | B::Ln
        | B::Log10
        | B::SignInt
        | B::SignFloat
        | B::Radians
        | B::Degrees
        | B::Vec2Length
        | B::Vec2LengthSq
        | B::Vec2Normalized
        | B::Vec3Length
        | B::Vec3LengthSq
        | B::Vec3Normalized
        | B::QuatNormalized
        | B::QuatInverse
        | B::QuatToEuler
        | B::Atan2
        | B::MinInt
        | B::MinFloat
        | B::MaxInt
        | B::MaxFloat
        | B::Pow
        | B::Vec2New
        | B::Vec2Dot
        | B::Vec2Distance
        | B::Vec3Dot
        | B::Vec3Cross
        | B::Vec3Distance
        | B::QuatRotate
        | B::Vec3New
        | B::ClampInt
        | B::ClampFloat
        | B::Lerp
        | B::Vec2Lerp
        | B::Vec3Lerp
        | B::QuatNew => return fault(),
        B::EntityValid => match args.first() {
            Some(Value::Entity(e)) => Value::Bool(*e != INVALID_ENTITY),
            _ => return fault(),
        },
    })
}

/// `push`: appends `item` to the array `a`. Shared by the builtin and the
/// `ArrayPush` instruction so both enforce the same limit and charge.
pub(crate) fn array_push(a: Option<&Value>, item: Value, meter: &mut Meter) -> Result<(), String> {
    let Some(Value::Array(a)) = a else {
        return fault();
    };
    let mut items = a.try_borrow_mut().map_err(|_| borrow_err())?;
    if items.len() >= MAX_ARRAY_LEN {
        return Err(format!(
            "array too large (the limit is {MAX_ARRAY_LEN} elements)"
        ));
    }
    match items.push_fitting(item) {
        // The common case: the element fits the storage. It is charged
        // after the push, which is undone if the charge fails.
        Ok(size) => {
            if let Err(e) = meter.alloc_elems(1, size) {
                items.pop();
                return Err(e);
            }
        }
        Err(item) => {
            meter.alloc_elems(1, items.kind_after_store(&item).elem_size())?;
            items.push(item);
        }
    }
    Ok(())
}

pub(crate) fn borrow_err() -> String {
    "array is currently borrowed by the host".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(b: Builtin, args: &[Value]) -> Result<Value, String> {
        exec(b, args, &mut Rng::new(1), &mut Meter::unlimited())
    }

    #[test]
    fn method_name_lists_match_the_resolver() {
        // Every listed name resolves (tooling lists them as completions)...
        let samples = [
            Type::Vec2,
            Type::Vec3,
            Type::Quat,
            Type::Str,
            Type::array(Type::Str),
            Type::map(Type::Str, Type::Int),
            Type::Entity,
        ];
        for ty in &samples {
            for name in method_names(ty) {
                assert!(has_method(ty, name), "{ty}.{name}");
            }
        }
        // ...and every method that resolves is listed.
        let every: Vec<&str> = samples
            .iter()
            .flat_map(|t| method_names(t).iter().copied())
            .collect();
        for ty in &samples {
            for name in &every {
                if method(ty, name).is_some() {
                    assert!(method_names(ty).contains(name), "{ty}.{name} is not listed");
                }
            }
        }
        // `join` is listed for every array but only resolves on `[str]`,
        // `sort` only on arrays of numbers or strings.
        assert!(method(&Type::array(Type::Int), "join").is_none());
        for elem in [Type::Int, Type::Float, Type::Str] {
            assert!(method(&Type::array(elem.clone()), "sort").is_some());
            assert!(method(&Type::array(elem), "sorted_indices").is_some());
        }
        for elem in [Type::Bool, Type::Vec3, Type::Entity, Type::array(Type::Int)] {
            assert!(method(&Type::array(elem.clone()), "sort").is_none());
            assert!(method(&Type::array(elem.clone()), "sorted_indices").is_none());
            assert!(method(&Type::array(elem), "reverse").is_some());
        }
    }

    #[test]
    fn sorting_builtins() {
        let a = Value::array(vec![
            Value::Float(3.0),
            Value::Float(-1.0),
            Value::Float(2.0),
        ]);
        let order = run(Builtin::ArraySortedIndices, std::slice::from_ref(&a)).unwrap();
        assert_eq!(order.to_string(), "[1, 2, 0]");
        assert_eq!(
            order.as_array().unwrap().borrow().kind(),
            crate::array::ArrayKind::Int
        );
        assert_eq!(
            a.to_string(),
            "[3.0, -1.0, 2.0]",
            "sorted_indices keeps the array"
        );
        assert_eq!(
            run(Builtin::ArraySort, std::slice::from_ref(&a)),
            Ok(Value::Unit)
        );
        assert_eq!(a.to_string(), "[-1.0, 2.0, 3.0]");
        run(Builtin::ArrayReverse, std::slice::from_ref(&a)).unwrap();
        assert_eq!(a.to_string(), "[3.0, 2.0, -1.0]");

        let nan = Value::array(vec![Value::Float(f64::NAN), Value::Float(1.0)]);
        let e = run(Builtin::ArraySort, std::slice::from_ref(&nan)).unwrap_err();
        assert!(e.contains("NaN"), "{e}");

        // A host borrow makes the call fail instead of racing it.
        let held = a.as_array().unwrap().borrow_mut();
        for b in [
            Builtin::ArraySort,
            Builtin::ArraySortedIndices,
            Builtin::ArrayReverse,
        ] {
            assert!(run(b, std::slice::from_ref(&a)).is_err(), "{b:?}");
        }
        drop(held);
        assert_eq!(run(Builtin::ArraySort, &[]), Err(TYPE_FAULT.into()));
    }

    #[test]
    fn sorting_is_metered() {
        let big = Value::array((0..100_000).rev().map(Value::Int).collect());
        let config = crate::vm::VmConfig {
            instruction_budget: Some(1000),
            ..crate::vm::VmConfig::default()
        };
        let mut meter = Meter::new(&config, 0);
        let e = exec(
            Builtin::ArraySort,
            std::slice::from_ref(&big),
            &mut Rng::new(1),
            &mut meter,
        )
        .unwrap_err();
        assert!(e.contains("instruction budget"), "{e}");
        assert_eq!(
            big.as_array().unwrap().borrow().first(),
            Some(Value::Int(99_999)),
            "nothing changes when the budget runs out"
        );
        // The index array counts against the allocation budget.
        let config = crate::vm::VmConfig {
            max_allocation_bytes: Some(1000),
            ..crate::vm::VmConfig::default()
        };
        let mut meter = Meter::new(&config, 0);
        let e = exec(
            Builtin::ArraySortedIndices,
            std::slice::from_ref(&big),
            &mut Rng::new(1),
            &mut meter,
        )
        .unwrap_err();
        assert!(e.contains("memory limit"), "{e}");
    }

    #[test]
    fn overload_resolution() {
        assert!(matches!(
            module_fn("math", "abs", &[Type::Int]),
            Some(Sig::Call {
                builtin: Builtin::AbsInt,
                ..
            })
        ));
        assert!(matches!(
            module_fn("math", "abs", &[Type::Float]),
            Some(Sig::Call {
                builtin: Builtin::AbsFloat,
                ..
            })
        ));
        assert!(matches!(
            module_fn("math", "min", &[Type::Int, Type::Float]),
            Some(Sig::Call {
                builtin: Builtin::MinFloat,
                ..
            })
        ));
        assert!(module_fn("math", "nope", &[]).is_none());
        assert!(matches!(
            global_fn("assert", 2),
            Some(Sig::Call {
                builtin: Builtin::AssertMsg,
                ..
            })
        ));
        assert_eq!(component_index(&Type::Vec2, "z"), None);
        assert_eq!(component_index(&Type::Quat, "w"), Some(3));
        assert!(has_method(&Type::Entity, "valid"));
    }

    #[test]
    fn type_faults_are_errors_not_panics() {
        assert_eq!(run(Builtin::Sin, &[Value::Int(1)]), Err(TYPE_FAULT.into()));
        assert_eq!(run(Builtin::ArrayPush, &[]), Err(TYPE_FAULT.into()));
        assert_eq!(run(Builtin::ToStr, &[]), Err(TYPE_FAULT.into()));
    }

    #[test]
    fn array_operations() {
        let a = Value::array(vec![Value::Int(1)]);
        run(Builtin::ArrayPush, &[a.clone(), Value::Int(2)]).unwrap();
        run(
            Builtin::ArrayInsert,
            &[a.clone(), Value::Int(0), Value::Int(0)],
        )
        .unwrap();
        assert_eq!(a.to_string(), "[0, 1, 2]");
        assert_eq!(
            run(Builtin::ArrayRemove, &[a.clone(), Value::Int(1)]),
            Ok(Value::Int(1))
        );
        assert!(
            run(Builtin::ArrayRemove, &[a.clone(), Value::Int(5)])
                .unwrap_err()
                .contains("out of bounds")
        );
        assert!(
            run(
                Builtin::ArrayInsert,
                &[a.clone(), Value::Int(-1), Value::Int(0)]
            )
            .is_err()
        );
        assert_eq!(
            run(Builtin::ArrayContains, &[a.clone(), Value::Int(2)]),
            Ok(Value::Bool(true))
        );
        run(Builtin::ArrayClear, std::slice::from_ref(&a)).unwrap();
        assert_eq!(
            run(Builtin::ArrayPop, &[a]).unwrap_err(),
            "pop from an empty array"
        );
    }

    #[test]
    fn pushes_over_the_allocation_budget_change_nothing() {
        let config = crate::vm::VmConfig {
            max_allocation_bytes: Some(20),
            ..crate::vm::VmConfig::default()
        };
        let mut meter = Meter::new(&config, 0);
        let a = Value::array(vec![]);
        for i in 0..2 {
            array_push(Some(&a), Value::Int(i), &mut meter).unwrap();
        }
        // 16 of 20 bytes used: a third int (8 bytes) does not fit.
        let e = array_push(Some(&a), Value::Int(2), &mut meter).unwrap_err();
        assert!(e.contains("memory limit"), "{e}");
        assert_eq!(a.to_string(), "[0, 1]");
        // Neither does a value that changes the storage kind.
        let mut meter = Meter::new(&config, 0);
        let e = array_push(Some(&a), Value::str("x"), &mut meter).unwrap_err();
        assert!(e.contains("memory limit"), "{e}");
        assert_eq!(a.to_string(), "[0, 1]");
        assert_eq!(
            a.as_array().unwrap().borrow().kind(),
            crate::array::ArrayKind::Int
        );
    }

    #[test]
    fn quaternion_helpers() {
        let q = look_rotation(Vec3::X, Vec3::Y);
        assert!((q * Vec3::NEG_Z).abs_diff_eq(Vec3::X, 1e-5));
        let q = look_rotation(Vec3::Y, Vec3::Y);
        assert!((q * Vec3::NEG_Z).abs_diff_eq(Vec3::Y, 1e-5));
        assert_eq!(look_rotation(Vec3::ZERO, Vec3::Y), Quat::IDENTITY);
        assert_eq!(
            safe_normalize_quat(Quat::from_xyzw(0.0, 0.0, 0.0, 0.0)),
            Quat::IDENTITY
        );
        let r = run(
            Builtin::QuatFromEuler,
            &[Value::Float(0.3), Value::Float(0.5), Value::Float(-0.2)],
        )
        .unwrap();
        let e = run(Builtin::QuatToEuler, &[r]).unwrap().as_vec3().unwrap();
        assert!(e.abs_diff_eq(Vec3::new(0.3, 0.5, -0.2), 1e-5), "{e}");
    }

    #[test]
    fn map_operations() {
        let m = Value::empty_map();
        run(
            Builtin::MapSet,
            &[m.clone(), Value::str("b"), Value::Int(2)],
        )
        .unwrap();
        run(
            Builtin::MapSet,
            &[m.clone(), Value::str("a"), Value::Int(1)],
        )
        .unwrap();
        run(
            Builtin::MapSet,
            &[m.clone(), Value::str("a"), Value::Int(5)],
        )
        .unwrap();
        assert_eq!(
            run(Builtin::MapLen, std::slice::from_ref(&m)),
            Ok(Value::Int(2))
        );
        assert_eq!(
            run(Builtin::MapHas, &[m.clone(), Value::str("a")]),
            Ok(Value::Bool(true))
        );
        assert_eq!(
            run(
                Builtin::MapGet,
                &[m.clone(), Value::str("zz"), Value::Int(-1)]
            ),
            Ok(Value::Int(-1))
        );
        assert_eq!(
            run(Builtin::MapKeys, std::slice::from_ref(&m))
                .unwrap()
                .to_string(),
            "[\"a\", \"b\"]"
        );
        assert_eq!(
            run(Builtin::MapValues, std::slice::from_ref(&m))
                .unwrap()
                .to_string(),
            "[5, 2]"
        );
        assert_eq!(
            run(Builtin::MapRemove, &[m.clone(), Value::str("a")]),
            Ok(Value::Bool(true))
        );
        assert_eq!(
            run(Builtin::MapRemove, &[m.clone(), Value::str("a")]),
            Ok(Value::Bool(false))
        );
        run(Builtin::MapClear, std::slice::from_ref(&m)).unwrap();
        assert_eq!(m.to_string(), "{}");
        assert_eq!(
            run(Builtin::MapHas, &[m, Value::Float(1.0)]),
            Err(TYPE_FAULT.into())
        );
        assert!(missing_key(&Value::str("x")).contains("key \"x\" not found"));
        assert!(missing_key(&Value::str(&"y".repeat(500))).len() < 200);
    }

    #[test]
    fn ints_format_like_to_string_and_are_charged_their_length() {
        let mut meter = Meter::unlimited();
        for i in [
            0,
            7,
            -7,
            10,
            99,
            100,
            12345,
            i64::MAX,
            i64::MIN,
            i64::MIN + 1,
        ] {
            let before = meter.heap;
            let v = int_to_str(i, &mut meter).unwrap();
            assert_eq!(v, Value::str(&i.to_string()));
            assert_eq!(before - meter.heap, i.to_string().len() as u64);
            assert_eq!(format_value(&Value::Int(i), &mut meter).unwrap(), v);
        }
        let mut tight = Meter::unlimited();
        tight.heap = 3;
        assert!(int_to_str(1234, &mut tight).is_err());
    }

    #[test]
    fn strings_are_built_in_a_shared_buffer_that_may_be_in_use() {
        let a = build_str(|s| s.push_str("abc"));
        // Building inside a build does not share the buffer.
        let b = build_str(|s| {
            s.push('x');
            let inner = build_str(|t| t.push_str("inner"));
            s.push_str(&inner);
        });
        assert_eq!((&*a, &*b), ("abc", "xinner"));
        // A huge string does not leave its buffer behind.
        let big = build_str(|s| s.push_str(&"z".repeat(1 << 20)));
        assert_eq!(big.len(), 1 << 20);
        assert_eq!(&*build_str(|s| s.push('k')), "k");
    }

    #[test]
    fn precision_formatting() {
        assert_eq!(
            run(Builtin::ToStrPrec, &[Value::Float(1.23456), Value::Int(2)]),
            Ok(Value::str("1.23"))
        );
        assert_eq!(
            run(
                Builtin::ToStrPrec,
                &[Value::Vec2(Vec2::new(1.0, 0.5)), Value::Int(1)]
            ),
            Ok(Value::str("vec2(1.0, 0.5)"))
        );
        assert_eq!(
            run(Builtin::ToStrPrec, &[Value::Float(2.0), Value::Int(0)]),
            Ok(Value::str("2"))
        );
    }

    #[test]
    fn string_limits() {
        assert!(make_str("x".repeat(MAX_STRING_LEN + 1)).is_err());
        assert!(make_str("x".to_string()).is_ok());
    }
}
