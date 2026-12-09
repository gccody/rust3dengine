//! Saving the editor preferences without losing another editor's changes.
//!
//! The preferences file is shared by every editor and launcher the user has
//! open. Writing the whole in-memory copy would undo what the others saved
//! since this editor started: a recent project removed in a launcher came
//! back, a shortcut remapped in a second editor was reset. So a save is a
//! read-modify-write of only what *this* process changed: [`PrefsFile`]
//! remembers the preferences as they were last read or written (the base),
//! and [`PrefsFile::save`] applies the difference between that base and the
//! current preferences to the file as it is on disk now.
//!
//! Settings are merged key by key (nested objects such as the keymap's
//! per-command overrides key by key too), so two editors changing different
//! settings both win. The recent-project list is merged as an ordered set:
//! projects this editor opened move to the front, projects it removed go,
//! and the rest keeps the order on disk, so a project another program
//! removed stays removed. Settings this version does not know (written by a
//! newer editor) are kept as they are on disk.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::state::Prefs;
use super::{MAX_PREFS_BYTES, load_prefs, parse_prefs, prefs_backup_path, same_json, write_atomic};

/// The preferences key merged as an ordered set (see the module docs).
const RECENT: &str = "recent_projects";

/// Where the preferences live and what they were when last read or saved.
#[derive(Clone, Debug, Default)]
pub struct PrefsFile {
    path: Option<PathBuf>,
    /// The preferences (as JSON) this process last read from or wrote to
    /// the file; `None` before the first load (everything counts as
    /// changed).
    base: Option<Value>,
}

impl PrefsFile {
    /// Loads the preferences at `path` (defaults when the file is missing,
    /// see [`load_prefs`]) and remembers them as the base for merging.
    pub fn load(path: Option<PathBuf>) -> (Prefs, PrefsFile) {
        let prefs = load_prefs(path.as_deref());
        let base = serde_json::to_value(&prefs).ok();
        (prefs, PrefsFile { path, base })
    }

    /// A file whose content was read as `prefs` (the base for merging).
    pub fn new(path: Option<PathBuf>, prefs: &Prefs) -> PrefsFile {
        PrefsFile {
            path,
            base: serde_json::to_value(prefs).ok(),
        }
    }

    /// The file (`None`: preferences are not saved).
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Writes this process's changes to `prefs` into the file as it is on
    /// disk now (see the module docs) and takes back the merged recent
    /// list, so the editor's File menu shows what the file holds. Returns
    /// `false` when nothing is saved (no file, or saving is blocked because
    /// the file could not be read and kept).
    pub fn save(&mut self, prefs: &mut Prefs) -> io::Result<bool> {
        let Some(path) = self.path.clone() else {
            return Ok(false);
        };
        if prefs.save_blocked {
            return Ok(false);
        }
        let ours = match serde_json::to_value(&*prefs) {
            Ok(Value::Object(m)) => m,
            Ok(_) => return Err(io::Error::other("preferences are not a JSON object")),
            Err(e) => return Err(io::Error::other(e)),
        };
        let mut disk = read_object(&path)?;
        merge_object(&mut disk, self.base.as_ref(), &ours);
        let merged = Value::Object(disk);
        let text = serde_json::to_string_pretty(&merged).map_err(io::Error::other)?;
        write_atomic(&path, text.as_bytes())?;
        // Take back the merged recent list (another program's removals and
        // additions); every other setting keeps this editor's value.
        let (on_disk, _) = parse_prefs(&text);
        prefs.recent_projects = on_disk.recent_projects;
        self.base = serde_json::to_value(&*prefs).ok();
        Ok(true)
    }

