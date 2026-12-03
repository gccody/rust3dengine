//! Log files for shipped games.
//!
//! Exported games usually run without a visible console, so the player
//! mirrors everything it logs to stderr into a file in the game's per-user
//! `logs` directory ([`ember_core::userdata::logs_dir`]). Each run gets a
//! fresh `player.log`; the previous runs are rotated to `player.1.log`,
//! `player.2.log`, ... and only the last few are kept ([`rotate`]), so the
//! directory never grows without bound while a bug report can still include
//! the run that went wrong.
//!
//! A single run is bounded too: a script that logs an error every frame
//! for a week-long session would otherwise fill the player's disk. After
//! [`MAX_LOG_BYTES`] only errors are still written (the lines that explain
//! a crash usually come last), up to a reserve of [`ERROR_RESERVE_BYTES`];
//! a marker line records where output was dropped.

use std::fs::{File, OpenOptions};
use std::io::{self, LineWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::crash::{format_utc, unix_now};

/// Runs whose logs are kept (the current one included).
pub const DEFAULT_KEEP_RUNS: usize = 5;
/// Bytes of a run's log after which only errors are written.
pub const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;
/// Bytes of errors still written after [`MAX_LOG_BYTES`].
pub const ERROR_RESERVE_BYTES: u64 = 1024 * 1024;

/// A size-capped log file (see the module docs).
struct LogSink {
    writer: LineWriter<File>,
    written: u64,
    limit: u64,
    /// 0: everything written; 1: errors only; 2: nothing.
    stage: u8,
}

impl LogSink {
    fn new(file: File, limit: u64) -> Self {
        // Appending to an existing file counts what is already there.
        let written = file.metadata().map_or(0, |m| m.len());
        Self {
            writer: LineWriter::new(file),
            written,
            limit,
            stage: 0,
        }
    }

    fn marker(&mut self, text: &str) {
        let line = format!("{} ----- {text}\n", format_utc(unix_now()));
        if self.writer.write_all(line.as_bytes()).is_ok() {
            self.written += line.len() as u64;
        }
    }

    /// Writes one line unless the size cap says otherwise. Write errors
    /// (disk full) are ignored: logging must never take the game down.
    fn write_line(&mut self, level: log::Level, line: &str) {
        let len = line.len() as u64 + 1;
        if self.stage == 0 && self.written + len > self.limit {
            self.stage = 1;
            self.marker(&format!(
                "log size limit of {} MiB reached: only errors are written from here on",
                self.limit / (1024 * 1024)
            ));
        }
        if self.stage == 1 {
            if level != log::Level::Error {
                return;
            }
            if self.written + len > self.limit + ERROR_RESERVE_BYTES {
                self.stage = 2;
                self.marker("log size limit reached: further output dropped");
                return;
            }
        }
        if self.stage == 2 {
            return;
        }
        if writeln!(self.writer, "{line}").is_ok() {
            self.written += len;
        }
    }
}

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
    file: Mutex<LogSink>,
}

impl std::fmt::Debug for TeeLogger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TeeLogger").finish_non_exhaustive()
    }
}

impl TeeLogger {
    /// Wraps `inner`, appending to the file at `path` (created if missing)
    /// with the default size cap ([`MAX_LOG_BYTES`]).
    pub fn new(inner: env_logger::Logger, path: &Path) -> io::Result<Self> {
        Self::with_limit(inner, path, MAX_LOG_BYTES)
    }

    /// Like [`TeeLogger::new`] with a custom size cap in bytes.
    pub fn with_limit(inner: env_logger::Logger, path: &Path, limit: u64) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            inner,
            file: Mutex::new(LogSink::new(file, limit)),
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
        // file handle is still usable.
        let mut file = self.file.lock().unwrap_or_else(|p| p.into_inner());
        file.write_line(record.level(), &format_line(unix_now(), record));
    }

    fn flush(&self) {
        self.inner.flush();
        let mut file = self.file.lock().unwrap_or_else(|p| p.into_inner());
        let _ = file.writer.flush();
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
                file: Mutex::new(LogSink::new(file, MAX_LOG_BYTES)),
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
    fn a_runaway_log_is_capped_but_keeps_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.log");
        let inner = env_logger::Builder::new()
            .filter_level(log::LevelFilter::Info)
            .is_test(true)
            .build();
        let tee = TeeLogger::with_limit(inner, &path, 4096).unwrap();
        let record = |level, text: &str| {
            tee.log(
                &log::Record::builder()
                    .level(level)
                    .target("game")
                    .args(format_args!("{text}"))
                    .build(),
            );
        };
        for i in 0..1000 {
            record(log::Level::Warn, &format!("spam {i}"));
        }
        record(log::Level::Error, "the crash");
        tee.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.len() < 4096 + 512, "{} bytes", text.len());
        assert!(text.contains("spam 0"));
        assert!(!text.contains("spam 999"));
        assert!(text.contains("log size limit"));
        assert!(text.contains("the crash"), "errors still get through");
        // Past the error reserve nothing more is written.
        let before = std::fs::metadata(&path).unwrap().len();
        for _ in 0..30_000 {
            record(log::Level::Error, "error loop");
        }
        tee.flush();
        let after = std::fs::metadata(&path).unwrap().len();
        assert!(after > before);
        assert!(after < 4096 + ERROR_RESERVE_BYTES + 512, "{after}");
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
