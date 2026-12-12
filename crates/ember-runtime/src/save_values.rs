//! Script values of any savable type as save values and back, for
//! `save.set_value`/`save.get_value` and their `prefs.*` twins.
//!
//! The typed accessors (`set_int`, `set_ints`, `set_int_map`, ...) cover
//! scalars and one level of containers. Game state usually lives in script
//! `struct`s holding arrays of other structs; those are saved through
//! generic host functions (`spark::HostRegistry::generic_function`), which
//! see the static type of the value at each call. The mapping keeps save
//! files readable in the editor and stable across game updates:
//!
//! | Spark | Save value |
//! |-------|-----------|
//! | `int`, `float`, `bool`, `str`, `vec2`, `vec3` | the same |
//! | `quat` | list of 4 floats (`x, y, z, w`) |
//! | `[T]` | list |
//! | `{K: V}` | map; `int` and `bool` keys as their text (`"3"`, `"true"`) |
//! | `struct` | map of field name to value |
//! | `enum` | the variant's name (`"Hard"`) for variants without values, else a map `{"variant": "Hit", "values": [...]}` |
//!
//! Entities cannot be saved (handles are not stable across runs); the
//! compiler rejects them at the call. Reading converts by the type of the
//! default argument. Structs are read leniently so a game can add fields
//! after saves exist: a missing field takes the default's value (or the
//! field's declared default inside arrays and maps, where there is no
//! default value), extra keys are ignored, and a field holding the wrong
//! type falls back the same way and is reported. Anything else that does
//! not match (a list element of the wrong type, an unknown enum variant)
//! makes the read return the whole default.

use std::collections::BTreeMap;

use ember_core::glam::{Quat, Vec2, Vec3};
use ember_core::save::{MAX_SAVE_BYTES, MAX_VALUE_DEPTH, SaveValue};
use spark::types::{EnumType, StructType};
use spark::{MapKey, Type, Value};

/// `generic_function` filter: the types `set_value`/`get_value` accept.
pub(crate) fn savable(ty: &Type) -> Result<(), String> {
    // Script types cannot contain themselves, so the walk ends.
    match ty {
        Type::Entity => Err(
            "entity handles change between runs; save something that identifies the entity (a name or an id you assign)"
                .into(),
        ),
        Type::Unit => Err("it has no value".into()),
        Type::Array(e) => savable(e),
        Type::Map(kv) => savable(&kv.0).and_then(|()| savable(&kv.1)),
        Type::Struct(s) => s.fields().iter().try_for_each(|f| savable(f.ty())),
        Type::Enum(e) => e
            .variants()
            .iter()
            .flat_map(|v| v.fields())
            .try_for_each(savable),
        _ => Ok(()),
    }
}

/// Converts a script value of type `ty` to a save value.
///
/// # Errors
/// The value nests deeper than a save can hold, is too large to ever fit in
/// a save (shared arrays can make a small value expand), holds an entity or
/// is in use (an array being iterated). Non-finite floats are left to
/// `SaveData::set`, which reports them with the key.
pub(crate) fn to_save(value: &Value, ty: &Type) -> Result<SaveValue, String> {
    let mut budget = MAX_SAVE_BYTES;
    Writer {
        budget: &mut budget,
    }
    .write(value, ty, 1)
}

struct Writer<'a> {
    /// Remaining size: one per value plus string bytes. A save is at most
    /// `MAX_SAVE_BYTES` bytes and every value takes at least one.
    budget: &'a mut usize,
}

