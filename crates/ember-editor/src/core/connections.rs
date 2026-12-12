//! Signal connections across the project: the Connections panel's list,
//! and keeping scenes and prefabs in step when a script symbol they name
//! is renamed.
//!
//! A connection made in the inspector's Events section is data in a scene
//! or prefab (`SignalConnection`): it names a signal of the emitting
//! script and a `pub fn` of a script on the target entity by *name*, and
//! an `export var` is stored by name in the entity's field overrides. Code
//! navigation that only looked at scripts left these behind: renaming a
//! `pub fn` broke every connection to it, and find references never
//! listed them. Godot keeps the same names in its scene files and has the
//! same problem; Ember treats them as references like any call.
//!
//! Every document is looked at the way the editor shows it: the open
//! document is the edited world (unsaved edits included), other scenes and
//! prefabs are loaded from disk with their linked prefab instances
//! expanded, so a connection on a prefab member placed in a scene is seen
//! where it is stored (the prefab, or the scene's override of it). A
//! target is resolved like the runtime resolves it: the connection's
//! script if it names one, else the first script of the target entity that
//! declares a `pub fn` of that name.
//!
//! A rename edits documents through the same data model a save uses
//! (parse, change the connection, write the document), never by text
//! replacement, so a same-named function of an unrelated script or a word
//! in an entity name is never touched.

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::prefab::{PrefabCache, PrefabInstance, membership_of};
use ember_runtime::core::scene::SceneFile;
use ember_runtime::core::{EntityId, Script, SignalConnection, World};
use serde::Serialize;
use spark::{SymbolKey, SymbolKind};

use super::{EditorCore, EditorError, EditorResult, invalid};

/// Largest scene or prefab file looked at by references and renames.
const MAX_DOCUMENT_BYTES: usize = 64 * 1024 * 1024;

/// One signal connection of a scene or prefab, as the Connections panel
/// lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConnectionRow {
    /// The scene or prefab file the connection is in.
    pub document: String,
    /// It is in the open document (the edited world).
    pub open: bool,
    /// The emitting entity.
    pub emitter: EntityId,
    /// Its hierarchy path (`Level / PlateGate / PressurePlate`).
    pub emitter_path: String,
    /// Position of the emitting script in the entity's list.
    pub script_index: usize,
    /// The emitting script.
    pub script: String,
    /// Position of the connection in that script's list.
    pub index: usize,
    /// The signal.
    pub signal: String,
    /// The entity whose function runs.
    pub target: EntityId,
    /// Its hierarchy path, or `(missing)` / `(none)`.
    pub target_path: String,
    /// The script of the target that declares the function, when it is
    /// found.
    pub target_script: Option<String>,
    /// The function.
    pub function: String,
    /// Number of constant arguments.
    pub args: usize,
    /// Why the connection cannot work, if it cannot.
    pub problem: Option<String>,
}

/// A script symbol scenes and prefabs can name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocSymbol {
    /// A `pub fn` connections call.
    Function {
        /// The declaring script.
        script: String,
        /// Its name.
        name: String,
    },
    /// A signal connections listen to.
    Signal {
        /// The declaring (emitting) script.
        script: String,
        /// Its name.
        name: String,
    },
    /// An `export var` whose value entities override.
    Field {
        /// The declaring script.
        script: String,
        /// Its name.
        name: String,
    },
}

impl DocSymbol {
    /// The document symbol a script symbol is, if documents can name it.
    pub fn of(core: &EditorCore, key: &SymbolKey) -> Option<Self> {
        if key.file.is_empty() || key.name.contains('.') || key.name.contains('@') {
            return None;
        }
        let (script, name) = (key.file.clone(), key.name.clone());
        match key.kind {
            SymbolKind::Function => Some(Self::Function { script, name }),
            SymbolKind::Signal => Some(Self::Signal { script, name }),
            SymbolKind::Global => core
                .script_interface(&script)
                .and_then(|i| i.variable(&name).map(|v| v.exported))
                .unwrap_or(false)
                .then_some(Self::Field { script, name }),
            _ => None,
        }
    }

