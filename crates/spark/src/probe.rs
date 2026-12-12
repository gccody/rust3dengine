//! Member queries for tooling (editor completion).
//!
//! An editor that completes `value.` must know the *static type* of
//! `value`, and only the type checker knows it: locals are inferred,
//! struct fields and method results have declared types, imports bring in
//! their own types. Instead of duplicating that logic in the editor, a
//! probe runs the real checker over the edited source with one extra
//! instruction: when it checks the member access whose name starts at the
//! probed offset, it records the members of the receiver — struct fields,
//! vector components, user methods, host properties and methods, builtin
//! methods — or, for `module.` and `Enum.`, the module's functions and the
//! enum's variants.
//!
//! The probe tolerates incomplete code: a dot that is not followed by a
//! name yet gets a placeholder name, and syntax errors elsewhere do not
//! stop the checker (the parser recovers). Nothing is compiled or run.

use crate::check;
use crate::host::HostRegistry;
use crate::modules::{self, ImportResolver};
use crate::parser;
use crate::types::Type;

/// What kind of member a [`Member`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MemberKind {
    /// A struct field or vector component.
    Field,
    /// A host property (`entity.position`).
    Property,
    /// A method (user, host or builtin).
    Method,
    /// A variant of an enum (`State.Idle`).
    Variant,
    /// A function of a module (`math.sin`, `input.key_down`, `util.lerp`).
    Function,
    /// A constant of an imported module.
    Constant,
    /// A type declared in an imported module.
    Type,
    /// A signal of a script handle (`h.died.connect(f)`).
    Signal,
}

impl MemberKind {
    /// Lower-case display name (`"method"`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            MemberKind::Field => "field",
            MemberKind::Property => "property",
            MemberKind::Method => "method",
            MemberKind::Variant => "variant",
            MemberKind::Function => "function",
            MemberKind::Constant => "constant",
            MemberKind::Type => "type",
            MemberKind::Signal => "signal",
        }
    }

    /// Whether completing the member inserts a call (`name(`).
    #[must_use]
    pub fn is_callable(self) -> bool {
        matches!(self, MemberKind::Method | MemberKind::Function)
    }
}

/// One member of a type or module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    /// Member name.
    pub name: String,
    /// Kind of member.
    pub kind: MemberKind,
    /// Signature or type, e.g. `(vec3, float) -> vec3`, `: float`.
    pub detail: String,
}

/// The result of a member probe.
#[derive(Clone, Debug, PartialEq)]
pub struct MemberList {
    /// Static type of the receiver; `None` when the receiver is a module or
    /// a type name (`math.`, `State.`).
    pub receiver: Option<Type>,
    /// Display name of the receiver (`"[int]"`, `"module math"`,
    /// `"enum State"`).
    pub receiver_name: String,
    /// The members, sorted by name.
    pub members: Vec<Member>,
}

/// Name inserted after a dot that is not followed by a member name yet, so
/// that `value.` parses as a member access.
const PLACEHOLDER: &str = "__probe__";