impl Writer<'_> {
    fn spend(&mut self, n: usize) -> Result<(), String> {
        *self.budget = self.budget.checked_sub(n).ok_or_else(|| {
            format!("the value is too large to save (a save holds at most {MAX_SAVE_BYTES} bytes)")
        })?;
        Ok(())
    }

    fn write(&mut self, value: &Value, ty: &Type, depth: usize) -> Result<SaveValue, String> {
        self.spend(1)?;
        let nested = |depth: usize| {
            // A list or map at `depth` (the value itself is at 1).
            if depth > MAX_VALUE_DEPTH {
                Err(format!(
                    "the value nests deeper than {MAX_VALUE_DEPTH} levels"
                ))
            } else {
                Ok(depth + 1)
            }
        };
        let mismatch = || {
            format!(
                "internal error: a `{}` value for type `{ty}`",
                value.kind_name()
            )
        };
        Ok(match (value, ty) {
            (Value::Int(i), _) => SaveValue::Int(*i),
            (Value::Float(f), _) => SaveValue::Float(*f),
            (Value::Bool(b), _) => SaveValue::Bool(*b),
            (Value::Str(s), _) => {
                self.spend(s.len())?;
                SaveValue::Str(s.to_string())
            }
            (Value::Vec2(v), _) => SaveValue::Vec2(v.to_array()),
            (Value::Vec3(v), _) => SaveValue::Vec3(v.to_array()),
            (Value::Quat(q), _) => {
                nested(depth)?;
                SaveValue::List(
                    [q.x, q.y, q.z, q.w]
                        .into_iter()
                        .map(|c| SaveValue::Float(f64::from(c)))
                        .collect(),
                )
            }
            (Value::Array(items), Type::Array(elem)) => {
                let depth = nested(depth)?;
                let items = items
                    .try_borrow()
                    .map_err(|_| "the array is in use".to_string())?;
                let mut out = Vec::with_capacity(items.len().min(*self.budget));
                for v in items.iter() {
                    out.push(self.write(&v, elem, depth)?);
                }
                SaveValue::List(out)
            }
            (Value::Map(map), Type::Map(kv)) => {
                let depth = nested(depth)?;
                let map = map
                    .try_borrow()
                    .map_err(|_| "the map is in use".to_string())?;
                let mut out = BTreeMap::new();
                for (k, v) in map.iter() {
                    let key = match k {
                        MapKey::Str(s) => s.to_string(),
                        MapKey::Int(i) => i.to_string(),
                        MapKey::Bool(b) => b.to_string(),
                        MapKey::Entity(_) => return Err("entity keys cannot be saved".into()),
                    };
                    self.spend(key.len())?;
                    out.insert(key, self.write(v, &kv.1, depth)?);
                }
                SaveValue::Map(out)
            }
            (Value::Struct(s), Type::Struct(t)) => {
                let depth = nested(depth)?;
                let mut out = BTreeMap::new();
                for (f, v) in t.fields().iter().zip(s.fields()) {
                    self.spend(f.name().len())?;
                    out.insert(f.name().to_string(), self.write(v, f.ty(), depth)?);
                }
                SaveValue::Map(out)
            }
            (Value::Enum(e), Type::Enum(t)) => {
                let def = t.variants().get(e.tag() as usize).ok_or_else(mismatch)?;
                self.spend(def.name().len())?;
                if def.fields().is_empty() {
                    SaveValue::Str(def.name().to_string())
                } else {
                    let depth = nested(depth)?;
                    let inner = nested(depth)?;
                    let mut values = Vec::with_capacity(def.fields().len());
                    for (v, t) in e.payload().iter().zip(def.fields()) {
                        values.push(self.write(v, t, inner)?);
                    }
                    SaveValue::Map(BTreeMap::from([
                        (
                            "variant".to_string(),
                            SaveValue::Str(def.name().to_string()),
                        ),
                        ("values".to_string(), SaveValue::List(values)),
                    ]))
                }
            }
            (Value::Entity(_), _) => return Err("entities cannot be saved".into()),
            _ => return Err(mismatch()),
        })
    }
}

/// Converts a stored value to a script value of type `ty`, falling back to
/// `default` (a value of `ty`) as described in the module docs. Returns the
/// value and the paths (`.items[2].count`) of struct fields that held the
/// wrong type and were replaced; `None` when the stored value does not
/// match at all (the caller then uses `default`).
pub(crate) fn from_save(
    stored: &SaveValue,
    ty: &Type,
    default: &Value,
) -> Option<(Value, Vec<String>)> {
    let mut replaced = Vec::new();
    let v = read(stored, ty, Some(default), &mut String::new(), &mut replaced)?;
    Some((v, replaced))
}

