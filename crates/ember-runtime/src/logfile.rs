//! Log files for shipped games.
//!
//! Exported games usually run without a visible console, so the player
//! mirrors everything it logs to stderr into a file in the game's per-user
//! `logs` directory ([`ember_core::userdata::logs_dir`]). Each run gets a
//! fresh `player.log`; the previous runs are rotated to `player.1.log`,
//! `player.2.log`, ... and only the last few are kept ([`rotate`]), so the
//! directory never grows without bound while a bug report can still include
//! the run that went wrong.

use std::fs::{File, OpenOptions};
use std::io::{self, LineWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::crash::{format_utc, unix_now};

/// Runs whose logs are kept (the current one included).
pub const DEFAULT_KEEP_RUNS: usize = 5;

fn numbered(dir: &Path, base: &str, n: usize) -> PathBuf {
    if n == 0 {
        dir.join(format!("{base}.log"))
    } else {
        dir.join(format!("{base}.{n}.log"))
    }
}

/// Rotates `<dir>/<base>.log` → `<base>.1.log` → ... keeping at most `keep`
/// files (the oldest is deleted), and returns the path for this run's log
/// (`<base>.log`, now free). Creates `dir` if needed.
pub fn rotate(dir: &Path, base: &str, keep: usize) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let keep = keep.max(1);
    // Delete the oldest kept slot and anything beyond it (which also cleans
    // up after `keep` was lowered between runs).
    for n in (keep - 1)..(keep + 64) {
        let p = numbered(dir, base, n);
        if p.exists() {
            std::fs::remove_file(&p)?;
        }
    }
    for i in (0..keep - 1).rev() {
        let from = numbered(dir, base, i);
        if from.exists() {
            std::fs::rename(&from, numbered(dir, base, i + 1))?;
        }
    }
    Ok(numbered(dir, base, 0))
}

/// A logger that writes every record it accepts both to `inner` (stderr,
/// with `env_logger`'s filtering and formatting) and to a file.
pub struct TeeLogger {
    inner: env_logger::Logger,
    file: Mutex<LineWriter<File>>,
}

impl std::fmt::Debug for TeeLogger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TeeLogger").finish_non_exhaustive()
    }
}

impl TeeLogger {
    /// Wraps `inner`, appending to the file at `path` (created if missing).
    pub fn new(inner: env_logger::Logger, path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            inner,
            file: Mutex::new(LineWriter::new(file)),
        })
    }

    /// The most verbose level `inner` lets through.
    pub fn filter(&self) -> log::LevelFilter {
        self.inner.filter()
    }
}

/// Formats one record as a log-file line.
pub fn format_line(unix_secs: u64, record: &log::Record<'_>) -> String {
    format!(
        "{} {:<5} {}: {}",
        format_utc(unix_secs),
        record.level(),
        record.target(),
        record.args()
    )
}

impl log::Log for TeeLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        self.inner.enabled(metadata)
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.inner.matches(record) {
            return;
        }
        self.inner.log(record);
        // A poisoned lock only means another thread panicked mid-write; the
        // file handle is still usable. Write errors (disk full) must never
        // take the game down, so they are ignored.
        let mut file = self.file.lock().unwrap_or_else(|p| p.into_inner());
        let _ = writeln!(file, "{}", format_line(unix_now(), record));
    }

    fn flush(&self) {
        self.inner.flush();
        let mut file = self.file.lock().unwrap_or_else(|p| p.into_inner());
        let _ = file.flush();
    }
}

/// Installs the global logger: stderr via `env_logger` (`RUST_LOG`
/// overrides `default_filter`) and, when `log_dir` is given and usable, a
/// rotated log file in it. Returns the log file's path, or the reason no
/// file is written (the game still logs to stderr).
pub fn init(
    default_filter: &str,
    log_dir: Option<&Path>,
    keep_runs: usize,
) -> Result<PathBuf, String> {
    let build = || {
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(default_filter))
            .build()
    };
    let file = match log_dir {
        None => Err("no per-user data directory".to_string()),
        Some(dir) => rotate(dir, "player", keep_runs)
            .map_err(|e| format!("{}: {e}", dir.display()))
            .and_then(|path| {
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .map(|f| (path.clone(), f))
                    .map_err(|e| format!("{}: {e}", path.display()))
            }),
    };
    match file {
        Ok((path, file)) => {
            let tee = TeeLogger {
                inner: build(),
                file: Mutex::new(LineWriter::new(file)),
            };
            log::set_max_level(tee.filter());
            log::set_boxed_logger(Box::new(tee)).map_err(|e| e.to_string())?;
            Ok(path)
        }
        Err(reason) => {
            let inner = build();
            log::set_max_level(inner.filter());
            log::set_boxed_logger(Box::new(inner)).map_err(|e| e.to_string())?;
            Err(reason)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Log;

    #[test]
    fn rotation_keeps_the_last_runs() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        for run in 0..8 {
            let path = rotate(&logs, "player", 3).unwrap();
            assert_eq!(path, logs.join("player.log"));
            assert!(!path.exists(), "the current run starts fresh");
            std::fs::write(&path, format!("run {run}")).unwrap();
        }
        let read = |n: &str| std::fs::read_to_string(logs.join(n)).unwrap();
        assert_eq!(read("player.log"), "run 7");
        assert_eq!(read("player.1.log"), "run 6");
        assert_eq!(read("player.2.log"), "run 5");
        assert!(!logs.join("player.3.log").exists());
        // Lowering the limit cleans up surplus files.
        rotate(&logs, "player", 1).unwrap();
        assert!(!logs.join("player.1.log").exists());
        assert!(!logs.join("player.2.log").exists());
    }

    #[test]
    fn tee_logger_writes_filtered_records_to_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.log");
        let inner = env_logger::Builder::new()
            .filter_level(log::LevelFilter::Info)
            .is_test(true)
            .build();
        let tee = TeeLogger::new(inner, &path).unwrap();
        assert_eq!(tee.filter(), log::LevelFilter::Info);
        tee.log(
            &log::Record::builder()
                .level(log::Level::Warn)
                .target("game")
                .args(format_args!("low health"))
                .build(),
        );
        tee.log(
            &log::Record::builder()
                .level(log::Level::Debug)
                .target("game")
                .args(format_args!("filtered out"))
                .build(),
        );
        tee.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("WARN  game: low health"), "{text}");
        assert!(!text.contains("filtered out"));
        assert!(text.contains(" UTC "));
    }

    #[test]
    fn line_format() {
        let line = format_line(
            0,
            &log::Record::builder()
                .level(log::Level::Error)
                .target("engine")
                .args(format_args!("boom"))
                .build(),
        );
        assert_eq!(line, "1970-01-01 00:00:00 UTC ERROR engine: boom");
    }
}