/// Lists the members available after the dot that ends right before byte
/// `offset` of `source` (so `offset` is where the member name starts).
///
/// Returns `None` when `offset` is not right after a `.`, the source is too
/// large, or the receiver's type cannot be determined (for example because
/// the receiver itself does not type check).
pub fn members_at<C>(
    source: &str,
    path: &str,
    registry: &HostRegistry<C>,
    resolver: &mut dyn ImportResolver,
    offset: usize,
) -> Option<MemberList> {
    if source.len() > crate::MAX_SOURCE_LEN
        || offset == 0
        || offset > source.len()
        || !source.is_char_boundary(offset)
        || source.as_bytes()[offset - 1] != b'.'
    {
        return None;
    }
    let starts_name = source[offset..]
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let probe_source;
    let text = if starts_name {
        source
    } else {
        probe_source = format!("{}{PLACEHOLDER}{}", &source[..offset], &source[offset..]);
        probe_source.as_str()
    };
    let offset = u32::try_from(offset).ok()?;
    let (program, diags) = parser::parse(text);
    let mut graph = modules::load(path, text, program, diags, resolver);
    let interfaces = crate::interface::extract_all(&mut graph, registry, resolver);
    check::probe_members(&graph, registry, interfaces, offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::SourceMap;
    use crate::value::Value;

    fn registry() -> HostRegistry<()> {
        let mut reg: HostRegistry<()> = HostRegistry::new();
        reg.property(
            Type::Entity,
            "position",
            Type::Vec3,
            |_: &mut (), _: &[Value]| Ok(Value::Unit),
            |_: &mut (), _: &[Value]| Ok(Value::Unit),
        )
        .unwrap();
        reg.method(
            Type::Entity,
            "look_at",
            &[Type::Vec3],
            Type::Unit,
            |_: &mut (), _: &[Value]| Ok(Value::Unit),
        )
        .unwrap();
        reg.function(
            "input",
            "key_down",
            &[Type::Str],
            Type::Bool,
            |_: &mut (), _: &[Value]| Ok(Value::Bool(false)),
        )
        .unwrap();
        reg.register_standard_hooks().unwrap();
        reg
    }

    /// Probes at the first `|` in `src` (which is removed).
    fn probe(src: &str) -> Option<MemberList> {
        probe_with(src, &mut SourceMap::new())
    }

    fn probe_with(src: &str, resolver: &mut dyn ImportResolver) -> Option<MemberList> {
        let at = src.find('|').expect("cursor marker");
        let text = format!("{}{}", &src[..at], &src[at + 1..]);
        members_at(&text, "test.spk", &registry(), resolver, at)
    }

    fn names(m: &MemberList) -> Vec<&str> {
        m.members.iter().map(|m| m.name.as_str()).collect()
    }

    #[test]
    fn script_handles_list_their_public_members() {
        let health = "signal died(by: entity)\npub var hp: float = 1.0\npub let max_hp: float = 2.0\nvar secret = 0\npub fn take_hit(n: float) -> bool {\n    return true\n}\nfn private() {\n}\n";
        let mut reg = registry();
        reg.enable_script_handles(|_: &mut (), _, _| Ok(Value::Unit));
        for src in [
            "import \"scripts/health.spk\"\nfn on_start() {\n    let h = self.script(health)\n    h.|\n}\n",
            "import \"scripts/health.spk\"\nfn on_start() {\n    self.script(health).|ta\n}\n",
        ] {
            let at = src.find('|').unwrap();
            let text = format!("{}{}", &src[..at], &src[at + 1..]);
            let mut files = SourceMap::new().with("scripts/health.spk", health);
            let m = members_at(&text, "test.spk", &reg, &mut files, at).unwrap();
            assert_eq!(
                names(&m),
                ["died", "entity", "hp", "max_hp", "take_hit", "valid"]
            );
            let get = |n: &str| m.members.iter().find(|x| x.name == n).unwrap();
            assert_eq!(get("take_hit").detail, "(n: float) -> bool");
            assert_eq!(get("take_hit").kind, MemberKind::Method);
            assert_eq!(get("died").kind, MemberKind::Signal);
            assert_eq!(get("died").detail, "(by: entity)");
            assert_eq!(get("max_hp").detail, ": float (read-only)");
        }
    }

    #[test]
    fn arrays_maps_and_strings_list_their_methods() {
        let m = probe("fn on_start() {\n    let a = [1, 2]\n    a.|\n}\n").unwrap();
        assert_eq!(m.receiver, Some(Type::array(Type::Int)));
        assert_eq!(m.receiver_name, "[int]");
        let n = names(&m);
        for want in ["len", "push", "pop", "contains", "copy", "insert", "remove"] {
            assert!(n.contains(&want), "{want} in {n:?}");
        }
        assert!(!n.contains(&"join"), "join is only for array<str>");
        let push = m.members.iter().find(|m| m.name == "push").unwrap();
        assert_eq!(push.kind, MemberKind::Method);
        assert_eq!(push.detail, "(int)");

        let m = probe("var scores = {\"a\": 1}\nfn on_start() {\n    scores.|ha\n}\n").unwrap();
        let n = names(&m);
        for want in [
            "len", "has", "get", "set", "keys", "values", "remove", "clear",
        ] {
            assert!(n.contains(&want), "{want} in {n:?}");
        }
        assert!(!n.contains(&"push"));
        let keys = m.members.iter().find(|m| m.name == "keys").unwrap();
        assert_eq!(keys.detail, "() -> [str]");

        let m = probe("fn on_start() {\n    let s = \"x\"\n    print(s.|)\n}\n").unwrap();
        let n = names(&m);
        for want in ["len", "split", "find", "substring", "replace", "to_upper"] {
            assert!(n.contains(&want), "{want} in {n:?}");
        }
        let words =
            probe("fn on_start() {\n    let w = \"a b\".split(\" \")\n    w.|\n}\n").unwrap();
        assert!(names(&words).contains(&"join"));
    }

    #[test]
    fn entities_list_host_members_and_vectors_their_components() {
        let m = probe("fn on_update(dt: float) {\n    self.|\n}\n").unwrap();
        assert_eq!(m.receiver, Some(Type::Entity));
        let n = names(&m);
        assert!(n.contains(&"position") && n.contains(&"look_at") && n.contains(&"valid"));
        assert!(n.contains(&"send"));
        let pos = m.members.iter().find(|m| m.name == "position").unwrap();
        assert_eq!(pos.kind, MemberKind::Property);
        assert_eq!(pos.detail, ": vec3");

        // A chain: the receiver is `self.position` (vec3).
        let m = probe("fn on_update(dt: float) {\n    let d = self.position.|\n}\n").unwrap();
        assert_eq!(m.receiver, Some(Type::Vec3));
        let n = names(&m);
        for want in ["x", "y", "z", "length", "normalized", "cross"] {
            assert!(n.contains(&want), "{want} in {n:?}");
        }
        assert!(!n.contains(&"w"));
    }

    #[test]
    fn precedence_and_parentheses_pick_the_right_receiver() {
        // `a + b.` completes `b`, `(a + b).` the sum.
        let m =
            probe("fn on_start() {\n    let a = 1\n    let b = \"s\"\n    let c = a + b.|\n}\n")
                .unwrap();
        assert_eq!(m.receiver, Some(Type::Str));
        let m =
            probe("fn on_start() {\n    let a = vec3(1.0, 2.0, 3.0)\n    let c = (a + a).|\n}\n")
                .unwrap();
        assert_eq!(m.receiver, Some(Type::Vec3));
        // Index and call results.
        let m = probe(
            "fn names() -> [str] {\n    return [\"a\"]\n}\nfn on_start() {\n    names()[0].|\n}\n",
        )
        .unwrap();
        assert_eq!(m.receiver, Some(Type::Str));
    }

    #[test]
    fn structs_list_fields_and_methods_enums_their_variants() {
        let src = "struct Point {\n    x: float\n    y: float\n\n    fn length() -> float {\n        return math.sqrt(this.x * this.x + this.y * this.y)\n    }\n    mut fn scale(k: float) {\n        this.x *= k\n    }\n}\nfn on_start() {\n    let p = Point { x: 1.0, y: 2.0 }\n    p.|\n}\n";
        let m = probe(src).unwrap();
        let n = names(&m);
        assert_eq!(n, vec!["length", "scale", "x", "y"], "{m:?}");
        assert_eq!(m.members[0].detail, "() -> float");
        assert_eq!(m.members[1].detail, "(float)");
        assert_eq!(m.members[2].kind, MemberKind::Field);

        let src = "enum State { Idle, Hit(int) }\nfn on_start() {\n    let s = State.|\n}\n";
        let m = probe(src).unwrap();
        assert_eq!(m.receiver, None);
        assert_eq!(m.receiver_name, "enum State");
        assert_eq!(names(&m), vec!["Hit", "Idle"]);
        assert_eq!(m.members[0].detail, "(int)");
        assert!(m.members.iter().all(|m| m.kind == MemberKind::Variant));
    }

    #[test]
    fn modules_list_their_functions() {
        let m = probe("fn on_start() {\n    let k = input.|\n}\n").unwrap();
        assert_eq!(m.receiver_name, "module input");
        assert_eq!(names(&m), vec!["key_down"]);
        assert_eq!(m.members[0].detail, "(str) -> bool");
        let m = probe("fn on_start() {\n    let x = math.|s\n}\n").unwrap();
        let n = names(&m);
        assert!(n.contains(&"sin") && n.contains(&"sqrt"), "{n:?}");
        assert!(m.members.iter().all(|m| m.kind == MemberKind::Function));

        let mut files = SourceMap::new().with(
            "scripts/util.spk",
            "const LIMIT = 3\nstruct Box { w: int }\nfn twice(x: int) -> int {\n    return x * 2\n}\n",
        );
        let m = probe_with(
            "import \"scripts/util.spk\"\nfn on_start() {\n    print(util.|)\n}\n",
            &mut files,
        )
        .unwrap();
        assert_eq!(m.receiver_name, "module util");
        assert_eq!(names(&m), vec!["Box", "LIMIT", "twice"]);
        let kinds: Vec<MemberKind> = m.members.iter().map(|m| m.kind).collect();
        assert_eq!(
            kinds,
            vec![MemberKind::Type, MemberKind::Constant, MemberKind::Function]
        );
        assert_eq!(m.members[2].detail, "(int) -> int");
    }

    #[test]
    fn broken_code_elsewhere_does_not_stop_the_probe() {
        let src = "fn broken() {\n    let = 3\n}\nfn on_start() {\n    let a = [\"x\"]\n    undefined_thing += 1\n    a.|\n}\n";
        let m = probe(src).unwrap();
        assert_eq!(m.receiver, Some(Type::array(Type::Str)));
    }

    #[test]
    fn invalid_positions_and_unknown_receivers_yield_nothing() {
        let reg = registry();
        let mut r = SourceMap::new();
        assert!(members_at("abc", "t.spk", &reg, &mut r, 0).is_none());
        assert!(members_at("abc", "t.spk", &reg, &mut r, 2).is_none());
        assert!(members_at("abc", "t.spk", &reg, &mut r, 99).is_none());
        assert!(members_at("é.", "t.spk", &reg, &mut r, 1).is_none());
        // Unknown variable: no type, no members.
        assert!(probe("fn on_start() {\n    nope.|\n}\n").is_none());
        // Numbers have no members.
        let m = probe("fn on_start() {\n    let x = 1.|\n}\n");
        assert!(m.as_ref().is_none_or(|m| m.members.is_empty()), "{m:?}");
    }

    #[test]
    fn garbage_never_panics() {
        let reg = registry();
        let mut r = SourceMap::new();
        for src in [
            ".",
            "..",
            "fn (((.",
            "struct {.",
            "a.b.c.",
            "fn on_start() { [1,2][0].",
            "match x { . }",
            "\u{1F600}.",
            "import \"missing.spk\"\nfn f() { missing.",
            "enum E { A }\nfn f() { E.A.",
        ] {
            for at in 1..=src.len() {
                if src.is_char_boundary(at) {
                    let _ = members_at(src, "t.spk", &reg, &mut r, at);
                }
            }
        }
    }
}