/// The most replaced fields a read reports.
const MAX_REPORTED: usize = 8;

fn read(
    stored: &SaveValue,
    ty: &Type,
    fallback: Option<&Value>,
    path: &mut String,
    replaced: &mut Vec<String>,
) -> Option<Value> {
    Some(match (stored, ty) {
        (SaveValue::Int(i), Type::Int) => Value::Int(*i),
        (SaveValue::Float(f), Type::Float) => Value::Float(*f),
        // `set_value(k, 2.0)` is a float, but hand-edited saves may say `2`.
        (SaveValue::Int(i), Type::Float) => Value::Float(*i as f64),
        (SaveValue::Bool(b), Type::Bool) => Value::Bool(*b),
        (SaveValue::Str(s), Type::Str) => Value::str(s),
        (SaveValue::Vec2(v), Type::Vec2) => Value::Vec2(Vec2::from_array(*v)),
        (SaveValue::Vec3(v), Type::Vec3) => Value::Vec3(Vec3::from_array(*v)),
        // Data assets and hand-edited files write vectors as lists.
        (SaveValue::List(c), Type::Vec2 | Type::Vec3) => {
            let c: Vec<f32> = c
                .iter()
                .map(|v| match v {
                    SaveValue::Float(f) => Some(*f as f32),
                    SaveValue::Int(i) => Some(*i as f32),
                    _ => None,
                })
                .collect::<Option<_>>()?;
            match (ty, &c[..]) {
                (Type::Vec2, &[x, y]) if x.is_finite() && y.is_finite() => {
                    Value::Vec2(Vec2::new(x, y))
                }
                (Type::Vec3, &[x, y, z]) if x.is_finite() && y.is_finite() && z.is_finite() => {
                    Value::Vec3(Vec3::new(x, y, z))
                }
                _ => return None,
            }
        }
        (SaveValue::List(c), Type::Quat) => {
            let c: Vec<f32> = c
                .iter()
                .map(|v| match v {
                    SaveValue::Float(f) => Some(*f as f32),
                    SaveValue::Int(i) => Some(*i as f32),
                    _ => None,
                })
                .collect::<Option<_>>()?;
            let [x, y, z, w] = c[..] else { return None };
            let q = Quat::from_xyzw(x, y, z, w);
            if !q.is_finite() {
                return None;
            }
            Value::Quat(q.into())
        }
        (SaveValue::List(items), Type::Array(elem)) => {
            let len = path.len();
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                path.push_str(&format!("[{i}]"));
                let v = read(item, elem, None, path, replaced);
                path.truncate(len);
                out.push(v?);
            }
            Value::array(out)
        }
        (SaveValue::Map(entries), Type::Map(kv)) => {
            let len = path.len();
            let mut out = Vec::with_capacity(entries.len());
            for (k, item) in entries {
                let key = match &kv.0 {
                    Type::Str => Value::str(k),
                    Type::Int => Value::Int(k.parse().ok()?),
                    Type::Bool => Value::Bool(k.parse().ok()?),
                    _ => return None,
                };
                path.push_str(&format!("[{k:?}]"));
                let v = read(item, &kv.1, None, path, replaced);
                path.truncate(len);
                out.push((key, v?));
            }
            Value::map(out)
        }
        (SaveValue::Map(entries), Type::Struct(t)) => {
            read_struct(entries, t, fallback, path, replaced)?
        }
        (SaveValue::Str(name), Type::Enum(t)) => read_variant(t, name, &[], path, replaced)?,
        (SaveValue::Map(entries), Type::Enum(t)) => {
            let Some(SaveValue::Str(name)) = entries.get("variant") else {
                return None;
            };
            let values = match entries.get("values") {
                Some(SaveValue::List(values)) => values.as_slice(),
                None => &[],
                Some(_) => return None,
            };
            read_variant(t, name, values, path, replaced)?
        }
        _ => return None,
    })
}

