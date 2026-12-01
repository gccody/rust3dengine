//! Crash-safe file writes.
//!
//! A plain `fs::write` truncates the destination first and then streams the
//! new bytes into it, so a crash, power loss or full disk in between leaves a
//! truncated scene, manifest, bundle or save game behind — the previous good
//! version is already gone. Every engine-owned file write therefore goes
//! through [`atomic_write`]: the bytes are written to a hidden temporary file
//! *in the same directory*, flushed to stable storage (`fsync`), and only
//! then renamed over the destination. A rename within one directory is atomic
//! on every supported platform, so readers (and the next run after a crash)
//! observe either the complete old file or the complete new one, never a mix.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Prefix of the hidden temporary files created next to the destination.
/// Asset listings skip hidden files, so a temporary orphaned by a crash never
/// shows up as a project asset.
pub const TEMP_PREFIX: &str = ".ember-tmp-";

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_path(dir: &Path, file_name: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(
        "{TEMP_PREFIX}{}-{n}-{file_name}",
        std::process::id()
    ))
}

/// Returns `true` if `name` is a temporary file created by [`atomic_write`]
/// (left behind only if the process died mid-write).
pub fn is_temp_file_name(name: &str) -> bool {
    name.starts_with(TEMP_PREFIX)
}

/// Atomically replaces `path` with `bytes` (see the module docs). The parent
/// directory must exist. Existing permissions of `path` are preserved.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_with(path, |file| file.write_all(bytes))
}

/// Like [`atomic_write`], but the content is produced by `write`, which
/// receives the temporary file. If `write` fails, the temporary file is
/// removed, the error is returned and `path` is left untouched.
pub fn atomic_write_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let file_name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a file path", path.display()),
        )
    })?;
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let tmp = temp_path(&dir, file_name);
    let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    if let Ok(meta) = fs::metadata(path) {
        // Best effort: a replaced file keeps its mode (e.g. an executable
        // bit or restricted save permissions).
        let _ = file.set_permissions(meta.permissions());
    }
    let written = write(&mut file).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    sync_dir(&dir);
    Ok(())
}

/// Flushes a directory entry change (the rename) to disk where the platform
/// supports it. Failure only weakens durability, not atomicity, so it is
/// ignored.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Removes temporary files orphaned in `dir` by a crash during
/// [`atomic_write`]. Returns how many were removed.
pub fn remove_stale_temp_files(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_str().is_some_and(is_temp_file_name)
            && entry.file_type().is_ok_and(|t| t.is_file())
            && fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_files(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|n| is_temp_file_name(n))
            .collect()
    }

    #[test]
    fn writes_and_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        atomic_write(&p, b"one").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"one");
        atomic_write(&p, b"two, longer").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two, longer");
        atomic_write(&p, b"").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"");
        assert!(temp_files(dir.path()).is_empty());
    }

    #[test]
    fn failed_write_keeps_previous_content() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("save.dat");
        atomic_write(&p, b"previous good data").unwrap();
        // Simulates a crash halfway through producing the new content.
        let err = atomic_write_with(&p, |f| {
            f.write_all(b"half of the new")?;
            Err(io::Error::other("simulated crash"))
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "simulated crash");
        assert_eq!(fs::read(&p).unwrap(), b"previous good data");
        assert!(temp_files(dir.path()).is_empty(), "temporary removed");
    }

    #[test]
    fn orphaned_temporaries_are_cleaned() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x");
        atomic_write(&p, b"ok").unwrap();
        // A process killed mid-write leaves its temporary behind.
        fs::write(dir.path().join(format!("{TEMP_PREFIX}1-0-x")), b"partial").unwrap();
        assert_eq!(remove_stale_temp_files(dir.path()), 1);
        assert_eq!(fs::read(&p).unwrap(), b"ok");
        assert_eq!(remove_stale_temp_files(&dir.path().join("missing")), 0);
    }

    #[test]
    fn rejects_non_file_paths_and_missing_dirs() {
        let dir = tempfile::tempdir().unwrap();
        assert!(atomic_write(Path::new("/"), b"x").is_err());
        assert!(atomic_write(&dir.path().join("no/such/dir/f"), b"x").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn preserves_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("tool");
        fs::write(&p, b"#!").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        atomic_write(&p, b"#!/bin/sh").unwrap();
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
}
