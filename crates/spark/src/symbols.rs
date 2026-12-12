//! Symbol queries for tooling: go to definition, find references, rename
//! and hover.
//!
//! Like [`crate::probe`], the index is built by running the real type
//! checker with a recorder attached, so a name resolves exactly as the
//! compiler resolves it: a local shadows a global, `util.State` names the
//! type of the imported module, `p.x` names the field of the struct `p`
//! was inferred to be, `self.send` the engine method. Re-implementing name
//! resolution in the editor would drift from the language.
//!
//! The index lists every *occurrence* of a symbol in the indexed file (the
//! root unit) and the *declaration* of every symbol it can see, including
//! those of imported modules, so a definition in another file can be
//! opened. A [`SymbolKey`] identifies a symbol across files — the file
//! declaring it plus its qualified name — so references can be gathered
//! from several indexes (one per project script) by comparing keys.
//!
//! The checker tolerates broken code (the parser recovers, failed
//! expressions are skipped), so the index is useful while typing. Nothing
//! is compiled or run.

use crate::check;
use crate::host::HostRegistry;
use crate::modules::{self, ImportResolver};
use crate::parser;
use crate::span::Span;
use std::collections::BTreeMap;

/// What kind of thing a symbol is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SymbolKind {
    /// A local variable (`let`, `var`, loop variable, pattern binding).
    Local,
    /// A function parameter.
    Parameter,
    /// A script variable (`var`, `let`, `export var` at the top level).
    Global,
    /// A function of a script or module.
    Function,
    /// A signal declared by a script (`signal died(by: entity)`).
    Signal,
    /// A method of a struct or enum.
    Method,
    /// A `const` (or a `let` of an imported module).
    Constant,
    /// A struct type.
    Struct,
    /// An enum type.
    Enum,
    /// An interface (`interface Damageable { ... }`).
    Interface,
    /// A struct field.
    Field,
    /// An enum variant.
    Variant,
    /// An imported module (the file itself).
    Module,
    /// An engine function (`audio.play`, `world.find`).
    HostFunction,
    /// An engine method (`entity.look_at`).
    HostMethod,
    /// An engine property (`entity.position`).
    HostProperty,
    /// A function or method built into the language (`print`, `math.sqrt`,
    /// `[int].push`).
    Builtin,
}

impl SymbolKind {
    /// Lower-case display name (`"function"`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            SymbolKind::Local => "local variable",
            SymbolKind::Parameter => "parameter",
            SymbolKind::Global => "script variable",
            SymbolKind::Function => "function",
            SymbolKind::Signal => "signal",
            SymbolKind::Method => "method",
            SymbolKind::Constant => "constant",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::Interface => "interface",
            SymbolKind::Field => "field",
            SymbolKind::Variant => "variant",
            SymbolKind::Module => "module",
            SymbolKind::HostFunction => "engine function",
            SymbolKind::HostMethod => "engine method",
            SymbolKind::HostProperty => "engine property",
            SymbolKind::Builtin => "built-in",
        }
    }

    /// Is the symbol provided by the engine or the language (documented in
    /// the API reference rather than declared in a script)?
    #[must_use]
    pub fn is_engine(self) -> bool {
        matches!(
            self,
            SymbolKind::HostFunction
                | SymbolKind::HostMethod
                | SymbolKind::HostProperty
                | SymbolKind::Builtin
        )
    }

    /// Can the symbol be renamed in the scripts (it is declared in one)?
    /// Modules are renamed by renaming their file.
    #[must_use]
    pub fn renamable(self) -> bool {
        !self.is_engine() && self != SymbolKind::Module
    }
}

/// Identifies a symbol across files: the file that declares it and its
/// name qualified within that file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SymbolKey {
    /// Kind of symbol.
    pub kind: SymbolKind,
    /// Path of the declaring file as the resolver names it; empty for
    /// engine and built-in symbols.
    pub file: String,
    /// Qualified name: `lerp`, `Point.x`, `State.Idle`, `Point.length`;
    /// locals and parameters carry their declaration offset (`speed@120`)
    /// because two locals of one file may share a name; engine symbols use
    /// their API name (`audio.play`, `entity.position`, `math.sqrt`).
    pub name: String,
}

/// A symbol the index knows the declaration of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    /// The symbol's key.
    pub key: SymbolKey,
    /// The name as written in source (`x`, `Idle`).
    pub name: String,
    /// Where the name is declared in [`SymbolKey::file`]; `None` for
    /// engine symbols and modules (a module is its whole file).
    pub span: Option<Span>,
    /// One-line signature or type, e.g. `fn lerp(a: float, b: float) ->
    /// float`, `var speed: float`, `field Point.x: float`.
    pub detail: String,
}

/// One place where a symbol's name appears in the indexed file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Occurrence {
    /// The name's span.
    pub span: Span,
    /// The symbol it refers to.
    pub key: SymbolKey,
    /// Is this the declaration (rather than a use)?
    pub declaration: bool,
}

/// The symbols of one file and the declarations it can see.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SymbolIndex {
    /// Every symbol whose declaration the checker saw (this file's and
    /// those of the modules it imports), and the engine symbols it uses.
    pub symbols: BTreeMap<SymbolKey, Symbol>,
    /// Every occurrence in the indexed file, sorted by position.
    pub occurrences: Vec<Occurrence>,
}

impl SymbolIndex {
    /// The occurrence whose name contains byte `offset` (a caret right
    /// after the name counts, so a caret at the end of a word works).
    #[must_use]
    pub fn at(&self, offset: usize) -> Option<&Occurrence> {
        let off = u32::try_from(offset).ok()?;
        let inside = |o: &&Occurrence| o.span.start <= off && off < o.span.end;
        let touching = |o: &&Occurrence| o.span.end == off && o.span.start < off;
        self.occurrences
            .iter()
            .find(inside)
            .or_else(|| self.occurrences.iter().find(touching))
    }

    /// The declaration of a symbol, if the index saw it.
    #[must_use]
    pub fn symbol(&self, key: &SymbolKey) -> Option<&Symbol> {
        self.symbols.get(key)
    }

    /// The occurrences of a symbol in the indexed file.
    pub fn references<'a>(&'a self, key: &'a SymbolKey) -> impl Iterator<Item = &'a Occurrence> {
        self.occurrences.iter().filter(move |o| o.key == *key)
    }
}

/// Indexes the symbols of `source` (stored at `path`; imports are read
/// through `resolver`). Returns an empty index for a source that is too
/// large to compile.
pub fn index_symbols<C>(
    source: &str,
    path: &str,
    registry: &HostRegistry<C>,
    resolver: &mut dyn ImportResolver,
) -> SymbolIndex {
    if source.len() > crate::MAX_SOURCE_LEN {
        return SymbolIndex::default();
    }
    let (program, diags) = parser::parse(source);
    let mut graph = modules::load(path, source, program, diags, resolver);
    let interfaces = crate::interface::extract_all(&mut graph, registry, resolver);
    let mut index = check::index_symbols(&graph, registry, interfaces);
    index
        .occurrences
        .sort_by_key(|o| (o.span.start, o.span.end));
    // The checker visits some names twice (an assignment target is
    // resolved as a place and as a value): keep one occurrence each.
    index
        .occurrences
        .dedup_by(|a, b| a.span.start == b.span.start && a.key == b.key);
    index
}

#[cfg(test)]
mod tests;