    /// The name as written in documents.
    pub fn name(&self) -> &str {
        match self {
            Self::Function { name, .. } | Self::Signal { name, .. } | Self::Field { name, .. } => {
                name
            }
        }
    }

    /// The RON field before the quoted name (`function`, `signal`), for
    /// locating a site in a file.
    fn keyword(&self) -> &'static str {
        match self {
            Self::Function { .. } => "function",
            Self::Signal { .. } => "signal",
            Self::Field { .. } => "fields",
        }
    }
}

/// One place in a scene or prefab that names a script symbol.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DocumentSite {
    /// The scene or prefab file.
    pub document: String,
    /// It is in the open document (the edited world).
    pub open: bool,
    /// The entity holding the connection or field value.
    pub entity: EntityId,
    /// Its hierarchy path.
    pub entity_path: String,
    /// What names the symbol, for a results list
    /// (`PressurePlate.turned_on → Door.open_door`).
    pub what: String,
}

/// What a rename changes in one scene or prefab file on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentRename {
    /// The file.
    pub path: String,
    /// Its text when planned.
    pub before: String,
    /// Its text after the rename.
    pub after: String,
    /// The renamed sites.
    pub sites: Vec<DocumentSite>,
}

/// The hierarchy path of an entity (`Level / Gate / Door`), or `(missing)`.
pub fn entity_path(world: &World, id: EntityId) -> String {
    if !id.is_valid() {
        return "(none)".to_string();
    }
    if !world.contains(id) {
        return format!("(missing entity {id})");
    }
    let mut parts = Vec::new();
    let mut cur = Some(id);
    let mut guard = 0;
    while let Some(e) = cur {
        let name = world.name(e);
        parts.push(if name.is_empty() {
            format!("Entity {e}")
        } else {
            name
        });
        cur = world.parent(e);
        guard += 1;
        if guard > 256 {
            break;
        }
    }
    parts.reverse();
    parts.join(" / ")
}

/// Is the entity's script list stored in this document (not only
/// expanded from a prefab it links to)? A prefab member's connections
/// live in the prefab unless the instance overrides its script.
fn stored_here(world: &World, id: EntityId) -> bool {
    let Some(m) = membership_of(world, id) else {
        return true;
    };
    world.get::<PrefabInstance>(m.root).is_none_or(|inst| {
        inst.overrides
            .get(&m.key)
            .is_some_and(|o| o.set.contains_key("script"))
    })
}

/// A loaded scene or prefab document.
struct Document {
    world: World,
    /// The prefab root (prefabs only).
    root: Option<EntityId>,
    scene: Option<SceneFile>,
    header: String,
}

fn load_document(cache: &mut PrefabCache, path: &str, text: &str) -> EditorResult<Document> {
    if path.ends_with(".prefab.ron") {
        let (world, root, _) = cache.edit_world(path).map_err(|e| invalid(e.to_string()))?;
        let header = cache
            .load(path)
            .map(|p| p.header.clone())
            .unwrap_or_default();
        Ok(Document {
            world,
            root: Some(root),
            scene: None,
            header,
        })
    } else {
        let (scene, _) =
            SceneFile::from_ron_with_warnings(text).map_err(|e| invalid(format!("{path}: {e}")))?;
        let mut world = scene.to_world().map_err(|e| invalid(e.to_string()))?;
        let _ = cache.materialize_instances(&mut world);
        let _ = cache.take_warnings();
        let header = scene.header.clone();
        Ok(Document {
            world,
            root: None,
            scene: Some(scene),
            header,
        })
    }
}

fn save_document(cache: &mut PrefabCache, path: &str, mut doc: Document) -> EditorResult<String> {
    if let Some(root) = doc.root {
        let (_, text) = cache
            .document_from_edit_world(&mut doc.world, path, root, &doc.header)
            .map_err(|e| invalid(e.to_string()))?;
        let _ = cache.take_warnings();
        return Ok(text);
    }
    let scene = doc
        .scene
        .ok_or_else(|| invalid(format!("{path} is not a scene")))?;
    cache.sync_all(&mut doc.world);
    let (records, _) = cache.document_records(&doc.world, None);
    let _ = cache.take_warnings();
    let mut out = SceneFile::from_records(scene.name, scene.settings, records);
    out.header = doc.header;
    out.to_ron().map_err(|e| invalid(format!("{path}: {e}")))
}

