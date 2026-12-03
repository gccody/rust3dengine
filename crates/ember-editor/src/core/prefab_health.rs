//! Linked prefab instances whose prefab cannot be used.
//!
//! When a prefab file is moved, renamed or deleted outside the editor (or
//! becomes unreadable), its instances cannot follow it any more. They keep
//! the version they last showed and are saved in full, so nothing is lost,
//! but the user must be told and given a way out: point the instances at
//! the file's new location (relink), or turn them into ordinary entities
//! (unpack). This module finds such instances, suggests where the file may
//! have gone and relinks every instance of a lost prefab in one step.
//!
//! The list is kept up to date by the operations that can change it
//! (opening a document, hot reload, undo/redo, relink, unpack) so the GUI
//! can show it every frame without loading prefabs.

use std::collections::BTreeMap;

use ember_runtime::core::EntityId;
use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::prefab::{PrefabInstance, instance_roots};
use serde::Serialize;

use super::{EditorCore, EditorResult, invalid, prefabs::prefab_error};

/// Most relink suggestions returned.
const MAX_CANDIDATES: usize = 200;

/// An instance whose prefab cannot be loaded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PrefabProblem {
    /// The instance root.
    pub root: EntityId,
    /// The prefab the instance links to.
    pub path: String,
    /// The file does not exist (moved or deleted); otherwise it exists but
    /// cannot be used (see `message`).
    pub missing: bool,
    /// What is wrong, for people.
    pub message: String,
}

impl EditorCore {
    /// Finds the instances whose prefab cannot be loaded (see the module
    /// docs). Cheap: prefabs are cached.
    pub fn refresh_prefab_problems(&mut self) {
        let mut problems = BTreeMap::new();
        if self.play.is_none() {
            let broken = self.prefabs.placeholder_roots(&self.world);
            for root in broken {
                let Some(path) = self
                    .world
                    .get::<PrefabInstance>(root)
                    .map(|i| i.path.clone())
                else {
                    continue;
                };
                let missing = !self.assets.exists(&path);
                let message = if missing {
                    format!("`{path}` is missing (moved or deleted outside the editor)")
                } else {
                    match self.prefabs.expand(&path) {
                        Err(e) => format!("`{path}` cannot be used: {e}"),
                        Ok(_) => format!("`{path}` cannot be used"),
                    }
                };
                problems.insert(
                    root,
                    PrefabProblem {
                        root,
                        path,
                        missing,
                        message,
                    },
                );
            }
        }
        // Hot reload and opening the scene already logged the cause.
        self.prefab_problems = problems;
    }

    /// The instances whose prefab cannot be loaded, by root.
    pub fn prefab_problems(&self) -> &BTreeMap<EntityId, PrefabProblem> {
        &self.prefab_problems
    }

    /// The problem of the instance `id` is the root of, if any.
    pub fn prefab_problem(&self, id: EntityId) -> Option<&PrefabProblem> {
        self.prefab_problems.get(&id)
    }

    /// Prefabs of the project an instance of the lost prefab `path` could
    /// be relinked to: files with the same name first (where the file was
    /// most likely moved), then the others, each group sorted.
    pub fn relink_candidates(&self, path: &str) -> Vec<String> {
        let name = path.rsplit('/').next().unwrap_or(path);
        let mut same = Vec::new();
        let mut other = Vec::new();
        for p in self.assets.list() {
            if !p.ends_with(".prefab.ron") || p == path {
                continue;
            }
            if p.rsplit('/').next() == Some(name) {
                same.push(p);
            } else {
                other.push(p);
            }
        }
        same.extend(other);
        same.truncate(MAX_CANDIDATES);
        same
    }

    /// Relinks every instance that links directly to `from` (typically a
    /// prefab that went missing) to `to`, as one undo step. Returns the
    /// relinked roots.
    pub fn relink_prefab_all(&mut self, from: &str, to: &str) -> EditorResult<Vec<EntityId>> {
        let from = normalize_path(from).map_err(|e| invalid(e.to_string()))?;
        let to = normalize_path(to).map_err(|e| invalid(e.to_string()))?;
        if !to.ends_with(".prefab.ron") {
            return Err(invalid("prefab paths must end with .prefab.ron"));
        }
        if self.play.is_some() {
            return Err(super::EditorError::State(
                "stop play mode before relinking prefabs".into(),
            ));
        }
        let roots: Vec<EntityId> = instance_roots(&self.world)
            .into_iter()
            .filter(|&r| {
                self.world
                    .get::<PrefabInstance>(r)
                    .is_some_and(|i| i.path == from)
            })
            .collect();
        if roots.is_empty() {
            return Err(invalid(format!("no instance links to `{from}`")));
        }
        let label = format!("Relink {} to {to}", short(&from));
        let warnings = self.edit_assets(&label, |w, prefabs, _| {
            let mut warnings = Vec::new();
            for &root in &roots {
                warnings.extend(prefabs.relink(w, root, &to).map_err(prefab_error)?);
            }
            Ok(warnings)
        })?;
        for w in warnings {
            self.log.warn("editor", format!("{to}: {w}"));
        }
        self.log.info(
            "editor",
            format!("{} instance(s) of {from} now link to {to}", roots.len()),
        );
        self.refresh_prefab_problems();
        Ok(roots)
    }
}

fn short(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
