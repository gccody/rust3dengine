//! Virtual asset paths and asset sources.
//!
//! All assets are addressed by *project-relative* paths using forward slashes
//! (`"models/crate.glb"`). Paths are normalized and validated so that no
//! asset reference can escape the project directory. The same paths work
//! against the project folder during development ([`FsAssetSource`]) and
//! against a packed bundle in exported games ([`crate::pak::PakAssetSource`]).

use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// Errors produced while resolving or reading assets.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AssetError {
    /// The path is empty, absolute, or escapes the project root.
    #[error("invalid asset path `{0}`")]
    InvalidPath(String),
    /// The asset does not exist.
    #[error("asset `{0}` not found")]
    NotFound(String),
    /// An I/O error occurred.
    #[error("i/o error reading `{path}`: {message}")]
    Io {
        /// Asset path.
        path: String,
        /// OS error description.
        message: String,
    },
    /// The packed bundle is damaged.
    #[error("corrupt asset bundle: {0}")]
    Corrupt(String),
}

/// Normalizes an asset path: converts `\` to `/`, removes `.` segments and
/// duplicate slashes, and rejects empty, absolute or parent-escaping paths.
pub fn normalize_path(path: &str) -> Result<String, AssetError> {
    let invalid = || AssetError::InvalidPath(path.to_string());
    let unified = path.replace('\\', "/");
    if unified.starts_with('/') || unified.contains(':') || unified.contains('\0') {
        return Err(invalid());
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in unified.split('/') {
        match seg {
            "" | "." => {}
            ".." => return Err(invalid()),
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        return Err(invalid());
    }
    Ok(parts.join("/"))
}

/// Lowercase file extension of an asset path (without the dot).
pub fn extension(path: &str) -> Option<String> {
    let file = path.rsplit('/').next()?;
    let (stem, ext) = file.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

/// Resolves `relative` against the directory of `base` (both asset paths),
/// as used for glTF external buffers and images.
pub fn resolve_relative(base: &str, relative: &str) -> Result<String, AssetError> {
    let dir = base.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let joined = if dir.is_empty() {
        relative.to_string()
    } else {
        format!("{dir}/{relative}")
    };
    // Allow `..` inside the project as long as the result stays inside.
    let mut parts: Vec<&str> = Vec::new();
    for seg in joined.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(AssetError::InvalidPath(joined.clone()));
                }
            }
            s => parts.push(s),
        }
    }
    normalize_path(&parts.join("/"))
}

/// A read-only store of assets addressed by project-relative paths.
pub trait AssetSource: Send + Sync + fmt::Debug {
    /// Reads the whole asset.
    fn read(&self, path: &str) -> Result<Vec<u8>, AssetError>;

    /// Returns `true` if the asset exists.
    fn exists(&self, path: &str) -> bool;

    /// Every asset path in the source, sorted.
    fn list(&self) -> Vec<String>;

    /// Last modification time, if the source tracks it (used for hot reload).
    fn modified(&self, _path: &str) -> Option<SystemTime> {
        None
    }

    /// The asset's location on the local filesystem, if the source is backed
    /// by plain files. Long sounds are streamed straight from this file, so
    /// a source that returns a path lets the audio system play music with
    /// bounded memory instead of holding the whole encoded file. Packed
    /// bundles return `None` (callers fall back to [`AssetSource::read`]).
    fn file_path(&self, _path: &str) -> Option<PathBuf> {
        None
    }

    /// The asset's size in bytes, if known without reading it (lets callers
    /// refuse oversized files up front). By default: the size of the local
    /// file behind [`AssetSource::file_path`].
    fn size(&self, path: &str) -> Option<u64> {
        self.file_path(path)
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
    }

    /// Reads at most the first `max` bytes of an asset (file headers: image dimensions,
    /// format checks) without loading the rest when the source can avoid it. By default
    /// the whole asset is read and truncated.
    fn read_prefix(&self, path: &str, max: usize) -> Result<Vec<u8>, AssetError> {
        let mut bytes = self.read(path)?;
        bytes.truncate(max);
        Ok(bytes)
    }