/// Line, column and byte range of the `nth` place in `text` where `word`
/// is written as a quoted string after `keyword` (a RON field or JSON
/// key), or the first quoted `word`, or the start of the file.
fn locate(text: &str, keyword: &str, word: &str, nth: usize) -> (usize, usize, usize, usize) {
    let quoted = format!("\"{word}\"");
    let field_key = format!("/{word}\"");
    let mut hits = Vec::new();
    for (i, _) in text.match_indices(&quoted) {
        let before = text[..i].trim_end();
        let before = before.strip_suffix(':').unwrap_or(before).trim_end();
        let before = before.trim_end_matches('"');
        let keyed = before.ends_with(keyword)
            || (keyword == "fields" && text[i + quoted.len()..].trim_start().starts_with(':'));
        if keyed {
            hits.push(i + 1);
        }
    }
    if keyword == "fields" {
        hits.extend(text.match_indices(&field_key).map(|(i, _)| i + 1));
        hits.sort_unstable();
    }
    let at = hits
        .get(nth)
        .or(hits.first())
        .copied()
        .or_else(|| text.find(&quoted).map(|i| i + 1));
    match at {
        Some(s) => {
            let (line, col) = super::search::line_col(text, s);
            (line, col, s, s + word.len())
        }
        None => (1, 1, 0, 0),
    }
}

impl EditorCore {
    /// The open document's path (the prefab being edited, or the scene),
    /// or `None` for a core opened for tools (the language server), which
    /// edits no document: every scene is read from disk there.
    pub(crate) fn open_document_path(&self) -> Option<String> {
        if self.tools_only {
            return None;
        }
        Some(
            self.prefab_mode()
                .map_or_else(|| self.scene_path.clone(), str::to_string),
        )
    }

    /// The script of the target entity in `world` that a connection calls:
    /// its `script` if set, else the first script of the target declaring
    /// a `pub fn` named like the connection's function.
    pub fn connection_target_script(&self, world: &World, c: &SignalConnection) -> Option<String> {
        if !c.target.is_valid() || !world.contains(c.target) {
            return None;
        }
        let target = world.get::<Script>(c.target).map(|s| (*s).clone())?;
        target
            .slots()
            .filter(|s| !s.path.is_empty())
            .filter(|s| c.script.is_empty() || s.path == c.script)
            .find(|s| self.declares_pub_fn(s.path, &c.function))
            .map(|s| s.path.to_string())
            .or_else(|| (!c.script.is_empty()).then(|| c.script.clone()))
    }

    /// Does the script at `path` declare `pub fn name`? Read from its
    /// interface, or from its syntax when it does not compile (a mistake
    /// elsewhere in the script must not hide its connections from a
    /// rename).
    fn declares_pub_fn(&self, path: &str, name: &str) -> bool {
        if let Some(i) = self.script_interface(path) {
            return i.function(name).is_some();
        }
        let Ok(text) = self.read_script_bounded(path) else {
            return false;
        };
        let (program, _) = spark::parser::parse(&text);
        program
            .items
            .iter()
            .any(|item| matches!(item, spark::ast::Item::Fn(f) if f.public && f.name.name == name))
    }

