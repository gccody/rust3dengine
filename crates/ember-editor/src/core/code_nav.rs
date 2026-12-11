//! Code navigation over the project's scripts: what a name is (hover), where
//! it is declared (go to definition), where it is used (find references)
//! and renaming it everywhere.
//!
//! Every query runs the Spark type checker through [`spark::symbols`], so
//! a name resolves exactly as the compiler resolves it (a local shadowing a
//! global, `p.x` on the struct `p` was inferred to be, `util.lerp` in the
//! imported file). The editor's unsaved buffers are passed as `overrides`
//! so queries see what the user sees. References to a symbol declared in a
//! script are gathered from every project script that mentions its name;
//! a local's references never leave its file.
//!
//! Renaming edits only the occurrences the checker resolved to the symbol
//! (never a same-named field of another struct or a word in a comment),
//! refuses names that are not identifiers or are keywords, and reports the
//! files that would no longer compile before anything is written. A rename
//! across files is saved as one undo step, like Replace in Files.

use std::collections::{BTreeMap, HashMap, HashSet};

use ember_runtime::core::assets::normalize_path;
use spark::{SymbolIndex, SymbolKey, SymbolKind};

use super::search::{is_project_script, line_col};
use super::{EditorCore, EditorError, EditorResult, invalid};
use crate::history::{Change, FileChange};

/// Most files a rename may change at once.
pub const MAX_RENAME_FILES: usize = 500;

/// A place in a script.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct SymbolLocation {
    /// Project-relative script path.
    pub path: String,
    /// 1-based line.
    pub line: usize,
    /// 1-based column, in characters.
    pub col: usize,
    /// Byte range of the name.
    pub start: usize,
    /// End of the byte range (exclusive).
    pub end: usize,
}

/// What a name refers to, as hover and go to definition show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolInfo {
    /// The symbol's identity across files.
    pub key: SymbolKey,
    /// The name as written (`speed`).
    pub name: String,
    /// Signature or type (`fn lerp(a: float, b: float) -> float`).
    pub detail: String,
    /// The comment lines (`// ...`) right above the declaration.
    pub doc: Option<String>,
    /// Where it is declared (`None` for engine symbols).
    pub definition: Option<SymbolLocation>,
}

impl SymbolInfo {
    /// The symbol as JSON (RPC).
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": self.key.kind.name(),
            "name": self.name,
            "qualified": self.key.name,
            "detail": self.detail,
            "doc": self.doc,
            "definition": self.definition,
            "engine": self.key.kind.is_engine(),
            "renamable": self.key.kind.renamable(),
        })
    }
}

/// The symbol under a caret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolHit {
    /// The symbol.
    pub info: SymbolInfo,
    /// The occurrence under the caret.
    pub at: SymbolLocation,
}

/// One use (or the declaration) of a symbol.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Reference {
    /// Where the name is.
    #[serde(flatten)]
    pub location: SymbolLocation,
    /// The trimmed line, for a results list.
    pub text: String,
    /// Is this the declaration?
    pub declaration: bool,
}

/// One file of a planned rename.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameFile {
    /// Project-relative script path.
    pub path: String,
    /// The text renamed (the editor buffer when open, else the file).
    pub before: String,
    /// The text after the rename.
    pub after: String,
    /// The renamed occurrences.
    pub references: Vec<Reference>,
    /// The replacements turning `before` into `after`: byte ranges of
    /// `before` (sorted, disjoint) and their new text, for clients that
    /// apply edits rather than whole files (the language server).
    pub edits: Vec<(usize, usize, String)>,
}

/// A rename computed but not applied yet (the preview).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenamePlan {
    /// The symbol renamed.
    pub symbol: SymbolInfo,
    /// Its new name.
    pub new_name: String,
    /// The files that change, by path.
    pub files: Vec<RenameFile>,
    /// Errors the renamed files would have (a name clash), as
    /// `path:line: message`. Empty when everything still compiles.
    pub errors: Vec<String>,
}

impl RenamePlan {
    /// Number of renamed occurrences.
    pub fn count(&self) -> usize {
        self.files.iter().map(|f| f.references.len()).sum()
    }
}

