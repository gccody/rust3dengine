//! Code completion for the Spark editor.
//!
//! The catalog is built from the engine's own API reference
//! (`docs/scripting-api.md`, compiled into the editor), so completions can
//! never drift from the documented API: every table row whose first cell is
//! a code span becomes an entry — `module.function(args)` rows complete
//! after `module.`, bare `name`/`name(args)` rows are entity members and
//! complete after `self.` or any entity expression. Keywords, built-in
//! types and the identifiers declared in the open file are added too.
//!
//! After a dot, completion is *type-aware*: [`complete_typed`] asks the
//! Spark type checker for the static type of the expression before the dot
//! (see [`spark::probe`]) and lists exactly that type's members — `len` and
//! `push` on arrays, `keys` on maps, fields and methods of a struct, a
//! module's functions, an enum's variants. The catalog then only supplies
//! documentation, and is the fallback when the type cannot be determined
//! (for example while the receiver itself has an error).

use std::sync::OnceLock;

/// Placeholder receivers the API reference uses for builtin value methods.
const VALUE_RECEIVERS: &[&str] = &["s", "a", "m", "parts", "target", "h"];

use crate::rpc::methods::SCRIPT_API_DOC;

/// One completion candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Text shown in the list.
    pub label: String,
    /// Text inserted (replacing the word being typed).
    pub insert: String,
    /// Signature or kind, shown dimmed.
    pub detail: String,
    /// One-line documentation.
    pub doc: String,
}

#[derive(Debug)]
struct Catalog {
    /// `module` -> functions.
    modules: Vec<(String, Vec<Item>)>,
    /// Entity properties and methods.
    members: Vec<Item>,
    /// Hooks (`fn on_update(dt: float)`).
    hooks: Vec<Item>,
}

/// Every keyword of the language (`spark::lexer::TokenKind::keyword`).
pub const KEYWORDS: &[&str] = &[
    "fn", "let", "var", "const", "export", "if", "else", "while", "for", "in", "match", "return",
    "break", "continue", "true", "false", "and", "or", "not", "self", "struct", "enum", "import",
];
/// The built-in type names.
pub const TYPES: &[&str] = &[
    "int",
    "float",
    "bool",
    "str",
    "vec2",
    "vec3",
    "quat",
    "entity",
    "coroutine",
];
const BUILTIN_MODULES: &[(&str, &[&str])] = &[
    (
        "math",
        &[
            "abs",
            "min",
            "max",
            "clamp",
            "lerp",
            "sqrt",
            "sin",
            "cos",
            "tan",
            "atan2",
            "floor",
            "ceil",
            "round",
            "sign",
            "pow",
            "random",
            "random_range",
            "pi",
        ],
    ),
    (
        "vec3",
        &["length", "normalized", "dot", "cross", "distance", "lerp"],
    ),
];