    /// The connections of one document world, in entity order.
    fn connection_rows(&self, document: &str, open: bool, world: &World) -> Vec<ConnectionRow> {
        let mut out = Vec::new();
        for id in world.entities() {
            let Some(script) = world.get::<Script>(id).map(|s| (*s).clone()) else {
                continue;
            };
            for slot in script.slots() {
                for (i, c) in slot.connections.iter().enumerate() {
                    out.push(ConnectionRow {
                        document: document.to_string(),
                        open,
                        emitter: id,
                        emitter_path: entity_path(world, id),
                        script_index: slot.index,
                        script: slot.path.to_string(),
                        index: i,
                        signal: c.signal.clone(),
                        target: c.target,
                        target_path: entity_path(world, c.target),
                        target_script: self.connection_target_script(world, c),
                        function: c.function.clone(),
                        args: c.args.len(),
                        problem: self.connection_problem_in(world, slot.path, c),
                    });
                }
            }
        }
        out
    }

    /// Every signal connection of the open document (the scene, or the
    /// prefab being edited) and of every prefab file of the project: the
    /// Connections panel. Rows of the open document reflect unsaved
    /// edits; prefab files are read from disk.
    pub fn all_connections(&self) -> Vec<ConnectionRow> {
        let open = self.open_document_path();
        let mut rows = match &open {
            Some(p) => self.connection_rows(p, true, &self.world),
            None => Vec::new(),
        };
        let prefabs: Vec<String> = self
            .assets
            .list()
            .into_iter()
            .filter(|p| p.ends_with(".prefab.ron") && !p.split('/').any(|s| s.starts_with('.')))
            .filter(|p| Some(p) != open.as_ref())
            .collect();
        let mut cache = PrefabCache::new(self.assets.clone());
        for path in prefabs {
            let Ok(text) = self.assets.read_string(&path) else {
                continue;
            };
            if !text.contains("connections") {
                continue;
            }
            if let Ok(doc) = load_document(&mut cache, &path, &text) {
                rows.extend(self.connection_rows(&path, false, &doc.world));
            }
        }
        rows
    }

