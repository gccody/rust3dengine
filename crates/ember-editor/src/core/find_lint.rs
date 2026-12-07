//! Script-checker warnings the compiler cannot give: a literal entity name
//! (`world.find("Player")`) or tag (`has_tag("player")`,
//! `world.find_tagged("player")`, `world.find_all("coin")`, an
//! `export var target_tag: str = "player"` default) that nothing in the
//! project has.
//!
//! `world.find` looks an entity up by name at run time and returns an
//! invalid entity when nothing matches, and a tag nobody carries makes
//! `has_tag` false forever, so a script written for an entity called
//! `Player`, or for a player tagged `player`, compiles cleanly and then does
//! nothing — in a beginner's game whose player is an untagged ball called
//! `Ball`, with "No problems" shown above the code a moment earlier. The
//! editor knows the project's entities, so it checks every literal name and
//! tag against them and warns (with the closest existing one as a quick
//! fix).
//!
//! What counts as existing: the entities of the open worlds (the edited
//! scene, the running game), the project's scene and prefab files, and what
//! the project's scripts create at run time — names they give
//! (`world.spawn("Boss")`, `e.name = "Boss"`, `world.spawn_primitive("cube",
//! …)` names a `Cube`), the root and node names of the models they spawn by
//! a literal path (`world.spawn_model("models/car.glb", …)`) and the tags
//! they add (`e.add_tag("enemy")`). A script that tags or names entities
//! with computed strings (a level builder calling `add_tag(kind)` with
//! `"dirt"` passed down to it) may use any of its string literals, so they
//! all count. Names built from strings elsewhere cannot be known; they give
//! a warning, never an error.
//!
//! The check must stay cheap: the script editor re-checks on every edit, on
//! the GUI thread. Names are first looked up in the open worlds (no I/O).
//! Only a name missing there needs the project, whose facts are gathered
//! into one snapshot that is reused until the editor writes or deletes a
//! project file ([`project_files_changed`]) or [`MAX_AGE`] passes (files
//! changed by other programs); each file is parsed once and re-read only
//! when its size or modification time changes. Typing next to an
//! unresolved name therefore costs a set lookup, not a walk of the project.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::scene::{EntityRecord, Prefab, SceneFile};
use ember_runtime::core::{Name, Tags, World};
use ember_runtime::spark::lexer::{Token, TokenKind, tokenize};
use ember_runtime::spark::{self, Span};
use ember_runtime::{ScriptDiagnostic, script_diagnostics};

/// Scene, prefab and script files larger than this are not read for names.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// How long a project snapshot is trusted without the editor writing a
/// file: files changed by other programs are seen after at most this long.
pub(crate) const MAX_AGE: Duration = Duration::from_secs(5);