/// The language's free functions (`docs/spark/spec.md` §9.1): name,
/// signature, description.
const BUILTIN_FUNCTIONS: &[(&str, &str, &str)] = &[
    (
        "print",
        "(values...)",
        "Logs the values, joined with spaces, to the console.",
    ),
    ("vec2", "(x: float, y: float) -> vec2", "A 2D vector."),
    (
        "vec3",
        "(x: float, y: float, z: float) -> vec3",
        "A 3D vector.",
    ),
    (
        "quat",
        "(x: float, y: float, z: float, w: float) -> quat",
        "A quaternion from its raw components.",
    ),
    ("int", "(x) -> int", "Converts to an integer."),
    ("float", "(x) -> float", "Converts to a float."),
    ("str", "(x) -> str", "Converts to text."),
    (
        "assert",
        "(cond: bool, msg: str)",
        "Raises a runtime error when `cond` is false (the message is optional).",
    ),
    (
        "assert_eq",
        "(left, right, msg: str)",
        "Raises a runtime error showing both values when `left != right` (one type; the message is optional). For tests: `test \"name\" { assert_eq(score, 3) }`.",
    ),
    (
        "assert_ne",
        "(left, right, msg: str)",
        "Raises a runtime error showing both values when `left == right` (one type; the message is optional).",
    ),
    (
        "wait",
        "(seconds: float)",
        "Suspends the coroutine for `seconds` of game time (scaled by `time.set_scale`).",
    ),
    (
        "wait_realtime",
        "(seconds: float)",
        "Suspends the coroutine for `seconds` of real time (ignores the time scale).",
    ),
    (
        "wait_frames",
        "(n: int)",
        "Suspends the coroutine for `n` frames (`wait_frames(1)`: until the next frame).",
    ),
    (
        "wait_until",
        "(cond: bool)",
        "Suspends the coroutine until `cond` is true, checking once a frame.",
    ),
    (
        "wait_signal",
        "(signal)",
        "Suspends the coroutine until the signal (`opened` or `door.opened`) is emitted.",
    ),
    (
        "start",
        "(f, args...) -> coroutine",
        "Starts function `f` as a coroutine; it runs in this frame's coroutine pass, after `on_update`.",
    ),
    (
        "stop_coroutines",
        "()",
        "Stops every coroutine of this script.",
    ),
];

fn split_signature(code: &str) -> (String, String) {
    // "input.key_down(key: str)" -> ("input.key_down", "(key: str)")
    match code.find('(') {
        Some(i) => (code[..i].trim().to_string(), code[i..].trim().to_string()),
        None => (code.trim().to_string(), String::new()),
    }
}

fn catalog() -> &'static Catalog {
    static CAT: OnceLock<Catalog> = OnceLock::new();
    CAT.get_or_init(|| parse_reference(SCRIPT_API_DOC))
}

fn parse_reference(doc: &str) -> Catalog {
    let mut modules: Vec<(String, Vec<Item>)> = Vec::new();
    let mut members: Vec<Item> = Vec::new();
    let mut hooks: Vec<Item> = Vec::new();
    for line in doc.lines() {
        let Some(rest) = line.strip_prefix("| `") else {
            continue;
        };
        let cells: Vec<&str> = line
            .split('|')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .collect();
        let desc = cells.last().copied().unwrap_or("").replace('`', "");
        let first = cells.first().copied().unwrap_or(rest);
        // A cell may list alternatives: `has_tag(tag: str)` / `add_tag(tag)`.
        for code in first.split('`').skip(1).step_by(2) {
            let code = code.trim();
            if code.is_empty() {
                continue;
            }
            if let Some(h) = code.strip_prefix("fn ") {
                let (name, sig) = split_signature(h);
                hooks.push(Item {
                    label: name.clone(),
                    insert: format!("fn {name}{sig} {{"),
                    detail: sig,
                    doc: desc.clone(),
                });
                continue;
            }
            let (path, sig) = split_signature(code);
            if path.is_empty()
                || !path
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
            {
                continue;
            }
            let is_fn = !sig.is_empty();
            let mk = |name: &str| Item {
                label: name.to_string(),
                insert: if is_fn {
                    format!("{name}(")
                } else {
                    name.to_string()
                },
                detail: if is_fn {
                    sig.clone()
                } else {
                    "property".into()
                },
                doc: desc.clone(),
            };
            // `s.find(sub)`, `parts.join(sep)`, `a.copy()`: methods of
            // values (strings, arrays, maps), written with a placeholder
            // receiver in the reference; they complete after any `x.`.
            let path = match path.split_once('.') {
                Some((recv, name)) if VALUE_RECEIVERS.contains(&recv) => name.to_string(),
                _ => path,
            };
            match path.split_once('.') {
                Some((module, name)) if !name.contains('.') => {
                    let item = mk(name);
                    match modules.iter_mut().find(|(m, _)| m == module) {
                        Some((_, list)) => {
                            if !list.iter().any(|i| i.label == item.label) {
                                list.push(item);
                            }
                        }
                        None => modules.push((module.to_string(), vec![item])),
                    }
                }
                Some(_) => {}
                None => {
                    if !members.iter().any(|i| i.label == path) {
                        members.push(mk(&path));
                    }
                }
            }
        }
    }
    for (m, fns) in BUILTIN_MODULES {
        let list = match modules.iter_mut().find(|(n, _)| n == m) {
            Some((_, l)) => l,
            None => {
                modules.push((m.to_string(), Vec::new()));
                &mut modules.last_mut().expect("just pushed").1
            }
        };
        for f in *fns {
            if !list.iter().any(|i| i.label == *f) {
                list.push(Item {
                    label: f.to_string(),
                    insert: format!("{f}("),
                    detail: "built-in".into(),
                    doc: String::new(),
                });
            }
        }
    }
    Catalog {
        modules,
        members,
        hooks,
    }
}