    /// The places in `world` that name `symbol` (connections calling or
    /// listening to it, field values of it); with `rename`, renames them
    /// to `new_name`: the second value holds the entities' renamed script
    /// lists, for the caller to insert. Only sites stored in the document
    /// itself are listed (see [`stored_here`]), but every matching site is
    /// renamed, so the world stays consistent.
    fn document_sites(
        &self,
        document: &str,
        open: bool,
        world: &World,
        symbol: &DocSymbol,
        rename: Option<&str>,
    ) -> (Vec<DocumentSite>, Vec<(EntityId, Script)>) {
        let mut sites = Vec::new();
        let mut renamed = Vec::new();
        for id in world.entities() {
            let Some(mut script) = world.get::<Script>(id).map(|s| (*s).clone()) else {
                continue;
            };
            // Resolve every target before changing anything (resolution
            // reads the target's scripts, possibly this entity's).
            let mut hits: Vec<(usize, Option<usize>, String)> = Vec::new();
            for slot in script.slots() {
                match symbol {
                    DocSymbol::Field { script: s, name } => {
                        if slot.path == s && slot.fields.contains_key(name) {
                            hits.push((
                                slot.index,
                                None,
                                format!("{}: export var {name}", world.name(id)),
                            ));
                        }
                    }
                    DocSymbol::Signal { script: s, name } => {
                        for (i, c) in slot.connections.iter().enumerate() {
                            if slot.path == s && c.signal == *name {
                                hits.push((
                                    slot.index,
                                    Some(i),
                                    format!(
                                        "{}.{} → {}.{}()",
                                        world.name(id),
                                        c.signal,
                                        world.name(c.target),
                                        c.function
                                    ),
                                ));
                            }
                        }
                    }
                    DocSymbol::Function { script: s, name } => {
                        for (i, c) in slot.connections.iter().enumerate() {
                            if c.function == *name
                                && self.connection_target_script(world, c).as_deref()
                                    == Some(s.as_str())
                            {
                                hits.push((
                                    slot.index,
                                    Some(i),
                                    format!(
                                        "{}.{} → {}.{}()",
                                        world.name(id),
                                        c.signal,
                                        world.name(c.target),
                                        c.function
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
            if hits.is_empty() {
                continue;
            }
            if stored_here(world, id) {
                for (_, _, what) in &hits {
                    sites.push(DocumentSite {
                        document: document.to_string(),
                        open,
                        entity: id,
                        entity_path: entity_path(world, id),
                        what: what.clone(),
                    });
                }
            }
            let Some(new) = rename else {
                continue;
            };
            for (slot_index, conn, _) in &hits {
                let Some(slot) = script.slot_mut(*slot_index) else {
                    continue;
                };
                match (symbol, conn) {
                    (DocSymbol::Field { name, .. }, _) => {
                        if !slot.fields.contains_key(new)
                            && let Some(v) = slot.fields.remove(name)
                        {
                            slot.fields.insert(new.to_string(), v);
                        }
                    }
                    (DocSymbol::Signal { .. }, Some(i)) => {
                        if let Some(c) = slot.connections.get_mut(*i) {
                            c.signal = new.to_string();
                        }
                    }
                    (DocSymbol::Function { .. }, Some(i)) => {
                        if let Some(c) = slot.connections.get_mut(*i) {
                            c.function = new.to_string();
                        }
                    }
                    _ => {}
                }
            }
            renamed.push((id, script));
        }
        (sites, renamed)
    }

    /// The scene and prefab files to look at for `symbol`: every one
    /// whose text names it, except the open document (and the scene
    /// waiting behind an open prefab), prefabs first.
    fn documents_naming(&self, symbol: &DocSymbol) -> Vec<(String, String)> {
        let open = self.open_document_path();
        let waiting = self.waiting_scene_path();
        let quoted = format!("\"{}\"", symbol.name());
        let keyed = format!("/{}\"", symbol.name());
        let mut docs: Vec<(String, String)> = self
            .assets
            .list()
            .into_iter()
            .filter(|p| p.ends_with(".prefab.ron") || p.ends_with(".scene.ron"))
            .filter(|p| !p.split('/').any(|s| s.starts_with('.')))
            .filter(|p| Some(p) != open.as_ref() && Some(p) != waiting.as_ref())
            .filter_map(|p| {
                let text = self.assets.read_string(&p).ok()?;
                (text.len() <= MAX_DOCUMENT_BYTES
                    && (text.contains(&quoted) || text.contains(&keyed)))
                .then_some((p, text))
            })
            .collect();
        docs.sort_by_key(|(p, _)| (!p.ends_with(".prefab.ron"), p.clone()));
        docs
    }

    /// Every place in the project's scenes and prefabs that names
    /// `symbol`, as script references: the open document's (from the
    /// edited world) and those of the files on disk.
    pub fn document_references(&self, symbol: &DocSymbol) -> Vec<super::code_nav::Reference> {
        let mut out = Vec::new();
        if let Some(open) = self.open_document_path() {
            let (sites, _) = self.document_sites(&open, true, &self.world, symbol, None);
            let text = self.assets.read_string(&open).unwrap_or_default();
            out.extend(self.site_references(&open, &text, symbol, sites));
        }
        for (path, text) in self.documents_naming(symbol) {
            let mut cache = PrefabCache::new(self.assets.clone());
            let Ok(doc) = load_document(&mut cache, &path, &text) else {
                continue;
            };
            let (sites, _) = self.document_sites(&path, false, &doc.world, symbol, None);
            out.extend(self.site_references(&path, &text, symbol, sites));
        }
        out
    }

    fn site_references(
        &self,
        path: &str,
        text: &str,
        symbol: &DocSymbol,
        sites: Vec<DocumentSite>,
    ) -> Vec<super::code_nav::Reference> {
        sites
            .into_iter()
            .enumerate()
            .map(|(n, site)| {
                let (line, col, start, end) = locate(text, symbol.keyword(), symbol.name(), n);
                super::code_nav::Reference {
                    location: super::code_nav::SymbolLocation {
                        path: path.to_string(),
                        line,
                        col,
                        start,
                        end,
                    },
                    text: format!("{}  ({})", site.what, site.entity_path),
                    declaration: false,
                    site: Some(site),
                }
            })
            .collect()
    }

    /// Plans renaming `symbol` to `new_name` in the scene and prefab files
    /// on disk (the open document is renamed in memory by
    /// [`EditorCore::rename_in_open_document`]). Prefabs are renamed
    /// first, and scenes are expanded against the renamed prefabs, so an
    /// instance only changes where it overrides the connection. Files that
    /// cannot be loaded are listed in the second value.
    pub(crate) fn plan_document_rename(
        &self,
        symbol: &DocSymbol,
        new_name: &str,
    ) -> (Vec<DocumentRename>, Vec<String>) {
        let mut cache = PrefabCache::new(self.assets.clone());
        let mut out = Vec::new();
        let mut skipped = Vec::new();
        for (path, text) in self.documents_naming(symbol) {
            let mut doc = match load_document(&mut cache, &path, &text) {
                Ok(d) => d,
                Err(e) => {
                    skipped.push(format!("{path}: {e}"));
                    continue;
                }
            };
            let (sites, renamed) =
                self.document_sites(&path, false, &doc.world, symbol, Some(new_name));
            if sites.is_empty() {
                continue;
            }
            for (id, script) in renamed {
                let _ = doc.world.insert(id, script);
            }
            let after = match save_document(&mut cache, &path, doc) {
                Ok(t) => t,
                Err(e) => {
                    skipped.push(format!("{path}: {e}"));
                    continue;
                }
            };
            if path.ends_with(".prefab.ron")
                && let Ok(prefab) = ember_runtime::core::scene::Prefab::from_ron(&after)
            {
                cache.store(&path, prefab, &after);
            }
            if after != text {
                out.push(DocumentRename {
                    path,
                    before: text,
                    after,
                    sites,
                });
            }
        }
        if let Some(waiting) = self.waiting_scene_path()
            && let Ok(text) = self.assets.read_string(&waiting)
            && text.contains(&format!("\"{}\"", symbol.name()))
        {
            skipped.push(format!(
                "{waiting}: close the prefab being edited and rename again to update this scene"
            ));
        }
        (out, skipped)
    }

    /// The open document's sites naming `symbol`.
    pub(crate) fn open_document_sites(&self, symbol: &DocSymbol) -> Vec<DocumentSite> {
        match self.open_document_path() {
            Some(open) => {
                self.document_sites(&open, true, &self.world, symbol, None)
                    .0
            }
            None => Vec::new(),
        }
    }

    /// Renames the open document's sites naming `symbol` to `new_name`, in
    /// memory. The caller records the undo step and syncs prefab
    /// instances.
    pub(crate) fn rename_in_open_document(&mut self, symbol: &DocSymbol, new_name: &str) {
        let Some(open) = self.open_document_path() else {
            return;
        };
        let (_, renamed) = self.document_sites(&open, true, &self.world, symbol, Some(new_name));
        for (id, script) in renamed {
            let _ = self.world.insert(id, script);
        }
    }

    /// Writes planned document renames, refusing them all when one of the
    /// files changed since the plan. Returns the file changes for the undo
    /// step.
    pub(crate) fn write_document_renames(
        &mut self,
        docs: &[DocumentRename],
    ) -> EditorResult<Vec<crate::history::FileChange>> {
        let changed: Vec<&str> = docs
            .iter()
            .filter(|d| self.assets.read_string(&d.path).ok().as_deref() != Some(&d.before))
            .map(|d| d.path.as_str())
            .collect();
        if !changed.is_empty() {
            return Err(EditorError::Conflict(format!(
                "{} changed since the preview; nothing was renamed",
                changed.join(", ")
            )));
        }
        let mut changes = Vec::new();
        for d in docs {
            self.write_asset_text(&d.path, &d.after)?;
            changes.push(crate::history::FileChange {
                path: d.path.clone(),
                before: Some(d.before.clone().into_bytes()),
                after: Some(d.after.clone().into_bytes()),
            });
            if d.path.ends_with(".prefab.ron") {
                self.prefabs.invalidate(&d.path);
                let _ = self.prefabs.rebuild_dependents(&mut self.world, &d.path);
            }
        }
        Ok(changes)
    }
}

#[cfg(test)]
mod tests;