/// Bumped whenever the editor writes or deletes a project file.
static PROJECT_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Tells the name index that a project file changed (the editor wrote or
/// deleted it), so the next check reads the project again.
pub(crate) fn project_files_changed() {
    PROJECT_GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// What the project's files say about entity names and tags.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ProjectNames {
    /// Entity names in scene and prefab files.
    pub(crate) entities: BTreeSet<String>,
    /// Names the project's scripts give entities at run time (see the
    /// module docs).
    pub(crate) given: BTreeSet<String>,
    /// Tags in scene files.
    pub(crate) scene_tags: BTreeSet<String>,
    /// Tags in prefab files (instances can be spawned into any scene).
    pub(crate) prefab_tags: BTreeSet<String>,
    /// Tags the project's scripts add (`add_tag("…")`).
    pub(crate) script_tags: BTreeSet<String>,
}

impl ProjectNames {
    /// Every name an entity of the project can have.
    fn names(&self) -> impl Iterator<Item = &String> {
        self.entities.iter().chain(&self.given)
    }

    /// Every tag an entity of the project can carry.
    fn tags(&self) -> impl Iterator<Item = &String> {
        self.scene_tags
            .iter()
            .chain(&self.prefab_tags)
            .chain(&self.script_tags)
    }
}

/// What one file contributes.
#[derive(Debug, Default)]
struct FileFacts {
    /// Entity names (scene, prefab, model) or names a script gives.
    names: BTreeSet<String>,
    /// Tags (scene, prefab) or tags a script adds.
    tags: BTreeSet<String>,
    /// Models a script spawns by a literal path.
    models: BTreeSet<String>,
}

/// A file's facts with the stamp they were read at.
#[derive(Debug)]
struct Stamped {
    size: Option<u64>,
    modified: Option<SystemTime>,
    facts: Arc<FileFacts>,
}

/// The project's facts as of one moment.
#[derive(Debug)]
struct Snapshot {
    taken: Instant,
    generation: u64,
    names: Arc<ProjectNames>,
}

/// Cache of the project's entity names and tags (see the module docs).
#[derive(Debug)]
pub(crate) struct NameIndex {
    files: RefCell<BTreeMap<String, Stamped>>,
    snapshot: RefCell<Option<Snapshot>>,
    /// The counter of project file writes the snapshot follows: the
    /// process-wide [`PROJECT_GENERATION`], or a test's own counter, so tests
    /// that write files in parallel cannot invalidate another test's cache.
    generation: &'static AtomicU64,
}

impl Default for NameIndex {
    fn default() -> Self {
        Self {
            files: RefCell::default(),
            snapshot: RefCell::default(),
            generation: &PROJECT_GENERATION,
        }
    }
}

impl NameIndex {
    /// An index that follows its own write counter instead of the
    /// process-wide one (tests).
    #[cfg(test)]
    fn with_generation(generation: &'static AtomicU64) -> Self {
        Self {
            generation,
            ..Self::default()
        }
    }

    /// The project's names and tags: the cached snapshot while it is fresh,
    /// otherwise a new one.
    pub(crate) fn project(&self, assets: &dyn AssetSource) -> Arc<ProjectNames> {
        let generation = self.generation.load(Ordering::Relaxed);
        if let Some(s) = self.snapshot.borrow().as_ref()
            && s.generation == generation
            && s.taken.elapsed() < MAX_AGE
        {
            return s.names.clone();
        }
        let names = Arc::new(self.read_project(assets));
        *self.snapshot.borrow_mut() = Some(Snapshot {
            taken: Instant::now(),
            generation,
            names: names.clone(),
        });
        names
    }

    /// Forgets the snapshot (the next [`NameIndex::project`] reads the
    /// project again; unchanged files are not parsed again).
    #[cfg(test)]
    pub(crate) fn invalidate(&self) {
        *self.snapshot.borrow_mut() = None;
    }

    fn read_project(&self, assets: &dyn AssetSource) -> ProjectNames {
        let paths: Vec<String> = assets
            .list()
            .into_iter()
            .filter(|p| {
                p.ends_with(".scene.ron") || p.ends_with(".prefab.ron") || p.ends_with(".spk")
            })
            .collect();
        let mut out = ProjectNames::default();
        let mut models = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for path in &paths {
            let facts = self.facts(assets, path);
            seen.insert(path.clone());
            if path.ends_with(".spk") {
                out.given.extend(facts.names.iter().cloned());
                out.script_tags.extend(facts.tags.iter().cloned());
                models.extend(facts.models.iter().cloned());
            } else {
                out.entities.extend(facts.names.iter().cloned());
                if path.ends_with(".prefab.ron") {
                    out.prefab_tags.extend(facts.tags.iter().cloned());
                } else {
                    out.scene_tags.extend(facts.tags.iter().cloned());
                }
            }
        }
        for model in models {
            if !assets.exists(&model) {
                continue;
            }
            let facts = self.facts(assets, &model);
            seen.insert(model);
            out.given.extend(facts.names.iter().cloned());
        }
        self.files.borrow_mut().retain(|p, _| seen.contains(p));
        out
    }

    /// The facts of one file, parsed again only when its stamp changed.
    fn facts(&self, assets: &dyn AssetSource, path: &str) -> Arc<FileFacts> {
        let size = assets.size(path);
        let modified = assets.modified(path);
        if let Some(c) = self.files.borrow().get(path)
            && c.size == size
            && c.modified == modified
        {
            return c.facts.clone();
        }
        let facts = Arc::new(read_facts(assets, path, size));
        self.files.borrow_mut().insert(
            path.to_string(),
            Stamped {
                size,
                modified,
                facts: facts.clone(),
            },
        );
        facts
    }
}

/// What a scene, prefab, script or model file says (nothing when it cannot
/// be read or parsed: a broken file is reported elsewhere, not by a lint).
fn read_facts(assets: &dyn AssetSource, path: &str, size: Option<u64>) -> FileFacts {
    if size.is_some_and(|s| s > MAX_FILE_BYTES) {
        return FileFacts::default();
    }
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".glb") || lower.ends_with(".gltf") {
        let Ok(layout) = ember_runtime::render::load_model_nodes(assets, path) else {
            return FileFacts::default();
        };
        let mut names: BTreeSet<String> = layout.nodes.iter().map(|n| n.name.clone()).collect();
        // `world.spawn_model` names the root after the file.
        names.insert(path.rsplit('/').next().unwrap_or(path).to_string());
        return FileFacts {
            names,
            ..FileFacts::default()
        };
    }
    let Ok(text) = assets.read_string(path) else {
        return FileFacts::default();
    };
    if lower.ends_with(".spk") {
        let s = scan(&text);
        return FileFacts {
            names: s.given_names,
            tags: s.added_tags,
            models: s.models,
        };
    }
    let records: Option<Vec<EntityRecord>> = if lower.ends_with(".prefab.ron") {
        Prefab::from_ron_with_warnings(&text)
            .ok()
            .map(|(p, _)| p.entities)
    } else {
        SceneFile::from_ron_with_warnings(&text)
            .ok()
            .map(|(s, _)| s.entities)
    };
    let mut facts = FileFacts::default();
    for r in records.unwrap_or_default() {
        if let Some(Name(n)) = r.name {
            facts.names.insert(n);
        }
        if let Some(Tags(t)) = r.tags {
            facts.tags.extend(t);
        }
    }
    facts
}