fn read_struct(
    entries: &BTreeMap<String, SaveValue>,
    t: &std::rc::Rc<StructType>,
    fallback: Option<&Value>,
    path: &mut String,
    replaced: &mut Vec<String>,
) -> Option<Value> {
    let fallback = fallback.and_then(Value::as_struct);
    let len = path.len();
    let mut fields = Vec::with_capacity(t.fields().len());
    for (i, f) in t.fields().iter().enumerate() {
        // The default value's field, else the declared default.
        let field_default = fallback
            .and_then(|s| s.fields().get(i))
            .unwrap_or_else(|| f.default());
        let value = match entries.get(f.name()) {
            None => None,
            Some(stored) => {
                path.push('.');
                path.push_str(f.name());
                let v = read(stored, f.ty(), Some(field_default), path, replaced);
                if v.is_none() && replaced.len() < MAX_REPORTED {
                    replaced.push(path.clone());
                }
                path.truncate(len);
                v
            }
        };
        fields.push(value.unwrap_or_else(|| field_default.deep_clone()));
    }
    Value::new_struct(t, &fields)
}

fn read_variant(
    t: &std::rc::Rc<EnumType>,
    name: &str,
    values: &[SaveValue],
    path: &mut String,
    replaced: &mut Vec<String>,
) -> Option<Value> {
    let index = t.variants().iter().position(|v| v.name() == name)?;
    let def = &t.variants()[index];
    if def.fields().len() != values.len() {
        return None;
    }
    let payload = values
        .iter()
        .zip(def.fields())
        .map(|(v, ty)| read(v, ty, None, path, replaced))
        .collect::<Option<Vec<_>>>()?;
    Value::new_enum(t, index, &payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spark::{HostRegistry, Instance, Vm, compile};
    use std::rc::Rc;

    /// Runs `body` in a script declaring `decls`; every `keep(v)` call
    /// records the value and its static type.
    fn values(decls: &str, body: &str) -> Vec<(Value, Type)> {
        type Kept = Vec<(Value, Type)>;
        let mut r: HostRegistry<Kept> = HostRegistry::new();
        r.generic_function(
            "t",
            "keep",
            &[None],
            Some(Type::Unit),
            |_| Ok(()),
            |k: &mut Kept, a: &[Value], ty: &Type| {
                k.push((a[0].clone(), ty.clone()));
                Ok(Value::Unit)
            },
        )
        .unwrap();
        let src = format!("{decls}\nfn run() {{\n{body}\n}}");
        let module = match compile(&src, "t.spk", &r) {
            Ok(m) => Rc::new(m),
            Err(d) => panic!("{}", spark::render_all(&d, &src, "t.spk")),
        };
        let mut vm = Vm::new();
        let mut kept = Vec::new();
        let mut inst = Instance::new(module, 1);
        inst.init_globals(&mut vm, &mut kept).unwrap();
        inst.call(&mut vm, "run", &[], &mut kept).unwrap();
        kept
    }

    const DECLS: &str = "
struct Item { name: str, count: int = 1, tint: vec3 }
enum Mode { Easy, Hard, Custom(float, [int]) }
struct Game {
    items: [Item]
    mode: Mode
    seen: {int: bool}
    flags: {bool: str}
    facing: quat
    grid: [[vec2]]
}";

    #[test]
    fn values_map_to_readable_save_values() {
        let kept = values(
            DECLS,
            "t.keep(Game { items: [Item { name: \"a\", count: 2 }], mode: Mode.Custom(0.5, [3]), seen: {4: true}, flags: {false: \"x\"}, grid: [[vec2(1, 2)]] })
             t.keep(Mode.Hard)",
        );
        let game = to_save(&kept[0].0, &kept[0].1).unwrap();
        let SaveValue::Map(g) = &game else {
            panic!("{game:?}")
        };
        assert_eq!(
            g["items"],
            SaveValue::List(vec![SaveValue::Map(BTreeMap::from([
                ("name".into(), SaveValue::Str("a".into())),
                ("count".into(), SaveValue::Int(2)),
                ("tint".into(), SaveValue::Vec3([0.0; 3])),
            ]))])
        );
        assert_eq!(
            g["mode"],
            SaveValue::Map(BTreeMap::from([
                ("variant".into(), SaveValue::Str("Custom".into())),
                (
                    "values".into(),
                    SaveValue::List(vec![
                        SaveValue::Float(0.5),
                        SaveValue::List(vec![SaveValue::Int(3)])
                    ])
                ),
            ]))
        );
        assert_eq!(
            g["seen"],
            SaveValue::Map(BTreeMap::from([("4".into(), SaveValue::Bool(true))]))
        );
        assert_eq!(
            g["flags"],
            SaveValue::Map(BTreeMap::from([(
                "false".into(),
                SaveValue::Str("x".into())
            )]))
        );
        assert_eq!(
            g["facing"],
            SaveValue::List([0.0, 0.0, 0.0, 1.0].map(SaveValue::Float).to_vec())
        );
        assert_eq!(
            g["grid"],
            SaveValue::List(vec![SaveValue::List(vec![SaveValue::Vec2([1.0, 2.0])])])
        );
        assert_eq!(
            to_save(&kept[1].0, &kept[1].1).unwrap(),
            SaveValue::Str("Hard".into()),
            "variants without values are their name"
        );

        // And back, through the type of a default.
        let (back, replaced) = from_save(&game, &kept[0].1, &kept[0].0).unwrap();
        assert!(replaced.is_empty());
        assert_eq!(to_save(&back, &kept[0].1).unwrap(), game);
        let (hard, _) = from_save(&SaveValue::Str("Hard".into()), &kept[1].1, &kept[1].0).unwrap();
        assert_eq!(hard.as_enum().unwrap().variant(), "Hard");
    }

    #[test]
    fn structs_read_leniently_and_everything_else_strictly() {
        let kept = values(
            DECLS,
            "t.keep(Item { name: \"dflt\", count: 9 })
             let empty: [Item] = []
             t.keep(empty)
             t.keep(Mode.Easy)",
        );
        let (item_ty, item_default) = (&kept[0].1, &kept[0].0);
        // A save from before `count` and `tint` existed, with an extra key.
        let old = SaveValue::Map(BTreeMap::from([
            ("name".into(), SaveValue::Str("old".into())),
            ("removed".into(), SaveValue::Int(1)),
        ]));
        let (v, replaced) = from_save(&old, item_ty, item_default).unwrap();
        let v = v.as_struct().unwrap();
        assert_eq!(v.field("name").unwrap().as_str(), Some("old"));
        assert_eq!(
            v.field("count").unwrap().as_int(),
            Some(9),
            "the default's value"
        );
        assert!(replaced.is_empty(), "missing fields are not problems");

        // A field of the wrong type is replaced and reported.
        let wrong = SaveValue::Map(BTreeMap::from([(
            "count".into(),
            SaveValue::Str("x".into()),
        )]));
        let (v, replaced) = from_save(&wrong, item_ty, item_default).unwrap();
        assert_eq!(
            v.as_struct().unwrap().field("count").unwrap().as_int(),
            Some(9)
        );
        assert_eq!(replaced, [".count"]);

        // Inside arrays there is no default value: declared defaults apply.
        let list = SaveValue::List(vec![SaveValue::Map(BTreeMap::from([(
            "name".into(),
            SaveValue::Str("n".into()),
        )]))]);
        let (v, _) = from_save(&list, &kept[1].1, &kept[1].0).unwrap();
        let first = v.as_array().unwrap().borrow().get(0).unwrap();
        assert_eq!(
            first.as_struct().unwrap().field("count").unwrap().as_int(),
            Some(1)
        );
        // Nested replacements carry their path.
        let list = SaveValue::List(vec![wrong.clone(), wrong]);
        let (_, replaced) = from_save(&list, &kept[1].1, &kept[1].0).unwrap();
        assert_eq!(replaced, ["[0].count", "[1].count"]);

        // Lists, maps and enums must match entirely.
        let mixed = SaveValue::List(vec![old, SaveValue::Int(3)]);
        assert!(from_save(&mixed, &kept[1].1, &kept[1].0).is_none());
        let mode = &kept[2];
        assert!(from_save(&SaveValue::Str("Nightmare".into()), &mode.1, &mode.0).is_none());
        let arity = SaveValue::Map(BTreeMap::from([
            ("variant".into(), SaveValue::Str("Custom".into())),
            (
                "values".into(),
                SaveValue::List(vec![SaveValue::Float(1.0)]),
            ),
        ]));
        assert!(from_save(&arity, &mode.1, &mode.0).is_none());
        assert!(from_save(&SaveValue::Int(1), item_ty, item_default).is_none());
    }

    #[test]
    fn map_keys_parse_by_type_and_quats_need_four_numbers() {
        let kept = values(
            "",
            "let a: {int: str} = {}
             t.keep(a)
             t.keep(quat.identity())",
        );
        let bad_key = SaveValue::Map(BTreeMap::from([("x".into(), SaveValue::Str("v".into()))]));
        assert!(from_save(&bad_key, &kept[0].1, &kept[0].0).is_none());
        let good = SaveValue::Map(BTreeMap::from([("-7".into(), SaveValue::Str("v".into()))]));
        let (m, _) = from_save(&good, &kept[0].1, &kept[0].0).unwrap();
        assert_eq!(to_save(&m, &kept[0].1).unwrap(), good);
        let three = SaveValue::List(vec![SaveValue::Float(0.0); 3]);
        assert!(from_save(&three, &kept[1].1, &kept[1].0).is_none());
        let ints = SaveValue::List(vec![
            SaveValue::Int(0),
            SaveValue::Int(1),
            SaveValue::Int(0),
            SaveValue::Int(0),
        ]);
        let (q, _) = from_save(&ints, &kept[1].1, &kept[1].0).unwrap();
        assert_eq!(q.as_quat().unwrap().y, 1.0);
    }

    #[test]
    fn deep_and_huge_values_are_errors() {
        let nested = |n: usize| format!("{}1{}", "[".repeat(n), "]".repeat(n));
        let (too_deep, deepest) = (nested(17), nested(16));
        let kept = values(
            "",
            &format!(
                "t.keep({too_deep})
                 var row: [int] = []
                 for i in 0..60000 {{ row.push(i) }}
                 var grid: [[int]] = []
                 for i in 0..100 {{ grid.push(row) }}
                 t.keep(grid)
                 t.keep({deepest})"
            ),
        );
        let e = to_save(&kept[0].0, &kept[0].1).unwrap_err();
        assert!(e.contains("nests deeper"), "{e}");
        // 100 references to one 60k array: 6M values, more than a save holds.
        let e = to_save(&kept[1].0, &kept[1].1).unwrap_err();
        assert!(e.contains("too large"), "{e}");
        // The deepest a save holds.
        let v = to_save(&kept[2].0, &kept[2].1).unwrap();
        let mut data = ember_core::save::SaveData::default();
        data.set("deep", v).unwrap();
    }

    #[test]
    fn savable_types() {
        let kept = values(
            "struct Leaf { tag: str, q: quat }\nstruct Node { kids: [Leaf], m: {int: Leaf} }\nstruct Who { e: entity }\nenum Target { Nobody, At(entity) }",
            "let kids: [Leaf] = []
             t.keep(Node { kids: kids, m: {} })
             let w: [Who] = []
             t.keep(w)
             t.keep(Target.Nobody)
             let m: {entity: int} = {}
             t.keep(m)",
        );
        assert!(savable(&kept[0].1).is_ok());
        for (_, ty) in &kept[1..] {
            let e = savable(ty).unwrap_err();
            assert!(e.contains("entity"), "{ty}: {e}");
        }
        assert!(savable(&Type::Quat).is_ok());
    }
}
