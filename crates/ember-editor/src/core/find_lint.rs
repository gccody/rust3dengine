//! A script-checker warning the compiler cannot give: `world.find("Player")`
//! naming an entity that no scene or prefab of the project has.
//!
//! `world.find` looks an entity up by name at run time and returns an
//! invalid entity when nothing matches, so a script written for an entity
//! called `Player` compiles cleanly and then fails the first time it uses
//! the result — in a beginner's game whose player is called `Ball`, with
//! "No problems" shown above the code a moment earlier. The editor knows the
//! project's entities, so it checks every literal name passed to
//! `world.find` against them and warns (with the closest existing name as a
//! quick fix, and the tag-based `world.find_tagged` as the robust
//! alternative).
//!
//! The check must stay cheap because the script editor re-checks on every
//! edit: names are first looked up in the open world (no I/O), and only a
//! name missing there reads the project's scene and prefab files, each
//! parsed once and cached until its size or modification time changes.
//! Entities can also be created at run time; names the script itself gives
//! (`world.spawn("Name")`, `.name = "Name"`) are accepted, and other
//! run-time names (spawned glTF nodes, names built from strings) simply
//! produce a warning, never an error.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::SystemTime;

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::scene::{Prefab, SceneFile};
use ember_runtime::core::{Name, World};
use ember_runtime::spark::lexer::{Token, TokenKind, tokenize};
use ember_runtime::spark::{self, Span};
use ember_runtime::{ScriptDiagnostic, script_diagnostics};

/// Scene and prefab files larger than this are not read for names.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Entity names of one scene or prefab file, with the stamp they were read
/// at.
#[derive(Debug)]
struct CachedNames {
    size: Option<u64>,
    modified: Option<SystemTime>,
    names: Arc<BTreeSet<String>>,
}

/// Per-file cache of entity names (see the module docs).
#[derive(Debug, Default)]
pub(crate) struct NameIndex {
    files: RefCell<BTreeMap<String, CachedNames>>,
}

impl NameIndex {
    /// Every entity name in the project's scene and prefab files.
    fn project_names(&self, assets: &dyn AssetSource) -> BTreeSet<String> {
        let mut files = self.files.borrow_mut();
        let paths: Vec<String> = assets
            .list()
            .into_iter()
            .filter(|p| p.ends_with(".scene.ron") || p.ends_with(".prefab.ron"))
            .collect();
        files.retain(|p, _| paths.contains(p));
        let mut all = BTreeSet::new();
        for path in paths {
            let size = assets.size(&path);
            let modified = assets.modified(&path);
            let fresh = files
                .get(&path)
                .is_some_and(|c| c.size == size && c.modified == modified);
            if !fresh {
                let names = Arc::new(read_names(assets, &path, size));
                files.insert(
                    path.clone(),
                    CachedNames {
                        size,
                        modified,
                        names,
                    },
                );
            }
            if let Some(c) = files.get(&path) {
                all.extend(c.names.iter().cloned());
            }
        }
        all
    }
}

/// The entity names of a scene or prefab file (none when it cannot be read
/// or parsed: a broken file is reported elsewhere, not by a script lint).
fn read_names(assets: &dyn AssetSource, path: &str, size: Option<u64>) -> BTreeSet<String> {
    if size.is_some_and(|s| s > MAX_FILE_BYTES) {
        return BTreeSet::new();
    }
    let Ok(text) = assets.read_string(path) else {
        return BTreeSet::new();
    };
    let records = if path.ends_with(".prefab.ron") {
        Prefab::from_ron_with_warnings(&text).map(|(p, _)| p.entities)
    } else {
        SceneFile::from_ron_with_warnings(&text).map(|(s, _)| s.entities)
    };
    records
        .map(|entities| {
            entities
                .into_iter()
                .filter_map(|r| r.name.map(|Name(n)| n))
                .collect()
        })
        .unwrap_or_default()
}

/// A literal name passed to `world.find`, with the span of the string
/// literal (quotes included).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FindCall {
    /// The name.
    pub(crate) name: String,
    /// Where the string literal is.
    pub(crate) span: Span,
}

/// `ns . f ( "text" )` starting at token `i`: the string token.
fn literal_call<'a>(tokens: &'a [Token], i: usize, ns: &str, f: &str) -> Option<&'a Token> {
    let t = tokens.get(i..i + 6)?;
    match (
        &t[0].kind, &t[1].kind, &t[2].kind, &t[3].kind, &t[4].kind, &t[5].kind,
    ) {
        (
            TokenKind::Ident(a),
            TokenKind::Dot,
            TokenKind::Ident(b),
            TokenKind::LParen,
            TokenKind::Str(_),
            TokenKind::RParen,
        ) if a == ns && b == f => Some(&t[4]),
        _ => None,
    }
}

/// The `world.find("…")` calls of `source` with a literal name, and the
/// names the script gives entities itself (`world.spawn("…")`,
/// `.name = "…"`).
pub(crate) fn scan(source: &str) -> (Vec<FindCall>, BTreeSet<String>) {
    let (tokens, _) = tokenize(source);
    let mut finds = Vec::new();
    let mut given = BTreeSet::new();
    for i in 0..tokens.len() {
        if let Some(t) = literal_call(&tokens, i, "world", "find")
            && let TokenKind::Str(name) = &t.kind
        {
            finds.push(FindCall {
                name: name.clone(),
                span: t.span,
            });
        }
        if let Some(t) = literal_call(&tokens, i, "world", "spawn")
            && let TokenKind::Str(name) = &t.kind
        {
            given.insert(name.clone());
        }
        if let Some(t) = tokens.get(i..i + 4)
            && t[0].kind == TokenKind::Dot
            && t[1].kind == TokenKind::Ident("name".into())
            && t[2].kind == TokenKind::Assign
            && let TokenKind::Str(name) = &t[3].kind
        {
            given.insert(name.clone());
        }
    }
    (finds, given)
}