/// The comment lines right above line `line` (1-based) of `text`, without
/// their `//`: the documentation of the declaration on that line.
pub fn doc_comment(text: &str, line: usize) -> Option<String> {
    let lines: Vec<&str> = text.lines().take(line.saturating_sub(1)).collect();
    let mut doc: Vec<&str> = lines
        .iter()
        .rev()
        .map(|l| l.trim())
        .take_while(|l| l.starts_with("//"))
        .map(|l| l.trim_start_matches('/').trim())
        .collect();
    doc.reverse();
    let doc = doc.join("\n").trim().to_string();
    (!doc.is_empty()).then_some(doc)
}

/// Is `name` usable as a new name for a symbol?
pub fn valid_new_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let starts = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if !starts || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(format!(
            "`{name}` is not a name: use letters, digits and `_`, not starting with a digit"
        ));
    }
    if spark::lexer::TokenKind::keyword(name).is_some() {
        return Err(format!("`{name}` is a keyword"));
    }
    const TYPES: &[&str] = &[
        "int", "float", "bool", "str", "vec2", "vec3", "quat", "entity", "unit",
    ];
    if TYPES.contains(&name) {
        return Err(format!("`{name}` is a built-in type"));
    }
    Ok(())
}

fn location(path: &str, text: &str, start: usize, end: usize) -> SymbolLocation {
    let (line, col) = line_col(text, start);
    SymbolLocation {
        path: path.to_string(),
        line,
        col,
        start,
        end,
    }
}

