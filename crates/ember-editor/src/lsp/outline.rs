//! The outline of a script (document symbols, workspace symbols): its
//! imports, functions, variables, constants, structs with their fields and
//! methods, and enums with their variants and methods.
//!
//! Built from the parser's syntax tree, which recovers from errors, so the
//! outline stays useful while the script does not compile. Each symbol
//! spans its whole declaration (so an editor's breadcrumbs know which
//! function the cursor is in) and selects its name.

use spark::ast::{FnDecl, Item, MethodDecl, TypeDecl};
use spark::parser::parse;

/// LSP `SymbolKind` numbers used by the outline.
pub mod kind {
    /// A module (an `import`).
    pub const MODULE: u32 = 2;
    /// A method.
    pub const METHOD: u32 = 6;
    /// A field.
    pub const FIELD: u32 = 8;
    /// An enum.
    pub const ENUM: u32 = 10;
    /// A function.
    pub const FUNCTION: u32 = 12;
    /// A variable.
    pub const VARIABLE: u32 = 13;
    /// A constant.
    pub const CONSTANT: u32 = 14;
    /// An enum variant.
    pub const ENUM_MEMBER: u32 = 22;
    /// A struct.
    pub const STRUCT: u32 = 23;
}

/// One entry of the outline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineSymbol {
    /// The name.
    pub name: String,
    /// Signature or type (`(dt: float)`, `export var: float`).
    pub detail: String,
    /// LSP symbol kind (see [`kind`]).
    pub kind: u32,
    /// Byte range of the whole declaration.
    pub range: (usize, usize),
    /// Byte range of the name.
    pub selection: (usize, usize),
    /// Members (fields, variants, methods).
    pub children: Vec<OutlineSymbol>,
}

fn span(s: spark::Span) -> (usize, usize) {
    (s.start as usize, s.end as usize)
}