    /// A local directory where derived data (processed model geometry, see
    /// `ember_runtime::asset_import`) may be stored between runs, or `None` when the
    /// source cannot keep any (packed bundles of exported games). It is hidden tool
    /// state: never listed as an asset, never exported.
    fn cache_dir(&self) -> Option<PathBuf> {
        None
    }

    /// Reads an asset as UTF-8 text.
    fn read_string(&self, path: &str) -> Result<String, AssetError> {
        let bytes = self.read(path)?;
        String::from_utf8(bytes).map_err(|_| AssetError::Io {
            path: path.to_string(),
            message: "file is not valid UTF-8".into(),
        })
    }
}

/// Assets read directly from a project directory.
#[derive(Debug, Clone)]
pub struct FsAssetSource {
    root: PathBuf,
}

impl FsAssetSource {
    /// A source rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The filesystem path of an asset (after validation).
    pub fn full_path(&self, path: &str) -> Result<PathBuf, AssetError> {
        let normalized = normalize_path(path)?;
        Ok(self.root.join(normalized))
    }

    /// Converts a filesystem path under the root back into an asset path.
    pub fn asset_path_of(&self, file: &Path) -> Option<String> {
        let rel = file.strip_prefix(&self.root).ok()?;
        let mut parts = Vec::new();
        for c in rel.components() {
            match c {
                Component::Normal(s) => parts.push(s.to_str()?.to_string()),
                _ => return None,
            }
        }
        normalize_path(&parts.join("/")).ok()
    }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            // Skip hidden directories (e.g. .git) and build output.
            let hidden = p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with('.') || n == "target");
            if !hidden {
                walk(&p, out);
            }
        } else if ft.is_file() {
            // Temporaries of an in-flight (or crashed) atomic write are not
            // assets.
            let temp = p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(crate::fsutil::is_temp_file_name);
            if !temp {
                out.push(p);
            }
        }
    }
}