fn line_text(text: &str, line: usize) -> String {
    text.lines()
        .nth(line.saturating_sub(1))
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Does `text` contain `word` as a whole word?
fn mentions(text: &str, word: &str) -> bool {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(word).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + word.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

impl EditorCore {
    /// The symbol index of `source` (the script at `path`), resolving
    /// imports with `overrides` (unsaved buffers) before the disk.
    pub fn script_symbols(
        &self,
        path: &str,
        source: &str,
        overrides: &HashMap<String, String>,
    ) -> SymbolIndex {
        self.checker
            .symbols_with(self.assets.as_ref(), overrides, path, source)
    }

    /// The text of a script: its override (unsaved buffer) or the file.
    fn script_text(&self, path: &str, overrides: &HashMap<String, String>) -> Option<String> {
        match overrides.get(path) {
            Some(t) => Some(t.clone()),
            None => self.read_script_bounded(path).ok(),
        }
    }

    fn validated(&self, path: &str, source: &str, offset: usize) -> EditorResult<String> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if source.len() > spark::MAX_SOURCE_LEN {
            return Err(invalid("the script is too large"));
        }
        if offset > source.len() || !source.is_char_boundary(offset) {
            return Err(invalid(format!(
                "offset {offset} is not a character position in the script"
            )));
        }
        Ok(path)
    }

    /// Describes a symbol of `index` (declaration, documentation).
    fn symbol_info(
        &self,
        index: &SymbolIndex,
        key: &SymbolKey,
        path: &str,
        source: &str,
        overrides: &HashMap<String, String>,
    ) -> SymbolInfo {
        let sym = index.symbol(key);
        let name = sym.map_or_else(
            || key.name.rsplit('.').next().unwrap_or(&key.name).to_string(),
            |s| s.name.clone(),
        );
        let name = name.split('@').next().unwrap_or(&name).to_string();
        let detail = sym.map(|s| s.detail.clone()).unwrap_or_default();
        let (definition, doc) = match (sym.and_then(|s| s.span), key.kind) {
            (Some(span), _) if !key.file.is_empty() => {
                let text = if key.file == path {
                    Some(source.to_string())
                } else {
                    self.script_text(&key.file, overrides)
                };
                match text {
                    Some(text) => {
                        let (s, e) = (span.start as usize, span.end as usize);
                        let loc = location(&key.file, &text, s, e);
                        let doc = doc_comment(&text, loc.line);
                        (Some(loc), doc)
                    }
                    None => (None, None),
                }
            }
            (_, SymbolKind::Module) => (
                Some(SymbolLocation {
                    path: key.file.clone(),
                    line: 1,
                    col: 1,
                    start: 0,
                    end: 0,
                }),
                None,
            ),
            _ => (None, None),
        };
        SymbolInfo {
            key: key.clone(),
            name,
            detail,
            doc,
            definition,
        }
    }

    /// The symbol whose name contains (or ends at) byte `offset` of
    /// `source`, the text of the script at `path`.
    ///
    /// # Errors
    /// An invalid path, a source over the size limit or an offset that is
    /// not a character position.
    pub fn script_symbol_at(
        &self,
        path: &str,
        source: &str,
        offset: usize,
        overrides: &HashMap<String, String>,
    ) -> EditorResult<Option<SymbolHit>> {
        let path = self.validated(path, source, offset)?;
        let index = self.script_symbols(&path, source, overrides);
        let Some(occ) = index.at(offset) else {
            return Ok(None);
        };
        let at = location(
            &path,
            source,
            occ.span.start as usize,
            occ.span.end as usize,
        );
        let info = self.symbol_info(&index, &occ.key, &path, source, overrides);
        Ok(Some(SymbolHit { info, at }))
    }

    /// The symbol at `offset` and every reference to it in the project's
    /// scripts (the declaration included), ordered by file and position.
    ///
    /// # Errors
    /// Like [`EditorCore::script_symbol_at`].
    pub fn script_references(
        &self,
        path: &str,
        source: &str,
        offset: usize,
        overrides: &HashMap<String, String>,
    ) -> EditorResult<Option<(SymbolHit, Vec<Reference>)>> {
        let Some(hit) = self.script_symbol_at(path, source, offset, overrides)? else {
            return Ok(None);
        };
        let path = hit.at.path.clone();
        let key = hit.info.key.clone();
        let local = matches!(key.kind, SymbolKind::Local | SymbolKind::Parameter);
        let mut files: Vec<String> = if local {
            vec![path.clone()]
        } else {
            let mut all = self.script_paths();
            all.extend(overrides.keys().filter(|p| is_project_script(p)).cloned());
            all.push(path.clone());
            all.sort();
            all.dedup();
            all
        };
        files.retain(|p| is_project_script(p) || *p == path);
        let mut refs = Vec::new();
        let word = hit.info.name.clone();
        for file in files {
            let text = if file == path {
                source.to_string()
            } else {
                match self.script_text(&file, overrides) {
                    Some(t) => t,
                    None => continue,
                }
            };
            if !mentions(&text, &word) {
                continue;
            }
            let index = self.script_symbols(&file, &text, overrides);
            for occ in index.references(&key) {
                let (s, e) = (occ.span.start as usize, occ.span.end as usize);
                let loc = location(&file, &text, s, e);
                refs.push(Reference {
                    text: line_text(&text, loc.line),
                    location: loc,
                    declaration: occ.declaration,
                });
            }
        }
        Ok(Some((hit, refs)))
    }

    /// Computes renaming the symbol at `offset` to `new_name` without
    /// writing anything (the preview).
    ///
    /// # Errors
    /// Like [`EditorCore::script_symbol_at`]; no symbol at the offset; an
    /// engine symbol, a module or an invalid new name; too many files.
    pub fn plan_rename(
        &self,
        path: &str,
        source: &str,
        offset: usize,
        new_name: &str,
        overrides: &HashMap<String, String>,
    ) -> EditorResult<RenamePlan> {
        valid_new_name(new_name).map_err(invalid)?;
        let Some((hit, refs)) = self.script_references(path, source, offset, overrides)? else {
            return Err(invalid("there is no symbol at this position"));
        };
        let kind = hit.info.key.kind;
        if !kind.renamable() {
            return Err(invalid(match kind {
                SymbolKind::Module => format!(
                    "`{}` names a module: rename its file in the Assets panel",
                    hit.info.name
                ),
                _ => format!(
                    "`{}` is part of the engine API ({}) and cannot be renamed",
                    hit.info.name,
                    kind.name()
                ),
            }));
        }
        let old = hit.info.name.clone();
        let mut by_file: BTreeMap<String, Vec<Reference>> = BTreeMap::new();
        for r in refs {
            by_file.entry(r.location.path.clone()).or_default().push(r);
        }
        if by_file.len() > MAX_RENAME_FILES {
            return Err(invalid(format!(
                "the rename would change {} files (at most {MAX_RENAME_FILES})",
                by_file.len()
            )));
        }
        let main = hit.at.path.clone();
        let mut files = Vec::new();
        for (file, mut refs) in by_file {
            let before = if file == main {
                source.to_string()
            } else {
                match self.script_text(&file, overrides) {
                    Some(t) => t,
                    None => continue,
                }
            };
            refs.sort_by_key(|r| r.location.start);
            refs.dedup_by_key(|r| r.location.start);
            // The struct literal shorthand `P { x }` names a field and a
            // local at once: renaming one keeps the other spelled out.
            let shorthand = shorthand_spans(&self.script_symbols(&file, &before, overrides));
            let mut after = String::with_capacity(before.len());
            let mut edits = Vec::new();
            let mut last = 0;
            for r in &refs {
                let (s, e) = (r.location.start, r.location.end);
                if s < last || before.get(s..e) != Some(old.as_str()) {
                    continue;
                }
                after.push_str(&before[last..s]);
                let replacement = if !shorthand.contains(&s) {
                    new_name.to_string()
                } else if kind == SymbolKind::Field {
                    format!("{new_name}: {old}")
                } else {
                    format!("{old}: {new_name}")
                };
                after.push_str(&replacement);
                edits.push((s, e, replacement));
                last = e;
            }
            after.push_str(&before[last..]);
            if after.len() > spark::MAX_SOURCE_LEN {
                return Err(invalid(format!("{file} would grow over the size limit")));
            }
            if after != before {
                files.push(RenameFile {
                    path: file,
                    before,
                    after,
                    references: refs,
                    edits,
                });
            }
        }
        // Check the renamed files together (they may import each other).
        let mut renamed: HashMap<String, String> = overrides.clone();
        for f in &files {
            renamed.insert(f.path.clone(), f.after.clone());
        }
        let mut errors = Vec::new();
        for f in &files {
            if let Err(diags) =
                self.checker
                    .compile_with(self.assets.as_ref(), &renamed, &f.path, &f.after)
            {
                for d in diags.iter().filter(|d| d.is_error()).take(3) {
                    errors.push(format!("{}:{}: {}", f.path, d.line, d.message));
                }
            }
        }
        Ok(RenamePlan {
            symbol: hit.info,
            new_name: new_name.to_string(),
            files,
            errors,
        })
    }

    /// Writes a planned rename to disk as one undo step (also files that
    /// would no longer compile: the preview listed their errors). A file
    /// changed on disk since the plan (when it was planned from the disk)
    /// refuses the whole rename. Returns the paths written.
    ///
    /// # Errors
    /// [`EditorError::Conflict`] when a file changed since the plan; a
    /// write failure.
    pub fn apply_rename(
        &mut self,
        plan: &RenamePlan,
        from_disk: &[String],
    ) -> EditorResult<Vec<String>> {
        let changed: Vec<&str> = plan
            .files
            .iter()
            .filter(|f| from_disk.contains(&f.path))
            .filter(|f| self.read_script_bounded(&f.path).ok().as_deref() != Some(&f.before))
            .map(|f| f.path.as_str())
            .collect();
        if !changed.is_empty() {
            return Err(EditorError::Conflict(format!(
                "{} changed since the preview; nothing was renamed",
                changed.join(", ")
            )));
        }
        let mut changes = Vec::new();
        let mut written = Vec::new();
        let mut result = Ok(());
        for f in &plan.files {
            let on_disk = self.read_script_bounded(&f.path).ok();
            match self.write_script(&f.path, &f.after, true) {
                Ok(_) => {
                    changes.push(FileChange {
                        path: f.path.clone(),
                        before: on_disk.map(String::into_bytes),
                        after: Some(f.after.clone().into_bytes()),
                    });
                    written.push(f.path.clone());
                }
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        let n = changes.len();
        if let Some(change) = Change::files_only(
            format!(
                "Rename `{}` to `{}`{}",
                plan.symbol.name,
                plan.new_name,
                if n > 1 {
                    format!(" in {n} files")
                } else {
                    String::new()
                }
            ),
            changes,
        ) {
            self.history.push(change);
        }
        if n > 0 {
            self.log.info(
                "editor",
                format!(
                    "renamed `{}` to `{}` ({} occurrence(s) in {n} script(s))",
                    plan.symbol.name,
                    plan.new_name,
                    plan.count()
                ),
            );
        }
        result.map(|()| written)
    }
}

/// Start offsets of struct literal shorthands (`P { x }`), where one name
/// is both a field and a variable.
fn shorthand_spans(index: &SymbolIndex) -> HashSet<usize> {
    index
        .occurrences
        .windows(2)
        .filter(|w| {
            w[0].span.start == w[1].span.start
                && w[0].key != w[1].key
                && (w[0].key.kind == SymbolKind::Field || w[1].key.kind == SymbolKind::Field)
        })
        .map(|w| w[0].span.start as usize)
        .collect()
}

#[cfg(test)]
mod tests;