    /// Takes the settings `keys` from the file into `prefs` (after another
    /// writer, such as the `prefs.set` RPC method, changed them on disk),
    /// keeping every other setting as it is in memory. The taken values
    /// become the base, so the next [`Self::save`] does not write them
    /// back as this editor's changes.
    pub fn adopt(&mut self, prefs: &mut Prefs, keys: &[String]) {
        let Some(path) = &self.path else {
            return;
        };
        if keys.is_empty() {
            return;
        }
        // Read without the backup `load_prefs` makes of a file with
        // settings this version does not know: the file is not replaced here.
        let disk = match std::fs::read_to_string(path) {
            Ok(text) if text.len() <= MAX_PREFS_BYTES => parse_prefs(&text).0,
            _ => return,
        };
        let (Ok(Value::Object(from)), Ok(Value::Object(mut now))) =
            (serde_json::to_value(&disk), serde_json::to_value(&*prefs))
        else {
            return;
        };
        let mut base = match self.base.take() {
            Some(Value::Object(m)) => m,
            _ => now.clone(),
        };
        for key in keys {
            if let Some(v) = from.get(key) {
                now.insert(key.clone(), v.clone());
                base.insert(key.clone(), v.clone());
            }
        }
        let blocked = prefs.save_blocked;
        if let Ok(p) = serde_json::from_value::<Prefs>(Value::Object(now)) {
            *prefs = p;
            prefs.save_blocked = blocked;
        }
        self.base = Some(Value::Object(base));
    }
}

/// Changes settings by name (`values`: setting → new value, as the
/// preferences file stores it). Every value is checked before anything
/// changes: an unknown setting or a value of the wrong type is an error
/// naming it. Values are then repaired like a hand-edited file (clamped
/// into range, see [`Prefs::sanitize`]). Returns the settings whose value
/// changed and those stored differently from what was given (clamped or
/// replaced).
pub fn apply_values(
    prefs: &mut Prefs,
    values: &Map<String, Value>,
) -> Result<(Vec<String>, Vec<String>), String> {
    let Ok(Value::Object(before)) = serde_json::to_value(&*prefs) else {
        return Err("the preferences cannot be read as JSON".into());
    };
    let mut next = before.clone();
    for (key, value) in values {
        if !before.contains_key(key) {
            let known: Vec<&str> = before.keys().map(String::as_str).collect();
            return Err(format!(
                "unknown setting `{key}` (settings: {})",
                known.join(", ")
            ));
        }
        let mut trial = before.clone();
        trial.insert(key.clone(), value.clone());
        if let Err(e) = serde_json::from_value::<Prefs>(Value::Object(trial)) {
            return Err(format!("`{key}`: {e}"));
        }
        next.insert(key.clone(), value.clone());
    }
    let mut out: Prefs = serde_json::from_value(Value::Object(next)).map_err(|e| e.to_string())?;
    out.sanitize();
    out.save_blocked = prefs.save_blocked;
    let Ok(Value::Object(after)) = serde_json::to_value(&out) else {
        return Err("the preferences cannot be written as JSON".into());
    };
    let changed = after
        .iter()
        .filter(|(k, v)| before.get(*k).is_none_or(|b| !same_json(b, v)))
        .map(|(k, _)| k.clone())
        .collect();
    let adjusted = values
        .iter()
        .filter(|(k, v)| after.get(*k).is_none_or(|a| !same_json(a, v)))
        .map(|(k, _)| k.clone())
        .collect();
    *prefs = out;
    Ok((changed, adjusted))
}

/// The file's settings as a JSON object: empty when it does not exist. A
/// file that is not a JSON object (damaged, or too large) is kept as the
/// backup file first, as loading does, and then replaced.
fn read_object(path: &Path) -> io::Result<Map<String, Value>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(e),
    };
    if bytes.len() <= MAX_PREFS_BYTES
        && let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&bytes)
    {
        return Ok(m);
    }
    write_atomic(&prefs_backup_path(path), &bytes)?;
    log::warn!(
        "editor preferences {} were damaged; the old file was kept as {}",
        path.display(),
        prefs_backup_path(path).display()
    );
    Ok(Map::new())
}