/// A literal a script looks something up by, with the span of the string
/// literal (quotes included).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Lookup {
    /// The name or tag.
    pub(crate) text: String,
    /// Where the string literal is.
    pub(crate) span: Span,
    /// What looks it up.
    pub(crate) by: LookupKind,
}

/// The ways a script looks entities up by a literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LookupKind {
    /// `world.find("Name")`.
    Find,
    /// `x.has_tag("tag")`.
    HasTag,
    /// `world.find_tagged("tag")`.
    FindTagged,
    /// `world.find_all("tag")`.
    FindAll,
    /// `export var target_tag: str = "tag"` (a field naming a tag).
    TagField,
}

impl LookupKind {
    fn is_tag(self) -> bool {
        self != Self::Find
    }

    /// What happens at run time when nothing matches.
    fn consequence(self) -> &'static str {
        match self {
            Self::Find => "`world.find` will return an invalid entity",
            Self::HasTag => "`has_tag` will never be true",
            Self::FindTagged => "`world.find_tagged` will return an invalid entity",
            Self::FindAll => "`world.find_all` will return an empty list",
            Self::TagField => "nothing will match this default",
        }
    }
}

/// What a script's source says about names and tags.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Scan {
    /// Literal lookups.
    pub(crate) lookups: Vec<Lookup>,
    /// Names the script gives entities.
    pub(crate) given_names: BTreeSet<String>,
    /// Tags the script adds.
    pub(crate) added_tags: BTreeSet<String>,
    /// Models the script spawns by a literal path.
    pub(crate) models: BTreeSet<String>,
}

