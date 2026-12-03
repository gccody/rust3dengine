//! Crash reports for shipped games.
//!
//! A released game runs on machines the developer never sees, often
//! without a console (Windows release builds use the GUI subsystem), so a
//! panic that only prints to stderr is lost. [`install_panic_hook`] keeps
//! the default stderr output and additionally writes a self-contained
//! report — message, source location, thread, backtrace, game and engine
//! versions, platform — into the game's per-user `crashes` directory
//! ([`ember_core::userdata::crashes_dir`]), where a player can find it and
//! attach it to a bug report. Only the most recent [`MAX_CRASH_REPORTS`]
//! reports are kept.
//!
//! Reports are meant to be shared, so they must not leak who built the game
//! or who plays it: panic locations and backtraces embed absolute source
//! paths of the build machine (`/home/<developer>/...`, the engine checkout,
//! the cargo registry), and messages can contain the player's home
//! directory. Exported games reuse a prebuilt player binary, so compile-time
//! path remapping cannot be relied on; [`scrub_paths`] rewrites every
//! report instead: the engine checkout becomes `<ember>` and any user's home
//! directory becomes `~`.

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Crash reports kept per game (older ones are deleted).
pub const MAX_CRASH_REPORTS: usize = 20;
/// The engine version embedded in reports.
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Identifies the crashing build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashInfo {
    /// Game name.
    pub game: String,
    /// Game version (from the project manifest).
    pub game_version: String,
}

/// Everything known about one crash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashReport {
    /// Which build crashed.
    pub info: CrashInfo,
    /// The panic message.
    pub message: String,
    /// `file:line:column` of the panic, if known.
    pub location: Option<String>,
    /// Name of the panicking thread.
    pub thread: String,
    /// Captured backtrace (may say "disabled" or "unsupported").
    pub backtrace: String,
    /// Seconds since the Unix epoch.
    pub unix_time: u64,
}

/// Formats Unix seconds as `YYYY-MM-DD HH:MM:SS UTC` (no time-zone
/// database needed, so it works in a panicking process).
pub fn format_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60
    )
}

/// Seconds since the Unix epoch (0 if the clock is before 1970).
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Where this engine was built (the workspace root), for [`scrub_paths`].
fn build_root() -> &'static str {
    let manifest = env!("CARGO_MANIFEST_DIR");
    // `<root>/crates/ember-runtime`
    manifest
        .rsplit_once(['/', '\\'])
        .and_then(|(crates, _)| crates.rsplit_once(['/', '\\']))
        .map_or(manifest, |(root, _)| root)
}

/// Replaces each home-directory prefix (`marker`, such as `/home/`, plus
/// the user name after it) with `~`. `windows` markers match
/// case-insensitively and take a drive letter (`C:`) before them along;
/// Windows user names may contain spaces.
fn scrub_homes(text: &str, marker: &str, windows: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let found = if windows {
            rest.to_ascii_lowercase().find(&marker.to_ascii_lowercase())
        } else {
            rest.find(marker)
        };
        let Some(at) = found else {
            out.push_str(rest);
            return out;
        };
        let after = &rest[at + marker.len()..];
        let user_len = after
            .find(|c: char| {
                matches!(c, '/' | '\\' | '"' | '\'' | '\n') || (!windows && c.is_whitespace())
            })
            .unwrap_or(after.len());
        if user_len == 0 {
            out.push_str(&rest[..at + marker.len()]);
            rest = after;
            continue;
        }
        // A drive letter (`C:`) right before a Windows marker goes too.
        let mut start = at;
        if windows && at >= 2 && rest.as_bytes()[at - 1] == b':' && rest.is_char_boundary(at - 2) {
            start = at - 2;
        }
        out.push_str(&rest[..start]);
        out.push('~');
        rest = &after[user_len..];
    }
}

/// Removes build-machine and user paths from crash-report text (see the
/// module docs).
pub fn scrub_paths(text: &str) -> String {
    let mut text = text.to_string();
    let root = build_root();
    if root.len() > 1 {
        text = text.replace(root, "<ember>");
    }
    text = scrub_homes(&text, "/home/", false);
    text = scrub_homes(&text, "/Users/", false);
    scrub_homes(&text, "\\Users\\", true)
}

impl CrashReport {
    /// The report as text, with paths scrubbed ([`scrub_paths`]).
    pub fn render(&self) -> String {
        scrub_paths(&self.render_raw())
    }

    fn render_raw(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{} crashed", self.info.game);
        let _ = writeln!(out);
        let _ = writeln!(out, "Game version:   {}", self.info.game_version);
        let _ = writeln!(out, "Engine version: Ember {ENGINE_VERSION}");
        let _ = writeln!(
            out,
            "Platform:       {} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        let _ = writeln!(out, "Time:           {}", format_utc(self.unix_time));
        let _ = writeln!(out, "Thread:         {}", self.thread);
        let _ = writeln!(
            out,
            "Location:       {}",
            self.location.as_deref().unwrap_or("unknown")
        );
        let _ = writeln!(out);
        let _ = writeln!(out, "Message:");
        let _ = writeln!(out, "{}", self.message);
        let _ = writeln!(out);
        let _ = writeln!(out, "Backtrace:");
        let _ = writeln!(out, "{}", self.backtrace);
        out
    }
}

/// Writes `report` into `dir` (created if needed) as
/// `crash-<unix time>-<pid>.txt` and deletes all but the newest
/// [`MAX_CRASH_REPORTS`] reports. Returns the new file's path.
pub fn write_report(dir: &Path, report: &CrashReport) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!(
        "crash-{}-{}.txt",
        report.unix_time,
        std::process::id()
    ));
    ember_core::fsutil::atomic_write(&path, report.render().as_bytes())?;
    prune(dir, MAX_CRASH_REPORTS);
    Ok(path)
}