/// Identifiers declared in a script: functions, variables, constants,
/// types, parameters, loop variables and import aliases.
pub fn local_identifiers(source: &str) -> Vec<String> {
    use spark::lexer::TokenKind as K;
    let mut out: Vec<String> = Vec::new();
    let (tokens, _) = spark::lexer::tokenize(source);
    let mut push = |name: &String| {
        if !out.contains(name) {
            out.push(name.clone());
        }
    };
    for (i, t) in tokens.iter().enumerate() {
        let prev = i.checked_sub(1).map(|p| &tokens[p].kind);
        let next = tokens.get(i + 1).map(|n| &n.kind);
        let K::Ident(name) = &t.kind else {
            continue;
        };
        let declared = matches!(
            prev,
            Some(K::Fn | K::Let | K::Var | K::Const | K::Struct | K::Enum | K::For)
        ) || matches!(prev, Some(K::Ident(w)) if w == "as");
        // `name: type` in a parameter list (`(` or `,` before it).
        let param = matches!(next, Some(K::Colon)) && matches!(prev, Some(K::LParen | K::Comma));
        if declared || param {
            push(name);
        }
    }
    out
}

/// The word being completed at byte offset `cursor`: (start byte of the
/// partial name, qualifier before the dot if any, partial name).
pub fn word_at(text: &str, cursor: usize) -> (usize, Option<String>, String) {
    let cursor = cursor.min(text.len());
    let bytes = text.as_bytes();
    let mut start = cursor;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    let partial = text[start..cursor].to_string();
    let qualifier = if start > 0 && bytes[start - 1] == b'.' {
        let mut q = start - 1;
        while q > 0
            && (bytes[q - 1].is_ascii_alphanumeric()
                || bytes[q - 1] == b'_'
                || bytes[q - 1] == b')'
                || bytes[q - 1] == b']')
        {
            q -= 1;
        }
        Some(text[q..start - 1].to_string())
    } else {
        None
    };
    (start, qualifier, partial)
}

fn rank(items: Vec<Item>, partial: &str) -> Vec<Item> {
    let p = partial.to_lowercase();
    let mut scored: Vec<(i32, Item)> = items
        .into_iter()
        .filter_map(|i| {
            let l = i.label.to_lowercase();
            let score = if l.starts_with(&p) {
                1000 - l.len() as i32
            } else if l.contains(&p) {
                500 - l.len() as i32
            } else {
                super::commands::fuzzy_score(partial, &i.label)?
            };
            Some((score, i))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.label.cmp(&b.1.label)));
    scored.into_iter().map(|(_, i)| i).take(40).collect()
}

/// The catalog's documentation for member `name` of a receiver described
/// by `receiver_name` (`"module input"`, `"entity"`, ...).
pub fn catalog_doc(receiver_name: &str, name: &str) -> String {
    let cat = catalog();
    let list = match receiver_name.strip_prefix("module ") {
        Some(m) => cat
            .modules
            .iter()
            .find(|(n, _)| n == m)
            .map(|(_, l)| l.as_slice()),
        None => Some(cat.members.as_slice()),
    };
    list.and_then(|l| l.iter().find(|i| i.label == name))
        .map(|i| i.doc.clone())
        .unwrap_or_default()
}