/// `ns . f ( "text"` starting at token `i`: the string token.
fn literal_arg<'a>(tokens: &'a [Token], i: usize, ns: Option<&str>, f: &str) -> Option<&'a Token> {
    let t = tokens.get(i..i + 5)?;
    let receiver = match (&t[0].kind, ns) {
        (TokenKind::Ident(a), Some(ns)) => a == ns,
        // Any receiver (`other.has_tag`): the dot is what matters.
        (_, None) => true,
        _ => false,
    };
    match (&t[1].kind, &t[2].kind, &t[3].kind, &t[4].kind) {
        (TokenKind::Dot, TokenKind::Ident(b), TokenKind::LParen, TokenKind::Str(_))
            if receiver && b == f =>
        {
            Some(&t[4])
        }
        _ => None,
    }
}

/// Like [`literal_arg`], but the call has only the literal argument.
fn only_literal_arg<'a>(
    tokens: &'a [Token],
    i: usize,
    ns: Option<&str>,
    f: &str,
) -> Option<&'a Token> {
    literal_arg(tokens, i, ns, f).filter(|_| {
        tokens
            .get(i + 5)
            .is_some_and(|t| t.kind == TokenKind::RParen)
    })
}

fn str_of(t: &Token) -> Option<&str> {
    match &t.kind {
        TokenKind::Str(s) => Some(s),
        _ => None,
    }
}