/// Applies the changes from `base` to `ours` onto `disk` (three-way merge,
/// see the module docs). Without a base every setting counts as changed.
pub fn merge_object(
    disk: &mut Map<String, Value>,
    base: Option<&Value>,
    ours: &Map<String, Value>,
) {
    let base = base.and_then(Value::as_object);
    for (key, mine) in ours {
        let was = base.and_then(|b| b.get(key));
        if was.is_some_and(|w| same_json(w, mine)) {
            // Unchanged here: the file's value (another editor's) stands.
            disk.entry(key.clone()).or_insert_with(|| mine.clone());
            continue;
        }
        match (key.as_str(), disk.get_mut(key), was, mine) {
            (RECENT, Some(Value::Array(theirs)), Some(Value::Array(was)), Value::Array(mine)) => {
                let merged = merge_recent(theirs, was, mine);
                *theirs = merged;
            }
            (_, Some(Value::Object(theirs)), Some(was @ Value::Object(_)), Value::Object(mine)) => {
                merge_object(theirs, Some(was), mine);
            }
            _ => {
                disk.insert(key.clone(), mine.clone());
            }
        }
    }
    // Settings this editor dropped (an emptied optional section).
    if let Some(base) = base {
        for key in base.keys() {
            if !ours.contains_key(key) {
                disk.remove(key);
            }
        }
    }
}

/// Merges recent-project lists (most recent first) as ordered sets: the
/// projects `mine` moved to the front or added since `base` lead, those it
/// removed go, and the others keep `theirs`'s order (and its removals).
pub fn merge_recent(theirs: &[Value], base: &[Value], mine: &[Value]) -> Vec<Value> {
    // The projects touched here are the longest prefix of `mine` whose rest
    // is still in `base`'s order (opening a project moves it to the front).
    let mut split = 0;
    while !is_subsequence(&mine[split..], base) {
        split += 1;
    }
    let front = &mine[..split];
    let removed: Vec<&Value> = base.iter().filter(|b| !mine.contains(b)).collect();
    let mut out: Vec<Value> = front.to_vec();
    for t in theirs {
        if !front.contains(t) && !removed.contains(&t) && !out.contains(t) {
            out.push(t.clone());
        }
    }
    out
}

