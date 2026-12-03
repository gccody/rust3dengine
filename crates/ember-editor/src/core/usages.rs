//! "Find usages" for assets: which scenes, prefabs, scripts, materials and
//! other project files reference a file (or anything inside a folder).
//!
//! Every place that stores an asset reference — scene and prefab RON,
//! material files, the project manifest, string literals and `import`s in
//! scripts — writes the project-relative path as a quoted string, so a
//! quote-delimited text search finds them all without knowing each format.
//! This is the same rule [`EditorCore::rename_asset`] uses to rewrite
//! references, so "find usages" lists exactly what a rename would update.
//! The open scene is searched as it is in memory (unsaved edits included).

use ember_runtime::core::assets::{AssetSource, normalize_path};
use serde::Serialize;

use super::{EditorCore, EditorResult, invalid};

/// Most usages reported for one asset.
pub const MAX_USAGES: usize = 2000;
/// Text files larger than this are not searched.
const MAX_SEARCHED_FILE: usize = 16 * 1024 * 1024;

/// What kind of file a usage is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageKind {
    /// A scene (`.scene.ron`).
    Scene,
    /// A prefab (`.prefab.ron`).
    Prefab,
    /// A Spark script.
    Script,
    /// A material (`.material.ron`).
    Material,
    /// The project manifest or another project file.
    Other,
}

impl UsageKind {
    /// Classifies a referencing file by name.
    pub fn of(path: &str) -> Self {
        if path.ends_with(".scene.ron") {
            UsageKind::Scene
        } else if path.ends_with(".prefab.ron") {
            UsageKind::Prefab
        } else if path.ends_with(".spk") {
            UsageKind::Script
        } else if path.ends_with(".material.ron") {
            UsageKind::Material
        } else {
            UsageKind::Other
        }
    }

    /// Display name.
    pub fn label(self) -> &'static str {
        match self {
            UsageKind::Scene => "scene",
            UsageKind::Prefab => "prefab",
            UsageKind::Script => "script",
            UsageKind::Material => "material",
            UsageKind::Other => "file",
        }
    }
}

/// One reference to an asset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AssetUsage {
    /// The referencing file.
    pub file: String,
    /// Kind of the referencing file.
    pub kind: UsageKind,
    /// 1-based line of the reference.
    pub line: usize,
    /// 1-based column (characters) of the referenced path.
    pub col: usize,
    /// The referenced path as written (the asset itself or, for a folder,
    /// the file inside it).
    pub target: String,
    /// The line's text, trimmed (cut when very long).
    pub text: String,
    /// `true` for the open scene's in-memory state (it may differ from the
    /// file until saved).
    pub unsaved: bool,
}

/// Files whose text can hold asset references.
fn is_reference_file(path: &str) -> bool {
    [".ron", ".spk", ".json", ".toml"]
        .iter()
        .any(|e| path.ends_with(e))
}

/// `path` as it appears inside a quoted string of a file the engine wrote:
/// RON puts a backslash before backslashes, `"` and `'`
/// (`audio/bob\'s.wav`).
/// Searches and renames look for this form as well as the plain one.
pub fn escape_quoted(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if matches!(c, '\\' | '"' | '\'') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The text of a quoted string starting right after its opening quote, with
/// backslash escapes resolved (`\'` → `'`, `\\` → `\`; other escapes keep
/// the escaped character, which is all paths need). `None` when the string
/// does not close on the same line.
fn quoted_string(rest: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\n' => return None,
            '\\' => match chars.next()? {
                '\n' => return None,
                e => out.push(e),
            },
            c => out.push(c),
        }
    }
    None
}

/// Quoted references to `asset` (a file, or a folder when `folder`) in
/// `text`: (byte offset of the path, the referenced path), by offset. Both
/// the plain and the escaped spelling ([`escape_quoted`]) are found.
pub fn find_references(text: &str, asset: &str, folder: bool) -> Vec<(usize, String)> {
    let mut found = std::collections::BTreeMap::new();
    let escaped = escape_quoted(asset);
    let spellings: &[&str] = if escaped == asset {
        &[asset]
    } else {
        &[asset, &escaped]
    };
    for spelling in spellings {
        let needle = if folder {
            format!("\"{spelling}/")
        } else {
            format!("\"{spelling}")
        };
        let mut from = 0;
        while let Some(i) = text[from..].find(&needle) {
            let start = from + i + 1;
            from = start;
            let Some(quoted) = quoted_string(&text[start..]) else {
                continue;
            };
            // `"models/a.glb#mesh"` names a part of the asset.
            let path = quoted.split('#').next().unwrap_or(&quoted);
            let hit = if folder {
                path.len() > asset.len() + 1
            } else {
                path == asset
            };
            if hit {
                found.insert(start, path.to_string());
            }
        }
    }
    found.into_iter().collect()
}