/// The literal lookups of `source` and the names, tags and models it
/// creates (see the module docs).
pub(crate) fn scan(source: &str) -> Scan {
    let (tokens, _) = tokenize(source);
    let mut out = Scan::default();
    let mut lookup = |t: &Token, by| {
        if let Some(text) = str_of(t)
            && !text.is_empty()
        {
            out.lookups.push(Lookup {
                text: text.to_string(),
                span: t.span,
                by,
            });
        }
    };
    let mut given = BTreeSet::new();
    let mut added = BTreeSet::new();
    let mut models = BTreeSet::new();
    for i in 0..tokens.len() {
        for (ns, f, by) in [
            (Some("world"), "find", LookupKind::Find),
            (Some("world"), "find_tagged", LookupKind::FindTagged),
            (Some("world"), "find_all", LookupKind::FindAll),
            (None, "has_tag", LookupKind::HasTag),
        ] {
            if let Some(t) = only_literal_arg(&tokens, i, ns, f) {
                lookup(t, by);
            }
        }
        if let Some(t) = only_literal_arg(&tokens, i, Some("world"), "spawn")
            .or_else(|| only_literal_arg(&tokens, i, None, "add_tag"))
            && let Some(text) = str_of(t)
        {
            if matches!(&tokens[i + 2].kind, TokenKind::Ident(f) if f == "add_tag") {
                added.insert(text.to_string());
            } else {
                given.insert(text.to_string());
            }
        }
        if let Some(t) = literal_arg(&tokens, i, Some("world"), "spawn_primitive")
            && let Some(p) =
                str_of(t).and_then(|s| ember_runtime::bindings::parse_primitive(s).ok())
        {
            given.insert(format!("{p:?}"));
        }
        if let Some(t) = literal_arg(&tokens, i, Some("world"), "spawn_model")
            && let Some(path) = str_of(t)
            && let Ok(path) = ember_runtime::core::assets::normalize_path(path)
        {
            models.insert(path);
        }
        // `.name = "Boss"`
        if let Some(t) = tokens.get(i..i + 4)
            && t[0].kind == TokenKind::Dot
            && t[1].kind == TokenKind::Ident("name".into())
            && t[2].kind == TokenKind::Assign
            && let Some(text) = str_of(&t[3])
        {
            given.insert(text.to_string());
        }
        // `export var target_tag: str = "player"`
        if let Some(t) = tokens.get(i..i + 7)
            && t[0].kind == TokenKind::Export
            && t[1].kind == TokenKind::Var
            && let TokenKind::Ident(field) = &t[2].kind
            && (field == "tag" || field.ends_with("_tag"))
            && t[3].kind == TokenKind::Colon
            && t[4].kind == TokenKind::Ident("str".into())
            && t[5].kind == TokenKind::Assign
        {
            lookup(&t[6], LookupKind::TagField);
        }
    }
    // A script that tags or names entities with computed strings (`e.add_tag(kind)`, a
    // level builder passing "dirt" down to it) may use any of its string literals:
    // they all count, so its tags and names are not reported as missing.
    let computed = |i: usize, f: &str| {
        i > 0
            && tokens.get(i..i + 4).is_some_and(|t| {
                t[0].kind == TokenKind::Dot
                    && t[1].kind == TokenKind::Ident(f.into())
                    && t[2].kind == TokenKind::LParen
                    && only_literal_arg(&tokens, i - 1, None, f).is_none()
            })
    };
    let named_computed = |i: usize| {
        tokens.get(i..i + 4).is_some_and(|t| {
            t[0].kind == TokenKind::Dot
                && t[1].kind == TokenKind::Ident("name".into())
                && t[2].kind == TokenKind::Assign
                && str_of(&t[3]).is_none()
        })
    };
    let literals = || {
        tokens
            .iter()
            .filter_map(str_of)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    if (0..tokens.len()).any(|i| computed(i, "add_tag")) {
        added.extend(literals());
    }
    if (0..tokens.len()).any(|i| computed(i, "spawn") || named_computed(i)) {
        given.extend(literals());
    }
    out.given_names = given;
    out.added_tags = added;
    out.models = models;
    out
}

/// The literal tags a script reacts to (`has_tag("…")`): what a trigger
/// script waits for.
pub(crate) fn checked_tags(source: &str) -> Vec<String> {
    scan(source)
        .lookups
        .into_iter()
        .filter(|l| l.by == LookupKind::HasTag)
        .map(|l| l.text)
        .collect()
}

/// Every tag carried by an entity of `world`.
pub(crate) fn world_tags(world: &World) -> BTreeSet<String> {
    world
        .ecs()
        .query::<&Tags>()
        .iter()
        .flat_map(|t| t.0.iter().cloned())
        .collect()
}

/// Warnings for the literal lookups of `source` (at `path`) that nothing
/// matches: no entity of `worlds` (the open scene, the running game), of
/// the project's scene and prefab files or created by the project's scripts
/// (this one included) has the name or tag.
pub(crate) fn find_warnings(
    index: &NameIndex,
    assets: &dyn AssetSource,
    worlds: &[&World],
    path: &str,
    source: &str,
) -> Vec<ScriptDiagnostic> {
    let scan = scan(source);
    let mut tags_here: Option<BTreeSet<String>> = None;
    let mut world_has = |l: &Lookup| {
        if l.by.is_tag() {
            if scan.added_tags.contains(&l.text) {
                return true;
            }
            tags_here
                .get_or_insert_with(|| worlds.iter().flat_map(|w| world_tags(w)).collect())
                .contains(&l.text)
        } else {
            scan.given_names.contains(&l.text)
                || worlds.iter().any(|w| w.find_by_name(&l.text).is_some())
        }
    };
    let missing: Vec<&Lookup> = scan.lookups.iter().filter(|l| !world_has(l)).collect();
    if missing.is_empty() {
        return Vec::new();
    }
    let project = index.project(assets);
    let mut names: BTreeSet<&str> = project.names().map(String::as_str).collect();
    let world_names: Vec<String> = worlds
        .iter()
        .flat_map(|w| {
            w.ecs()
                .query::<&Name>()
                .iter()
                .map(|n| n.0.clone())
                .collect::<Vec<_>>()
        })
        .collect();
    names.extend(world_names.iter().map(String::as_str));
    let mut tags: BTreeSet<&str> = project.tags().map(String::as_str).collect();
    let here = tags_here.unwrap_or_default();
    tags.extend(here.iter().map(String::as_str));
    let diags: Vec<spark::Diagnostic> = missing
        .into_iter()
        .filter(|l| {
            if l.by.is_tag() {
                !tags.contains(l.text.as_str())
            } else {
                !names.contains(l.text.as_str())
            }
        })
        .map(|l| {
            let (what, known) = if l.by.is_tag() {
                (
                    format!(
                        "no entity is tagged \"{}\" in this project's scenes and prefabs, and no script adds the tag",
                        l.text
                    ),
                    &tags,
                )
            } else {
                (
                    format!(
                        "no entity is named \"{}\" in this project's scenes and prefabs, and no script gives that name",
                        l.text
                    ),
                    &names,
                )
            };
            let mut d = spark::Diagnostic::warning(
                format!("{what}; {}", l.by.consequence()),
                l.span,
            );
            if let Some(close) = spark::did_you_mean(&l.text, known.iter().copied()) {
                d = d
                    .with_note(format!("help: did you mean \"{close}\"?"))
                    .with_replacement(format!("{close:?}"));
            }
            d.with_note(if l.by.is_tag() {
                format!(
                    "help: select the entity and type `{}` into + add tag in the inspector header",
                    l.text
                )
            } else {
                "help: rename the entity, or tag it and use `world.find_tagged(\"tag\")`, \
                 which keeps working when the entity is renamed"
                    .to_string()
            })
        })
        .collect();
    script_diagnostics(path, source, &diags)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::assets::FsAssetSource;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn scan_finds_literal_lookups_and_what_scripts_create() {
        let src = "export var target_tag: str = \"hero\"\nexport var title: str = \"x\"\nfn on_start() {\n    let p = world.find(\"Player\")\n    let q = world.find(name)\n    let e = world.spawn(\"Enemy\")\n    e.name = \"Boss\"\n    e.add_tag(\"enemy\")\n    // world.find(\"Comment\")\n    let c = world.spawn_primitive(\"cube\", vec3(0, 0, 0))\n    let m = world.spawn_model(\"models/car.glb\", vec3(0, 0, 0))\n    let a = world.find_all(\"coin\")\n    let t = world.find_tagged(\"goal\")\n    if p.has_tag(\"player\") { print(\"x\") }\n    if p.has_tag(target_tag) { print(\"y\") }\n}\n";
        let s = scan(src);
        let lookups: Vec<(&str, LookupKind)> =
            s.lookups.iter().map(|l| (l.text.as_str(), l.by)).collect();
        assert_eq!(
            lookups,
            [
                ("hero", LookupKind::TagField),
                ("Player", LookupKind::Find),
                ("coin", LookupKind::FindAll),
                ("goal", LookupKind::FindTagged),
                ("player", LookupKind::HasTag),
            ]
        );
        assert_eq!((s.lookups[1].span.line, s.lookups[1].span.col), (4, 24));
        let set = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect::<BTreeSet<_>>();
        assert_eq!(s.given_names, set(&["Boss", "Cube", "Enemy"]));
        assert_eq!(s.added_tags, set(&["enemy"]));
        assert_eq!(s.models, set(&["models/car.glb"]));
        assert_eq!(checked_tags(src), ["player"]);
        // Tags and names computed at run time: every literal of the script may be one.
        let builder = "fn on_start() {\n    slab(\"dirt\")\n    let e = world.spawn(label(\"Gate\"))\n}\nfn slab(tag: str) {\n    world.spawn(\"Slab\").add_tag(tag)\n}\nfn label(s: str) -> str {\n    return s\n}\n";
        let s = scan(builder);
        assert!(s.added_tags.contains("dirt"), "{:?}", s.added_tags);
        assert!(s.given_names.contains("Gate"), "{:?}", s.given_names);
        let named = scan(
            "fn on_start() {\n    let e = world.spawn(\"A\")\n    e.name = \"Enemy \" + str(1)\n}\n",
        );
        assert!(
            named.given_names.contains("Enemy "),
            "{:?}",
            named.given_names
        );
    }

    fn write(dir: &std::path::Path, path: &str, text: &str) {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }

    #[test]
    fn warns_only_for_names_nobody_has() {
        let dir = tempfile::tempdir().unwrap();
        let assets = FsAssetSource::new(dir.path());
        let mut other = World::new();
        other.spawn_named("Exit Door");
        let scene = SceneFile::from_world(&other, "Level 2", Default::default());
        write(
            dir.path(),
            "scenes/level2.scene.ron",
            &scene.to_ron().unwrap(),
        );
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

        // A prefab added later is picked up once the editor wrote a file
        // (or the snapshot aged).
        let mut p = World::new();
        let root = p.spawn_named("Player");
        let prefab = Prefab::from_world(&p, root).unwrap();
        write(
            dir.path(),
            "prefabs/player.prefab.ron",
            &prefab.to_ron().unwrap(),
        );
        project_files_changed();
        let d = find_warnings(&index, &assets, &[&open], "scripts/game.spk", src);
        assert_eq!(d.len(), 1, "{d:#?}");
        assert_eq!(d[0].line, 5);
        // A broken scene file does not break the check.
        write(dir.path(), "scenes/broken.scene.ron", "(oops");
        index.invalidate();
        assert_eq!(
            find_warnings(&index, &assets, &[&open], "scripts/game.spk", src).len(),
            1
        );
    }

    #[test]
    fn names_and_tags_other_scripts_create_are_known() {
        let dir = tempfile::tempdir().unwrap();
        let assets = FsAssetSource::new(dir.path());
        let glb = ember_runtime::renderer::samples::rigged_arm_glb().unwrap();
        std::fs::create_dir_all(dir.path().join("models")).unwrap();
        std::fs::write(dir.path().join("models/arm.glb"), &glb).unwrap();
        let nodes = ember_runtime::render::load_model_nodes(&assets, "models/arm.glb").unwrap();
        let node = nodes.nodes.last().unwrap().name.clone();
        write(
            dir.path(),
            "scripts/spawner.spk",
            "fn on_start() {\n    let b = world.spawn(\"Holder\")\n    b.name = \"Boss\"\n    b.add_tag(\"enemy\")\n    let s = world.spawn_primitive(\"sphere\", vec3(0, 0, 0))\n    let m = world.spawn_model(\"models/arm.glb\", vec3(0, 0, 0))\n}\n",
        );
        let index = NameIndex::default();
        let src = format!(
            "fn on_update(dt: float) {{\n    let a = world.find(\"Boss\")\n    let b = world.find(\"Sphere\")\n    let c = world.find(\"arm.glb\")\n    let d = world.find(\"{node}\")\n    let e = world.find_all(\"enemy\")\n    let f = world.find(\"Nobody\")\n}}\n"
        );
        let d = find_warnings(&index, &assets, &[&World::new()], "scripts/a.spk", &src);
        assert_eq!(d.len(), 1, "{d:#?}");
        assert!(d[0].message.contains("\"Nobody\""), "{}", d[0].message);
    }

    #[test]
    fn tags_nobody_carries_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let assets = FsAssetSource::new(dir.path());
        let mut p = World::new();
        let root = p.spawn_named("Enemy");
        p.insert(root, Tags(vec!["enemy".into()])).unwrap();
        let prefab = Prefab::from_world(&p, root).unwrap();
        write(
            dir.path(),
            "prefabs/enemy.prefab.ron",
            &prefab.to_ron().unwrap(),
        );
        let mut open = World::new();
        let coin = open.spawn_named("Coin");
        open.insert(coin, Tags(vec!["coin".into()])).unwrap();
        // The tutorial's ball, never tagged.
        open.spawn_named("Ball");
        let index = NameIndex::default();
        let src = "export var target_tag: str = \"player\"\nfn on_collision(other: entity) {\n    if other.has_tag(\"player\") { print(\"a\") }\n    if other.has_tag(\"enemy\") { print(\"b\") }\n    let c = world.find_all(\"coins\")\n    let p = world.find_tagged(\"player\")\n    self.add_tag(\"done\")\n    if other.has_tag(\"done\") { print(\"c\") }\n}\n";
        let d = find_warnings(&index, &assets, &[&open], "scripts/lava.spk", src);
        let lines: Vec<u32> = d.iter().map(|d| d.line).collect();
        assert_eq!(lines, [1, 3, 5, 6], "{d:#?}");
        assert!(d[0].message.contains("no entity is tagged \"player\""));
        assert!(
            d[0].message.contains("nothing will match"),
            "{}",
            d[0].message
        );
        assert!(d[1].message.contains("`has_tag` will never be true"));
        assert!(
            d[1].help.iter().any(|h| h.contains("+ add tag")),
            "{:?}",
            d[1].help
        );
        assert_eq!(d[2].suggestion.as_deref(), Some("\"coin\""));
        assert!(d[3].message.contains("invalid entity"));
        // Tagging the ball silences them.
        let ball = open.find_by_name("Ball").unwrap();
        open.insert(ball, Tags(vec!["player".into()])).unwrap();
        let d = find_warnings(&index, &assets, &[&open], "scripts/lava.spk", src);
        assert_eq!(d.len(), 1, "{d:#?}");
        assert_eq!(d[0].line, 5);
    }

    /// An asset source that counts project walks.
    #[derive(Debug)]
    struct Counting {
        inner: FsAssetSource,
        lists: AtomicUsize,
    }

    impl AssetSource for Counting {
        fn read(&self, path: &str) -> Result<Vec<u8>, ember_runtime::core::assets::AssetError> {
            self.inner.read(path)
        }
        fn exists(&self, path: &str) -> bool {
            self.inner.exists(path)
        }
        fn list(&self) -> Vec<String> {
            self.lists.fetch_add(1, Ordering::Relaxed);
            self.inner.list()
        }
        fn modified(&self, path: &str) -> Option<SystemTime> {
            self.inner.modified(path)
        }
        fn file_path(&self, path: &str) -> Option<PathBuf> {
            self.inner.file_path(path)
        }
    }

    #[test]
    fn typing_next_to_an_unknown_name_does_not_walk_the_project_again() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..50 {
            write(dir.path(), &format!("assets/tex/t{i}.png"), "x");
        }
        let assets = Counting {
            inner: FsAssetSource::new(dir.path()),
            lists: AtomicUsize::new(0),
        };
        // Its own write counter: tests running in parallel save project
        // files, which bumps the process-wide one.
        static GENERATION: AtomicU64 = AtomicU64::new(0);
        let index = NameIndex::with_generation(&GENERATION);
        let open = World::new();
        for i in 0..20 {
            let src = format!("fn on_start() {{\n    let w = world.find(\"Wheel_FL{i}\")\n}}\n");
            let d = find_warnings(&index, &assets, &[&open], "scripts/car.spk", &src);
            assert_eq!(d.len(), 1);
        }
        // Twenty keystrokes within the snapshot's lifetime walk once.
        assert_eq!(assets.lists.load(Ordering::Relaxed), 1, "project walks");
        // A name every world has needs no walk at all.
        let before = assets.lists.load(Ordering::Relaxed);
        index.invalidate();
        let mut w = World::new();
        w.spawn_named("Wheel");
        let d = find_warnings(
            &index,
            &assets,
            &[&w],
            "scripts/car.spk",
            "fn on_start() {\n    let w = world.find(\"Wheel\")\n}\n",
        );
        assert!(d.is_empty());
        assert_eq!(assets.lists.load(Ordering::Relaxed), before);
    }
}