/// Is `sub` a subsequence of `of` (same order, gaps allowed)?
fn is_subsequence(sub: &[Value], of: &[Value]) -> bool {
    let mut it = of.iter();
    sub.iter().all(|s| it.any(|o| o == s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::keymap::KeymapPreset;
    use serde_json::json;

    fn recent(v: &[&str]) -> Vec<Value> {
        v.iter().map(|s| json!(s)).collect()
    }

    #[test]
    fn recent_lists_merge_as_ordered_sets() {
        // Opening c here, another program removed b.
        let merged = merge_recent(
            &recent(&["a", "d"]),
            &recent(&["a", "b", "d"]),
            &recent(&["c", "a", "b", "d"]),
        );
        assert_eq!(merged, recent(&["c", "a", "d"]));
        // Reopening d here moves it to the front; the other side added e.
        let merged = merge_recent(
            &recent(&["e", "a", "b", "d"]),
            &recent(&["a", "b", "d"]),
            &recent(&["d", "a", "b"]),
        );
        assert_eq!(merged, recent(&["d", "e", "a", "b"]));
        // Removing a here keeps the other side's order.
        let merged = merge_recent(&recent(&["b", "a"]), &recent(&["a", "b"]), &recent(&["b"]));
        assert_eq!(merged, recent(&["b"]));
        // Nothing changed elsewhere: the result is ours exactly.
        let ours = recent(&["x", "a", "y", "b"]);
        assert_eq!(
            merge_recent(&recent(&["a", "b"]), &recent(&["a", "b"]), &ours),
            ours
        );
    }

    #[test]
    fn a_save_writes_only_what_this_editor_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("editor_prefs.json");
        let (a, b, c) = (
            dir.path().join("a"),
            dir.path().join("b"),
            dir.path().join("c"),
        );
        crate::gui::store_prefs(
            &path,
            &Prefs {
                recent_projects: vec![a.clone(), b.clone()],
                ..Prefs::default()
            },
        )
        .unwrap();
        // Two editors start from the same file.
        let (mut one, mut one_file) = PrefsFile::load(Some(path.clone()));
        let (mut two, mut two_file) = PrefsFile::load(Some(path.clone()));
        // The first opens c, changes the UI scale and remaps a command.
        one.recent_projects.insert(0, c.clone());
        one.ui_scale = 1.5;
        one.keymap
            .overrides
            .insert("save_as".into(), vec!["Ctrl+Alt+S".into()]);
        assert!(one_file.save(&mut one).unwrap());
        // The second (a launcher, say) removes b, switches the preset and
        // remaps another command; it saves later with its stale copy.
        two.recent_projects.retain(|p| p != &b);
        two.keymap.preset = KeymapPreset::Godot;
        two.keymap
            .overrides
            .insert("frame".into(), vec!["Ctrl+Alt+F".into()]);
        assert!(two_file.save(&mut two).unwrap());
        let disk = load_prefs(Some(&path));
        assert_eq!(
            disk.recent_projects,
            vec![c.clone(), a.clone()],
            "b stays removed"
        );
        assert_eq!(disk.ui_scale, 1.5, "the first editor's scale survived");
        assert_eq!(disk.keymap.preset, KeymapPreset::Godot);
        assert_eq!(
            disk.keymap.overrides.len(),
            2,
            "{:?}",
            disk.keymap.overrides
        );
        // The second editor's File menu shows the merged list...
        assert_eq!(two.recent_projects, disk.recent_projects);
        // ...and saving the first again (nothing new) changes nothing.
        assert!(one_file.save(&mut one).unwrap());
        let again = load_prefs(Some(&path));
        assert_eq!(again, disk);
        assert_eq!(one.ui_scale, 1.5);
    }

    #[test]
    fn unknown_settings_survive_and_a_damaged_file_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("editor_prefs.json");
        std::fs::write(
            &path,
            r#"{"ui_scale": 1.25, "from_a_newer_editor": [1, 2]}"#,
        )
        .unwrap();
        let (mut prefs, mut file) = PrefsFile::load(Some(path.clone()));
        prefs.camera_speed = 3.0;
        file.save(&mut prefs).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["from_a_newer_editor"], json!([1, 2]));
        assert_eq!(v["camera_speed"], json!(3.0));
        assert_eq!(v["ui_scale"], json!(1.25));
        // Damaged after the load: the save keeps the damaged bytes aside.
        std::fs::write(&path, "{ not json").unwrap();
        prefs.camera_speed = 4.0;
        file.save(&mut prefs).unwrap();
        assert_eq!(
            std::fs::read_to_string(prefs_backup_path(&path)).unwrap(),
            "{ not json"
        );
        assert_eq!(load_prefs(Some(&path)).camera_speed, 4.0);
        // No file and blocked preferences save nothing.
        let mut none = PrefsFile::default();
        assert!(!none.save(&mut prefs).unwrap());
        prefs.save_blocked = true;
        assert!(!file.save(&mut prefs).unwrap());
    }

    #[test]
    fn settings_change_by_name_with_checks() {
        let mut prefs = Prefs::default();
        let values = json!({"ui_scale": 9.0, "invert_y": true, "camera_speed": 1.0});
        let (changed, adjusted) = apply_values(&mut prefs, values.as_object().unwrap()).unwrap();
        assert_eq!(changed, vec!["invert_y", "ui_scale"]);
        assert_eq!(adjusted, vec!["ui_scale"], "clamped to 2.5");
        assert_eq!(prefs.ui_scale, 2.5);
        for bad in [json!({"no_such": 1}), json!({"invert_y": "yes"})] {
            let before = prefs.clone();
            let e = apply_values(&mut prefs, bad.as_object().unwrap()).unwrap_err();
            assert!(e.contains("no_such") || e.contains("invert_y"), "{e}");
            assert_eq!(prefs, before, "nothing changes on an error");
        }
    }

    #[test]
    fn adopted_settings_are_not_written_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("editor_prefs.json");
        let (mut prefs, mut file) = PrefsFile::load(Some(path.clone()));
        prefs.camera_speed = 2.0; // unsaved change of this editor
        // Another writer changes the UI scale on disk.
        crate::gui::store_prefs(
            &path,
            &Prefs {
                ui_scale: 2.0,
                ..Prefs::default()
            },
        )
        .unwrap();
        file.adopt(&mut prefs, &["ui_scale".to_string()]);
        assert_eq!(prefs.ui_scale, 2.0);
        assert_eq!(prefs.camera_speed, 2.0, "unsaved changes stay");
        file.save(&mut prefs).unwrap();
        let disk = load_prefs(Some(&path));
        assert_eq!((disk.ui_scale, disk.camera_speed), (2.0, 2.0));
    }
}