/// Completion items for the members found by the type checker, ranked
/// against the partial name.
pub fn member_items(list: &spark::MemberList, partial: &str) -> Vec<Item> {
    let items = list
        .members
        .iter()
        .map(|m| Item {
            label: m.name.clone(),
            insert: if m.kind.is_callable() {
                format!("{}(", m.name)
            } else {
                m.name.clone()
            },
            detail: if m.detail.is_empty() {
                m.kind.name().to_string()
            } else {
                m.detail.clone()
            },
            doc: catalog_doc(&list.receiver_name, &m.name),
        })
        .collect();
    rank(items, partial)
}

/// The last member probe of a document. Probing parses and type-checks
/// the script (and resolves its imports), far too much for every keystroke;
/// while the user types a member name after the same dot, only the name
/// changes, so the result is reused as long as the text before the name
/// and after the cursor are unchanged.
#[derive(Debug, Default)]
pub struct ProbeCache {
    key: Option<(usize, String, String)>,
    list: Option<spark::MemberList>,
    computed: usize,
}

impl ProbeCache {
    /// The members for the member name starting at byte `start` of `text`
    /// (the cursor at byte `cursor`), from the cache or from `probe`.
    pub fn get(
        &mut self,
        text: &str,
        start: usize,
        cursor: usize,
        probe: impl FnOnce() -> Option<spark::MemberList>,
    ) -> Option<spark::MemberList> {
        let start = start.min(text.len());
        let cursor = cursor.clamp(start, text.len());
        let (Some(before), Some(after)) = (text.get(..start), text.get(cursor..)) else {
            return probe();
        };
        let fresh = self
            .key
            .as_ref()
            .is_some_and(|(s, b, a)| *s == start && b == before && a == after);
        if !fresh {
            self.list = probe();
            self.key = Some((start, before.to_string(), after.to_string()));
            self.computed += 1;
        }
        self.list.clone()
    }

    /// How many probes actually ran (for tests).
    pub fn computed(&self) -> usize {
        self.computed
    }
}

/// Like [`complete`], but after a dot asks `probe` (given the byte offset
/// where the member name starts) for the receiver's members first; the
/// catalog is the fallback when `probe` returns `None`.
pub fn complete_typed(
    text: &str,
    cursor: usize,
    forced: bool,
    probe: impl FnOnce(usize) -> Option<spark::MemberList>,
) -> Vec<Item> {
    let (start, qualifier, partial) = word_at(text, cursor);
    if let Some(q) = &qualifier
        && !q.chars().next().is_some_and(|c| c.is_ascii_digit())
        && let Some(list) = probe(start)
    {
        return member_items(&list, &partial);
    }
    complete(text, cursor, forced)
}

/// The modules of the engine API and the language (`world`, `input`,
/// `math`, ...), as completion offers them after their name.
pub fn module_names() -> Vec<String> {
    catalog().modules.iter().map(|(m, _)| m.clone()).collect()
}

/// The API reference entry of an engine or built-in name as the type
/// checker spells it (`audio.play`, `entity.look_at`, `array.push`,
/// `math.sqrt`, `print`): its signature with parameter names and its
/// description. Module functions are looked up in their module; methods
/// and properties of values by their name.
pub fn api_entry(name: &str) -> Option<Item> {
    let cat = catalog();
    if let Some((module, member)) = name.rsplit_once('.') {
        if let Some((_, fns)) = cat.modules.iter().find(|(m, _)| m == module)
            && let Some(it) = fns.iter().find(|i| i.label == member)
        {
            return Some(it.clone());
        }
        return cat.members.iter().find(|i| i.label == member).cloned();
    }
    // A bare name is a free function of the language (`vec3(x, y, z)`) or
    // a member; never a module's function of the same name (`tween.vec3`),
    // which is always written with its module.
    if let Some((label, sig, doc)) = BUILTIN_FUNCTIONS.iter().find(|(n, _, _)| *n == name) {
        return Some(Item {
            label: label.to_string(),
            insert: format!("{label}("),
            detail: sig.to_string(),
            doc: doc.to_string(),
        });
    }
    cat.members.iter().find(|i| i.label == name).cloned()
}

