//! Code completion for the Spark editor.
//!
//! The catalog is built from the engine's own API reference
//! (`docs/scripting-api.md`, compiled into the editor), so completions can
//! never drift from the documented API: every table row whose first cell is
//! a code span becomes an entry — `module.function(args)` rows complete
//! after `module.`, bare `name`/`name(args)` rows are entity members and
//! complete after `self.` or any entity expression. Keywords, built-in
//! types and the identifiers declared in the open file are added too.

use std::sync::OnceLock;

/// Placeholder receivers the API reference uses for builtin value methods.
const VALUE_RECEIVERS: &[&str] = &["s", "a", "m", "parts"];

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

const KEYWORDS: &[&str] = &[
    "fn", "let", "var", "export", "if", "else", "while", "for", "in", "return", "break",
    "continue", "true", "false", "and", "or", "not", "self",
];
const TYPES: &[&str] = &[
    "int", "float", "bool", "str", "vec2", "vec3", "quat", "entity",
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

/// Identifiers declared in a script (functions, variables, parameters).
pub fn local_identifiers(source: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let (tokens, _) = spark::lexer::tokenize(source);
    let mut prev_decl = false;
    for t in &tokens {
        use spark::lexer::TokenKind as K;
        match &t.kind {
            K::Fn | K::Let | K::Var => prev_decl = true,
            K::Ident(name) => {
                if prev_decl && !out.contains(name) {
                    out.push(name.clone());
                }
                prev_decl = false;
            }
            _ => prev_decl = false,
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
}