impl AssetSource for FsAssetSource {
    fn read(&self, path: &str) -> Result<Vec<u8>, AssetError> {
        let full = self.full_path(path)?;
        std::fs::read(&full).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AssetError::NotFound(path.to_string())
            } else {
                AssetError::Io {
                    path: path.to_string(),
                    message: e.to_string(),
                }
            }
        })
    }

    fn exists(&self, path: &str) -> bool {
        self.full_path(path).is_ok_and(|p| p.is_file())
    }

    fn list(&self) -> Vec<String> {
        let mut files = Vec::new();
        walk(&self.root, &mut files);
        let mut out: Vec<String> = files.iter().filter_map(|f| self.asset_path_of(f)).collect();
        out.sort();
        out
    }

    fn modified(&self, path: &str) -> Option<SystemTime> {
        let full = self.full_path(path).ok()?;
        std::fs::metadata(full).ok()?.modified().ok()
    }

    fn file_path(&self, path: &str) -> Option<PathBuf> {
        self.full_path(path).ok().filter(|p| p.is_file())
    }

    fn read_prefix(&self, path: &str, max: usize) -> Result<Vec<u8>, AssetError> {
        use std::io::Read as _;
        let full = self.full_path(path)?;
        let io = |e: std::io::Error| AssetError::Io {
            path: path.to_string(),
            message: e.to_string(),
        };
        let file = std::fs::File::open(&full).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AssetError::NotFound(path.to_string())
            } else {
                io(e)
            }
        })?;
        let mut bytes = Vec::new();
        file.take(max as u64).read_to_end(&mut bytes).map_err(io)?;
        Ok(bytes)
    }

    fn cache_dir(&self) -> Option<PathBuf> {
        Some(self.root.join(".ember").join("cache"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_accepts_and_cleans() {
        assert_eq!(normalize_path("models/a.glb").unwrap(), "models/a.glb");
        assert_eq!(normalize_path("./models//a.glb").unwrap(), "models/a.glb");
        assert_eq!(
            normalize_path("models\\sub\\a.glb").unwrap(),
            "models/sub/a.glb"
        );
        assert_eq!(normalize_path("a/./b").unwrap(), "a/b");
    }

    #[test]
    fn normalize_rejects_escapes() {
        for bad in [
            "",
            "/",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a/..",
            "C:/x",
            "c:\\x",
            ".",
            "a\0b",
        ] {
            assert!(normalize_path(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn extensions() {
        assert_eq!(extension("a/b.GLB").as_deref(), Some("glb"));
        assert_eq!(extension("scene.scene.ron").as_deref(), Some("ron"));
        assert_eq!(extension("noext"), None);
        assert_eq!(extension(".hidden"), None);
        assert_eq!(extension("dir.d/file"), None);
    }

    #[test]
    fn relative_resolution() {
        assert_eq!(
            resolve_relative("models/a.gltf", "a.bin").unwrap(),
            "models/a.bin"
        );
        assert_eq!(
            resolve_relative("models/a.gltf", "../textures/t.png").unwrap(),
            "textures/t.png"
        );
        assert_eq!(resolve_relative("a.gltf", "b.bin").unwrap(), "b.bin");
        assert!(resolve_relative("models/a.gltf", "../../x").is_err());
    }

    #[test]
    fn fs_source_reads_lists_and_validates() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join("scripts/a.spk"), "fn on_start() {}").unwrap();
        std::fs::write(dir.path().join("readme.txt"), "hi").unwrap();
        std::fs::write(dir.path().join(".git/HEAD"), "x").unwrap();
        let src = FsAssetSource::new(dir.path());
        assert_eq!(src.list(), vec!["readme.txt", "scripts/a.spk"]);
        assert_eq!(
            src.read_string("scripts/a.spk").unwrap(),
            "fn on_start() {}"
        );
        assert!(src.exists("readme.txt"));
        assert!(!src.exists("missing.txt"));
        assert!(!src.exists("scripts"));
        assert_eq!(
            src.read("missing.txt"),
            Err(AssetError::NotFound("missing.txt".into()))
        );
        assert!(matches!(
            src.read("../secret"),
            Err(AssetError::InvalidPath(_))
        ));
        assert!(src.modified("readme.txt").is_some());
        assert_eq!(
            src.file_path("readme.txt"),
            Some(dir.path().join("readme.txt"))
        );
        assert_eq!(src.file_path("missing.txt"), None);
        assert_eq!(src.file_path("scripts"), None, "directories are not files");
        assert_eq!(src.file_path("../secret"), None, "escapes are rejected");
        assert_eq!(
            src.asset_path_of(&dir.path().join("scripts/a.spk"))
                .as_deref(),
            Some("scripts/a.spk")
        );
    }

    #[test]
    fn prefixes_and_cache_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("big.bin"), vec![7u8; 10_000]).unwrap();
        let src = FsAssetSource::new(dir.path());
        assert_eq!(src.read_prefix("big.bin", 16).unwrap(), vec![7u8; 16]);
        assert_eq!(src.read_prefix("big.bin", 1 << 20).unwrap().len(), 10_000);
        assert!(matches!(
            src.read_prefix("missing.bin", 4),
            Err(AssetError::NotFound(_))
        ));
        assert!(src.read_prefix("../x", 4).is_err());
        let cache = src.cache_dir().unwrap();
        assert_eq!(cache, dir.path().join(".ember/cache"));
        // Hidden tool state is never an asset.
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("entry.geom"), b"x").unwrap();
        assert_eq!(src.list(), vec!["big.bin".to_string()]);
    }

    #[test]
    fn read_string_rejects_binary() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("bin.dat"), [0xff, 0xfe, 0x00]).unwrap();
        let src = FsAssetSource::new(dir.path());
        assert!(matches!(
            src.read_string("bin.dat"),
            Err(AssetError::Io { .. })
        ));
    }
}