/// Can the reference's signature `documented` (`"(a: vec3, b: vec3)"`)
/// describe the checked signature `exact` (`"lerp(vec3, vec3) -> vec3"`)?
/// Same-named functions of different receivers or modules have different
/// parameter counts; a list the checker leaves open (`"(...)"`) or a
/// variadic one matches anything.
pub fn same_arity(documented: &str, exact: &str) -> bool {
    match (param_count(documented), param_count(exact)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// The number of parameters of the first parenthesised list in `sig`, or
/// `None` when it is open-ended (`...`) or there is none.
fn param_count(sig: &str) -> Option<usize> {
    let open = sig.find('(')?;
    let mut depth = 0usize;
    let mut count = 0usize;
    let mut any = false;
    for (i, c) in sig[open + 1..].char_indices() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' | '>' if depth > 0 => depth -= 1,
            ')' => {
                let inner = &sig[open + 1..open + 1 + i];
                if inner.contains("...") {
                    return None;
                }
                return Some(if any { count + 1 } else { 0 });
            }
            ',' if depth == 0 => count += 1,
            c if !c.is_whitespace() => any = true,
            _ => {}
        }
    }
    None
}

/// Completion candidates for the word at `cursor` (byte offset).
/// `forced` (Ctrl+Space) lists candidates even for an empty word.
pub fn complete(text: &str, cursor: usize, forced: bool) -> Vec<Item> {
    let (_, qualifier, partial) = word_at(text, cursor);
    let cat = catalog();
    match qualifier {
        Some(q) => {
            if let Some((_, fns)) = cat.modules.iter().find(|(m, _)| *m == q) {
                return rank(fns.clone(), &partial);
            }
            // Any other expression before the dot: an entity (or value)
            // member. Numbers (e.g. `1.5`) never complete.
            if q.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                return Vec::new();
            }
            rank(cat.members.clone(), &partial)
        }
        None => {
            if partial.len() < 2 && !forced {
                return Vec::new();
            }
            let mut items: Vec<Item> = Vec::new();
            for k in KEYWORDS {
                items.push(Item {
                    label: k.to_string(),
                    insert: k.to_string(),
                    detail: "keyword".into(),
                    doc: String::new(),
                });
            }
            for t in TYPES {
                items.push(Item {
                    label: t.to_string(),
                    insert: t.to_string(),
                    detail: "type".into(),
                    doc: String::new(),
                });
            }
            for (t, exts) in ember_runtime::bindings::ASSET_TYPES {
                items.push(Item {
                    label: t.to_string(),
                    insert: t.to_string(),
                    detail: "asset type (a str path)".into(),
                    doc: format!(
                        "A project path to a {t} file ({}). Declare `export var x: {t}` to get a file picker in the inspector.",
                        exts.join(", ")
                    ),
                });
            }
            for (t, base) in ember_runtime::bindings::VALUE_TYPES {
                items.push(Item {
                    label: t.to_string(),
                    insert: t.to_string(),
                    detail: format!("value type (a {base})"),
                    doc: format!(
                        "A {base} the inspector edits with a colour picker. Declare `export var x: {t} = vec3(1.0, 0.5, 0.0)`."
                    ),
                });
            }
            for (m, _) in &cat.modules {
                items.push(Item {
                    label: m.clone(),
                    insert: format!("{m}."),
                    detail: "module".into(),
                    doc: String::new(),
                });
            }
            for h in &cat.hooks {
                items.push(h.clone());
            }
            for (name, sig, doc) in BUILTIN_FUNCTIONS {
                items.push(Item {
                    label: name.to_string(),
                    insert: format!("{name}("),
                    detail: sig.to_string(),
                    doc: doc.to_string(),
                });
            }
            for id in local_identifiers(text) {
                if id != partial {
                    items.push(Item {
                        label: id.clone(),
                        insert: id,
                        detail: "local".into(),
                        doc: String::new(),
                    });
                }
            }
            items.dedup_by(|a, b| a.label == b.label);
            rank(items, &partial)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_names_include_params_types_constants_and_aliases() {
        let src = "import \"scripts/ai.spk\" as brain\nconst MAX = 3\nstruct P { x: int }\nenum S { A }\n\
                   fn hit(amount: int, from: entity) {\n    for e in world.all() { let d = 1 }\n}\n";
        let ids = local_identifiers(src);
        for n in ["brain", "MAX", "P", "S", "hit", "amount", "from", "e", "d"] {
            assert!(ids.contains(&n.to_string()), "{n}: {ids:?}");
        }
        let items = complete("fn f() {\n    pri", 17, false);
        assert!(
            items
                .iter()
                .any(|i| i.label == "print" && i.insert == "print(")
        );
    }

    #[test]
    fn catalog_comes_from_the_api_reference() {
        let cat = catalog();
        let input = cat
            .modules
            .iter()
            .find(|(m, _)| m == "input")
            .expect("input module");
        assert!(
            input
                .1
                .iter()
                .any(|i| i.label == "key_down" && i.insert == "key_down(")
        );
        assert!(
            cat.members
                .iter()
                .any(|i| i.label == "position" && i.detail == "property")
        );
        assert!(cat.members.iter().any(|i| i.label == "look_at"));
        // Builtin string / array methods complete as members.
        for m in ["substring", "split", "join", "copy", "find", "replace"] {
            assert!(cat.members.iter().any(|i| i.label == m), "{m}");
        }
        assert!(!cat.modules.iter().any(|(m, _)| m == "s" || m == "parts"));
        assert!(cat.hooks.iter().any(|h| h.label == "on_update"));
        assert!(cat.modules.iter().any(|(m, _)| m == "math"));
    }

    #[test]
    fn word_and_qualifier() {
        assert_eq!(
            word_at("let a = input.ke", 16),
            (14, Some("input".into()), "ke".into())
        );
        assert_eq!(word_at("self.", 5), (5, Some("self".into()), String::new()));
        assert_eq!(word_at("prin", 4), (0, None, "prin".into()));
        assert_eq!(word_at("x", 99).2, "x");
    }

    #[test]
    fn completes_modules_members_and_locals() {
        let c = complete("input.key", 9, false);
        assert_eq!(
            c.first().map(|i| i.label.as_str()),
            Some("key_down"),
            "{c:?}"
        );
        let m = complete("self.pos", 8, false);
        assert!(m.iter().any(|i| i.label == "position"));
        let src = "var speed_boost = 1.0\nfn on_update(dt: float) {\n    spe";
        let l = complete(src, src.len(), false);
        assert!(l.iter().any(|i| i.label == "speed_boost"), "{l:?}");
        assert!(
            complete("x = 1.", 6, false).is_empty(),
            "numbers don't complete"
        );
        assert!(
            complete("a", 1, false).is_empty(),
            "too short unless forced"
        );
        assert!(!complete("a", 1, true).is_empty());
    }

    #[test]
    fn typed_completion_lists_the_receivers_members() {
        let dir = tempfile::tempdir().unwrap();
        let core = crate::core::EditorCore::open(dir.path(), true).unwrap();
        let probe = |src: &str| {
            let cursor = src.find('|').unwrap();
            let text = format!("{}{}", &src[..cursor], &src[cursor + 1..]);
            let items = complete_typed(&text, cursor, false, |at| {
                core.script_members_at("scripts/t.spk", &text, at, &Default::default())
                    .ok()
                    .flatten()
            });
            items.into_iter().map(|i| i.label).collect::<Vec<_>>()
        };
        // Arrays: their methods only, not entity members.
        let a = probe("fn on_start() {\n    let xs = [1, 2]\n    xs.|\n}\n");
        assert!(
            a.contains(&"len".to_string()) && a.contains(&"push".to_string()),
            "{a:?}"
        );
        assert!(!a.contains(&"position".to_string()), "{a:?}");
        // Maps.
        let m = probe("var hp = {\"a\": 1}\nfn on_start() {\n    hp.ke|\n}\n");
        assert_eq!(m.first().map(String::as_str), Some("keys"), "{m:?}");
        // Coroutine handles.
        let h = probe(
            "fn tick() { wait(1.0) }\nfn on_start() {\n    let h = start(tick)\n    h.|\n}\n",
        );
        let mut h = h;
        h.sort();
        assert_eq!(h, ["running", "stop"]);
        let w = complete("fn on_start() {\n    wait_fr", 27, false);
        assert!(
            w.iter()
                .any(|i| i.label == "wait_frames" && i.insert == "wait_frames("),
            "{w:?}"
        );
        // Strings rank by the typed prefix.
        let s = probe("fn on_start() {\n    let n = \"x\"\n    n.sp|\n}\n");
        assert_eq!(s.first().map(String::as_str), Some("split"), "{s:?}");
        // Entities: the engine API, with its documentation.
        let text = "fn on_update(dt: float) {\n    self.pos\n}\n";
        let at = text.find("pos").unwrap() + 3;
        let items = complete_typed(text, at, false, |o| {
            core.script_members_at("scripts/t.spk", text, o, &Default::default())
                .ok()
                .flatten()
        });
        let pos = items.iter().find(|i| i.label == "position").unwrap();
        assert_eq!(pos.detail, ": vec3");
        assert!(!pos.doc.is_empty(), "docs come from the API reference");
        // Unknown receivers fall back to the catalog.
        let f = complete_typed("nope.pos", 8, false, |_| None);
        assert!(f.iter().any(|i| i.label == "position"));
        // Methods insert a call, fields do not.
        let x = complete_typed("v.", 2, false, |_| {
            Some(spark::MemberList {
                receiver: None,
                receiver_name: "vec3".into(),
                members: vec![
                    spark::Member {
                        name: "x".into(),
                        kind: spark::MemberKind::Field,
                        detail: ": float".into(),
                    },
                    spark::Member {
                        name: "length".into(),
                        kind: spark::MemberKind::Method,
                        detail: "() -> float".into(),
                    },
                ],
            })
        });
        let ins: Vec<&str> = x.iter().map(|i| i.insert.as_str()).collect();
        assert!(ins.contains(&"x") && ins.contains(&"length("), "{ins:?}");
    }

    #[test]
    fn member_probes_are_reused_while_typing_the_name() {
        let list = |name: &str| spark::MemberList {
            receiver_name: name.into(),
            receiver: None,
            members: Vec::new(),
        };
        let mut cache = ProbeCache::default();
        // Typing `len` after `items.` one letter at a time.
        let mut text = String::from("let n = items.\nnext()");
        let start = "let n = items.".len();
        for (i, c) in "len".chars().enumerate() {
            text.insert(start + i, c);
            let cur = start + i + 1;
            let got = cache.get(&text, start, cur, || Some(list("[int]")));
            assert_eq!(got.unwrap().receiver_name, "[int]");
        }
        assert_eq!(cache.computed(), 1, "one probe for the whole name");
        // Another dot, or an edit elsewhere, probes again.
        text.insert_str(0, "var a = 1\n");
        let start = start + 10;
        cache.get(&text, start, start + 3, || Some(list("[int]")));
        assert_eq!(cache.computed(), 2);
        let none = cache.get(&text, 4, 5, || None);
        assert!(none.is_none());
        assert_eq!(cache.computed(), 3);
        // Out-of-range offsets never panic.
        assert!(cache.get("é", 1, 1, || None).is_none());
    }
}
