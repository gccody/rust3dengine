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

/// Quoted references to `asset` (a file, or a folder when `folder`) in
/// `text`: (byte offset of the path, the referenced path).
pub fn find_references(text: &str, asset: &str, folder: bool) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let needle = if folder {
        format!("\"{asset}/")
    } else {
        format!("\"{asset}")
    };
    let mut from = 0;
    while let Some(i) = text[from..].find(&needle) {
        let start = from + i + 1;
        from = start;
        let rest = &text[start..];
        let Some(close) = rest.find(['"', '\n']) else {
            break;
        };
        if !rest[close..].starts_with('"') {
            continue;
        }
        let quoted = &rest[..close];
        // `"models/a.glb#mesh"` names a part of the asset.
        let path = quoted.split('#').next().unwrap_or(quoted);
        let hit = if folder {
            path.len() > asset.len() + 1
        } else {
            path == asset
        };
        if hit {
            out.push((start, path.to_string()));
        }
    }
    out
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
}