/// The text of `source` in `a..b`, on one line.
fn slice(source: &str, a: usize, b: usize) -> String {
    source
        .get(a..b.min(source.len()))
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn function(source: &str, f: &FnDecl, kind: u32, prefix: &str) -> OutlineSymbol {
    let name_end = f.name.span.end as usize;
    // The signature as written, up to the body's `{`.
    let detail = slice(source, name_end, f.body.span.start as usize);
    OutlineSymbol {
        name: f.name.name.clone(),
        detail: format!("{prefix}{detail}"),
        kind,
        range: span(f.span),
        selection: span(f.name.span),
        children: Vec::new(),
    }
}

fn methods(source: &str, methods: &[MethodDecl]) -> Vec<OutlineSymbol> {
    methods
        .iter()
        .map(|m| {
            function(
                source,
                &m.func,
                kind::METHOD,
                if m.mutating { "mut " } else { "" },
            )
        })
        .collect()
}

/// The outline of `source`, in source order.
pub fn outline(source: &str) -> Vec<OutlineSymbol> {
    let (program, _) = parse(source);
    let mut out = Vec::new();
    for imp in &program.imports {
        // Visible as its alias, else as the file stem (`util`).
        let stem = imp.path.rsplit('/').next().unwrap_or(&imp.path);
        let stem = stem.strip_suffix(".spk").unwrap_or(stem).to_string();
        let name = imp.alias.as_ref().map_or(stem, |a| a.name.clone());
        out.push(OutlineSymbol {
            name,
            detail: format!("import \"{}\"", imp.path),
            kind: kind::MODULE,
            range: span(imp.span),
            selection: span(imp.path_span),
            children: Vec::new(),
        });
    }
    for item in &program.items {
        match item {
            Item::Fn(f) => out.push(function(source, f, kind::FUNCTION, "")),
            Item::Global(g) => {
                let keyword = if g.constant {
                    "const"
                } else if g.mutable {
                    "var"
                } else {
                    "let"
                };
                let ty =
                    g.ty.as_ref()
                        .map(|t| {
                            format!(
                                ": {}",
                                slice(source, t.span.start as usize, t.span.end as usize)
                            )
                        })
                        .unwrap_or_default();
                out.push(OutlineSymbol {
                    name: g.name.name.clone(),
                    detail: format!("{}{keyword}{ty}", if g.export { "export " } else { "" }),
                    kind: if g.constant || !g.mutable {
                        kind::CONSTANT
                    } else {
                        kind::VARIABLE
                    },
                    range: span(g.span),
                    selection: span(g.name.span),
                    children: Vec::new(),
                });
            }
        }
    }
    for t in &program.types {
        match t {
            TypeDecl::Struct(s) => {
                let mut children: Vec<OutlineSymbol> = s
                    .fields
                    .iter()
                    .map(|f| {
                        let end = f
                            .default
                            .as_ref()
                            .map_or(f.ty.span.end, |d| d.span.end.max(f.ty.span.end));
                        OutlineSymbol {
                            name: f.name.name.clone(),
                            detail: slice(source, f.ty.span.start as usize, f.ty.span.end as usize),
                            kind: kind::FIELD,
                            range: (f.name.span.start as usize, end as usize),
                            selection: span(f.name.span),
                            children: Vec::new(),
                        }
                    })
                    .collect();
                children.extend(methods(source, &s.methods));
                out.push(OutlineSymbol {
                    name: s.name.name.clone(),
                    detail: "struct".into(),
                    kind: kind::STRUCT,
                    range: span(s.span),
                    selection: span(s.name.span),
                    children,
                });
            }
            TypeDecl::Enum(e) => {
                let mut children: Vec<OutlineSymbol> = e
                    .variants
                    .iter()
                    .map(|v| OutlineSymbol {
                        name: v.name.name.clone(),
                        detail: slice(source, v.name.span.end as usize, v.span.end as usize),
                        kind: kind::ENUM_MEMBER,
                        range: span(v.span),
                        selection: span(v.name.span),
                        children: Vec::new(),
                    })
                    .collect();
                children.extend(methods(source, &e.methods));
                out.push(OutlineSymbol {
                    name: e.name.name.clone(),
                    detail: "enum".into(),
                    kind: kind::ENUM,
                    range: span(e.span),
                    selection: span(e.name.span),
                    children,
                });
            }
        }
    }
    // Ranges must contain their selection (a recovered declaration may
    // end early).
    fn fix(s: &mut OutlineSymbol) {
        s.range.0 = s.range.0.min(s.selection.0);
        s.range.1 = s.range.1.max(s.selection.1);
        s.children.iter_mut().for_each(fix);
    }
    out.iter_mut().for_each(fix);
    out.sort_by_key(|s| s.range.0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_declarations_with_members() {
        let src = "import \"scripts/util.spk\" as util\nexport var speed: float = 5.0\nconst MAX = 3\n\
                   struct P {\n    x: float = 0.0\n    mut fn grow(by: float) { this.x += by }\n}\n\
                   enum State { Idle, Hit(int) }\nfn on_update(dt: float) -> int {\n    return 1\n}\n";
        let o = outline(src);
        let names: Vec<(&str, u32)> = o.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            names,
            vec![
                ("util", kind::MODULE),
                ("speed", kind::VARIABLE),
                ("MAX", kind::CONSTANT),
                ("P", kind::STRUCT),
                ("State", kind::ENUM),
                ("on_update", kind::FUNCTION),
            ]
        );
        assert_eq!(o[1].detail, "export var: float");
        let f = &o[5];
        assert_eq!(f.detail, "(dt: float) -> int");
        assert_eq!(&src[f.selection.0..f.selection.1], "on_update");
        assert!(src[f.range.0..f.range.1].ends_with('}'));
        let p = &o[3];
        assert_eq!(p.children[0].name, "x");
        assert_eq!(p.children[0].detail, "float");
        assert_eq!(p.children[1].name, "grow");
        assert_eq!(p.children[1].detail, "mut (by: float)");
        let e = &o[4];
        assert_eq!(e.children[1].name, "Hit");
        assert_eq!(e.children[1].detail, "(int)");
    }

    #[test]
    fn broken_scripts_still_have_an_outline() {
        let o = outline("fn ok() {}\nfn broken( {\nfn after() {}\n");
        assert!(o.iter().any(|s| s.name == "ok"));
    }
}