impl EditorCore {
    /// Every reference to the asset (or folder) at `path` in the project's
    /// scenes, prefabs, scripts, materials and other text files, ordered by
    /// file and position. The file itself is not listed.
    pub fn asset_usages(&mut self, path: &str) -> EditorResult<Vec<AssetUsage>> {
        let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
        if path.is_empty() {
            return Err(invalid("asset path is empty"));
        }
        let folder = self.project_dir.join(&path).is_dir();
        // The open scene as it is now (only when the scene, not a prefab,
        // is being edited: in prefab mode the scene is untouched).
        let open_scene = if self.prefab_mode().is_none() {
            self.scene_document().to_ron().ok()
        } else {
            None
        };
        let mut files: Vec<String> = self
            .assets
            .list()
            .into_iter()
            .filter(|f| is_reference_file(f) && !f.split('/').any(|s| s.starts_with('.')))
            .collect();
        if open_scene.is_some() && !files.contains(&self.scene_path) {
            files.push(self.scene_path.clone());
        }
        files.sort();
        let mut out = Vec::new();
        for file in files {
            if file == path || (folder && file.starts_with(&format!("{path}/"))) {
                continue;
            }
            let in_memory = file == self.scene_path && open_scene.is_some();
            let disk;
            let text = if in_memory {
                open_scene.as_deref().unwrap_or_default()
            } else {
                // Skip huge files before reading them.
                if self
                    .assets
                    .size(&file)
                    .is_some_and(|s| s > MAX_SEARCHED_FILE as u64)
                {
                    continue;
                }
                match self.assets.read_string(&file) {
                    Ok(t) if t.len() <= MAX_SEARCHED_FILE => disk = t,
                    _ => continue,
                }
                disk.as_str()
            };
            let unsaved = in_memory && self.dirty;
            let mut lines = super::search::LineTracker::new(text);
            for (at, target) in find_references(text, &path, folder) {
                if out.len() >= MAX_USAGES {
                    return Ok(out);
                }
                let (line, col) = lines.line_col(at);
                let line_start = text[..at].rfind('\n').map_or(0, |p| p + 1);
                let line_end = text[at..].find('\n').map_or(text.len(), |p| at + p);
                let excerpt: String = text[line_start..line_end]
                    .trim()
                    .chars()
                    .take(200)
                    .collect();
                out.push(AssetUsage {
                    file: file.clone(),
                    kind: UsageKind::of(&file),
                    line,
                    col,
                    target,
                    text: excerpt,
                    unsaved,
                });
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{AudioSource, Transform};

    #[test]
    fn references_are_quote_delimited() {
        let t = r#"a: "sfx/hit.wav", b: "sfx/hit.wav.bak", c: "old/sfx/hit.wav", d: "sfx/hit.wavy"
m: "models/crate.glb#Mesh0", e: "sfx/hit.wav"#;
        let r = find_references(t, "sfx/hit.wav", false);
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!(&t[r[0].0..r[0].0 + 11], "sfx/hit.wav");
        let m = find_references(t, "models/crate.glb", false);
        assert_eq!(m.len(), 1);
        let f = find_references(t, "sfx", true);
        let targets: Vec<&str> = f.iter().map(|(_, p)| p.as_str()).collect();
        assert_eq!(
            targets,
            vec!["sfx/hit.wav", "sfx/hit.wav.bak", "sfx/hit.wavy"]
        );
        assert!(find_references("\"sfx/", "sfx", true).is_empty());
    }

    #[test]
    fn usages_cover_scenes_prefabs_scripts_and_the_unsaved_scene() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let p = dir.path();
        std::fs::create_dir_all(p.join("audio")).unwrap();
        std::fs::create_dir_all(p.join("scripts")).unwrap();
        std::fs::create_dir_all(p.join("prefabs")).unwrap();
        std::fs::write(p.join("audio/hit.wav"), b"RIFF").unwrap();
        std::fs::write(
            p.join("scripts/boom.spk"),
            "fn on_start() {\n    audio.play(\"audio/hit.wav\")\n}\n",
        )
        .unwrap();
        std::fs::write(p.join("scripts/other.spk"), "// audio/hit.wav unquoted\n").unwrap();
        std::fs::write(
            p.join("prefabs/bomb.prefab.ron"),
            "(entities: [(audio_source: Some((path: \"audio/hit.wav\")))])\n",
        )
        .unwrap();
        // The open scene references it only in memory (unsaved).
        let id = core.create_entity("Speaker", None, None).unwrap();
        core.edit("sound", |w, _| {
            w.insert(id, Transform::default()).unwrap();
            w.insert(
                id,
                AudioSource {
                    path: "audio/hit.wav".into(),
                    ..AudioSource::default()
                },
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        let u = core.asset_usages("audio/hit.wav").unwrap();
        let files: Vec<(&str, UsageKind, bool)> = u
            .iter()
            .map(|u| (u.file.as_str(), u.kind, u.unsaved))
            .collect();
        assert!(files.contains(&("prefabs/bomb.prefab.ron", UsageKind::Prefab, false)));
        assert!(files.contains(&("scripts/boom.spk", UsageKind::Script, false)));
        assert!(
            files
                .iter()
                .any(|(f, k, unsaved)| *f == core.scene_path && *k == UsageKind::Scene && *unsaved),
            "{files:?}"
        );
        assert!(!files.iter().any(|(f, _, _)| *f == "scripts/other.spk"));
        let script = u.iter().find(|u| u.file == "scripts/boom.spk").unwrap();
        assert_eq!((script.line, script.col), (2, 17));
        assert_eq!(script.text, "audio.play(\"audio/hit.wav\")");

        // Folders: everything inside counts, the folder's own files do not.
        let f = core.asset_usages("audio").unwrap();
        assert_eq!(f.len(), u.len());
        // Unused assets have no usages.
        assert!(core.asset_usages("scripts/other.spk").unwrap().is_empty());
        assert!(core.asset_usages("../escape").is_err());
        assert!(core.asset_usages("").is_err());
    }

    #[test]
    fn escaped_paths_are_found() {
        assert_eq!(escape_quoted("audio/bob's.wav"), "audio/bob\\'s.wav");
        assert_eq!(escape_quoted("a\\b\"c"), "a\\\\b\\\"c");
        let t = "a: \"audio/bob\\'s.wav\", b: \"audio/bob's.wav\", c: \"audio/bob\\'s.wavy\"";
        let r = find_references(t, "audio/bob's.wav", false);
        let paths: Vec<&str> = r.iter().map(|(_, p)| p.as_str()).collect();
        assert_eq!(paths, vec!["audio/bob's.wav", "audio/bob's.wav"], "{r:?}");
        let f = find_references(t, "audio", true);
        assert_eq!(f.len(), 3);
        let b = find_references("x: \"dir\\\\a.wav\"", "dir\\a.wav", false);
        assert_eq!(b.len(), 1, "backslashes are escaped too");
        // An escaped quote does not end the string early.
        assert!(find_references("\"a.wav\\\"x\"", "a.wav", false).is_empty());
    }

    #[test]
    fn paths_with_quotes_are_found_in_saved_ron_and_renamed() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        std::fs::create_dir_all(dir.path().join("audio")).unwrap();
        std::fs::write(dir.path().join("audio/bob's.wav"), b"RIFF").unwrap();
        let id = core.create_entity("Speaker", None, None).unwrap();
        core.edit("sound", |w, _| {
            w.insert(
                id,
                AudioSource {
                    path: "audio/bob's.wav".into(),
                    ..AudioSource::default()
                },
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        core.create_prefab(id, "prefabs/speaker.prefab.ron")
            .unwrap();
        let saved = std::fs::read_to_string(dir.path().join("prefabs/speaker.prefab.ron")).unwrap();
        let u = core.asset_usages("audio/bob's.wav").unwrap();
        assert!(
            u.iter().any(|u| u.file == "prefabs/speaker.prefab.ron"),
            "{u:?}\n{saved}"
        );
        // Renaming rewrites the escaped spelling too.
        core.rename_asset("audio/bob's.wav", "audio/bobs.wav")
            .unwrap();
        let after = std::fs::read_to_string(dir.path().join("prefabs/speaker.prefab.ron")).unwrap();
        assert!(after.contains("\"audio/bobs.wav\""), "{after}");
        assert!(
            !after.contains("bob\\'s") && !after.contains("bob's"),
            "{after}"
        );
    }
}