/// Deletes the oldest `crash-*.txt` files beyond `keep` (by name, which
/// sorts by time).
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut reports: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_string();
            let time = name
                .strip_prefix("crash-")?
                .strip_suffix(".txt")?
                .split('-')
                .next()?
                .parse::<u64>()
                .ok()?;
            Some((time, e.path()))
        })
        .collect();
    reports.sort();
    let excess = reports.len().saturating_sub(keep);
    for (_, path) in reports.into_iter().take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

/// Installs a panic hook that writes a crash report into `dir` and logs
/// where it went, then runs the previous hook (the default prints the
/// message to stderr). Writing the report never panics.
pub fn install_panic_hook(dir: PathBuf, info: CrashInfo) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let message = panic
            .payload_as_str()
            .unwrap_or("panic with a non-string payload")
            .to_string();
        let report = CrashReport {
            info: info.clone(),
            message,
            location: panic
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())),
            thread: std::thread::current()
                .name()
                .unwrap_or("<unnamed>")
                .to_string(),
            backtrace: std::backtrace::Backtrace::force_capture().to_string(),
            unix_time: unix_now(),
        };
        match write_report(&dir, &report) {
            Ok(path) => log::error!("crash report written to {}", path.display()),
            Err(e) => log::error!("could not write a crash report to {}: {e}", dir.display()),
        }
        previous(panic);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(t: u64) -> CrashReport {
        CrashReport {
            info: CrashInfo {
                game: "Test Game".into(),
                game_version: "1.2.3".into(),
            },
            message: "index out of bounds".into(),
            location: Some("src/main.rs:10:5".into()),
            thread: "main".into(),
            backtrace: "0: frame".into(),
            unix_time: t,
        }
    }

    #[test]
    fn utc_formatting() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_utc(951_782_400), "2000-02-29 00:00:00 UTC");
        assert_eq!(format_utc(1_798_761_599), "2026-12-31 23:59:59 UTC");
        assert_eq!(format_utc(4_102_444_800), "2100-01-01 00:00:00 UTC");
    }

    #[test]
    fn report_contents() {
        let text = report(0).render();
        for needle in [
            "Test Game crashed",
            "Game version:   1.2.3",
            &format!("Ember {ENGINE_VERSION}"),
            "src/main.rs:10:5",
            "index out of bounds",
            "0: frame",
            "1970-01-01",
            std::env::consts::OS,
        ] {
            assert!(text.contains(needle), "missing {needle:?} in\n{text}");
        }
        let mut r = report(0);
        r.location = None;
        assert!(r.render().contains("Location:       unknown"));
    }

    #[test]
    fn reports_do_not_leak_paths() {
        let mut r = report(0);
        r.location = Some(format!(
            "{}/crates/ember-core/src/save.rs:10:5",
            build_root()
        ));
        r.message = "cannot open /home/alice/.local/share/game/save.sav".into();
        r.backtrace = "0: gilrs at /Users/bob/.cargo/registry/src/x/gilrs/src/lib.rs:3\n\
                       1: main at C:\\Users\\Carol Smith\\proj\\main.rs:1\n\
                       2: core at /rustc/abc123/library/core/src/panic.rs:9"
            .into();
        let text = r.render();
        for leak in ["alice", "bob", "Carol", "Smith", build_root()] {
            assert!(!text.contains(leak), "{leak:?} leaked in\n{text}");
        }
        assert!(
            text.contains("<ember>/crates/ember-core/src/save.rs:10:5"),
            "{text}"
        );
        assert!(text.contains("~/.local/share/game/save.sav"), "{text}");
        assert!(text.contains("~/.cargo/registry/src/x/gilrs"), "{text}");
        assert!(text.contains("/rustc/abc123/library/core"), "{text}");
        // Text without paths is unchanged; a bare marker is left alone.
        assert_eq!(scrub_paths("no paths here /home/"), "no paths here /home/");
    }

    #[test]
    fn writes_and_prunes_reports() {
        let dir = tempfile::tempdir().unwrap();
        let crashes = dir.path().join("crashes");
        let first = write_report(&crashes, &report(1)).unwrap();
        assert!(
            std::fs::read_to_string(&first)
                .unwrap()
                .contains("Test Game")
        );
        for t in 2..(MAX_CRASH_REPORTS as u64 + 5) {
            write_report(&crashes, &report(t)).unwrap();
        }
        std::fs::write(crashes.join("notes.txt"), "keep me").unwrap();
        prune(&crashes, MAX_CRASH_REPORTS);
        let names: Vec<String> = std::fs::read_dir(&crashes)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names.iter().filter(|n| n.starts_with("crash-")).count(),
            MAX_CRASH_REPORTS
        );
        assert!(!first.exists(), "oldest report pruned");
        assert!(names.contains(&"notes.txt".to_string()), "other files kept");
    }
}