/// Warnings for the `world.find` calls of `source` (at `path`) whose
/// literal name no entity has: not in any of `worlds` (the open scene, the
/// running game), not in the project's scene and prefab files, and not
/// given by the script itself.
pub(crate) fn find_warnings(
    index: &NameIndex,
    assets: &dyn AssetSource,
    worlds: &[&World],
    path: &str,
    source: &str,
) -> Vec<ScriptDiagnostic> {
    let (finds, given) = scan(source);
    let in_worlds = |name: &str| worlds.iter().any(|w| w.find_by_name(name).is_some());
    let missing: Vec<&FindCall> = finds
        .iter()
        .filter(|f| !given.contains(&f.name) && !in_worlds(&f.name))
        .collect();
    if missing.is_empty() {
        return Vec::new();
    }
    let mut known = index.project_names(assets);
    for w in worlds {
        known.extend(
            w.ecs()
                .query::<&Name>()
                .iter()
                .map(|n| n.0.clone())
                .collect::<Vec<_>>(),
        );
    }
    let diags: Vec<spark::Diagnostic> = missing
        .into_iter()
        .filter(|f| !known.contains(&f.name))
        .map(|f| {
            let mut d = spark::Diagnostic::warning(
                format!(
                    "no entity is named \"{}\" in this project's scenes or prefabs; \
                     `world.find` will return an invalid entity",
                    f.name
                ),
                f.span,
            );
            if let Some(close) = spark::did_you_mean(&f.name, known.iter().map(String::as_str)) {
                d = d
                    .with_note(format!("help: did you mean \"{close}\"?"))
                    .with_replacement(format!("{close:?}"));
            }
            d.with_note(
                "help: rename the entity, or tag it and use `world.find_tagged(\"tag\")`, \
                 which keeps working when the entity is renamed",
            )
        })
        .collect();
    script_diagnostics(path, source, &diags)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::assets::FsAssetSource;

    #[test]
    fn scan_finds_literal_calls_and_given_names() {
        let src = "fn on_start() {\n    let p = world.find(\"Player\")\n    let q = world.find(name)\n    let e = world.spawn(\"Enemy\")\n    e.name = \"Boss\"\n    // world.find(\"Comment\")\n}\n";
        let (finds, given) = scan(src);
        assert_eq!(finds.len(), 1, "{finds:?}");
        assert_eq!(finds[0].name, "Player");
        assert_eq!((finds[0].span.line, finds[0].span.col), (2, 24));
        assert_eq!(
            given,
            ["Boss".to_string(), "Enemy".to_string()]
                .into_iter()
                .collect()
        );
    }

    #[test]
    fn warns_only_for_names_nobody_has() {
        let dir = tempfile::tempdir().unwrap();
        let assets = FsAssetSource::new(dir.path());
        std::fs::create_dir_all(dir.path().join("scenes")).unwrap();
        std::fs::create_dir_all(dir.path().join("prefabs")).unwrap();
        let mut other = World::new();
        other.spawn_named("Exit Door");
        let scene = SceneFile::from_world(&other, "Level 2", Default::default());
        std::fs::write(
            dir.path().join("scenes/level2.scene.ron"),
            scene.to_ron().unwrap(),
        )
        .unwrap();
        let mut open = World::new();
        open.spawn_named("Ball");
        open.spawn_named("Score");
        let index = NameIndex::default();
        let src = "fn on_start() {\n    let a = world.find(\"Score\")\n    let b = world.find(\"Exit Door\")\n    let c = world.find(\"Player\")\n    let d = world.find(\"Bal\")\n    let e = world.spawn(\"Ghost\")\n    let f = world.find(\"Ghost\")\n}\n";
        let d = find_warnings(&index, &assets, &[&open], "scripts/game.spk", src);
        assert_eq!(d.len(), 2, "{d:#?}");
        assert_eq!(d[0].line, 4);
        assert!(d[0].message.contains("\"Player\""), "{}", d[0].message);
        assert!(d[0].suggestion.is_none(), "nothing close to Player");
        assert!(
            d[0].help.iter().any(|h| h.contains("world.find_tagged")),
            "{:?}",
            d[0].help
        );
        assert_eq!(d[1].line, 5);
        assert_eq!(d[1].suggestion.as_deref(), Some("\"Ball\""));
        assert_eq!(d[1].replaces.as_deref(), Some("\"Bal\""));
        assert_eq!(d[0].severity, ember_runtime::ScriptSeverity::Warning);

        // A prefab added later is picked up (the cache follows the files).
        let mut p = World::new();
        let root = p.spawn_named("Player");
        let prefab = Prefab::from_world(&p, root).unwrap();
        std::fs::write(
            dir.path().join("prefabs/player.prefab.ron"),
            prefab.to_ron().unwrap(),
        )
        .unwrap();
        let d = find_warnings(&index, &assets, &[&open], "scripts/game.spk", src);
        assert_eq!(d.len(), 1, "{d:#?}");
        assert_eq!(d[0].line, 5);
        // A broken scene file does not break the check.
        std::fs::write(dir.path().join("scenes/broken.scene.ron"), "(oops").unwrap();
        assert_eq!(
            find_warnings(&index, &assets, &[&open], "scripts/game.spk", src).len(),
            1
        );
    }
}
