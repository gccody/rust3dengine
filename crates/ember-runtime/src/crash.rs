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
//! [`catch_platform_panic`] is the one deliberate exception: windowing
//! libraries assert on what the operating system or display driver reports
//! (winit's Windows backend panics on a video mode without every field set,
//! which Wine and some drivers produce). Such a query is optional
//! information for the game, so it is caught, logged as a warning and
//! treated as "nothing reported" instead of ending the game with a crash
//! report.
//!
//! Reports are meant to be shared, so they must not leak who built the game
//! or who plays it: panic locations and backtraces embed absolute source
//! paths of the build machine (`/home/<developer>/...`, the engine checkout,
//! the cargo registry), and messages can contain the player's home
//! directory. Exported games reuse a prebuilt player binary that may or may
//! not have been built with compile-time path remapping
//! (`tools/build_dist.py` builds one that is), so [`scrub_paths`] rewrites
//! every report as well: the engine checkout becomes `<ember>`, any cargo
//! home (wherever `CARGO_HOME` points: `registry/src` and `git/checkouts`
//! trees) becomes `<cargo>`, any target directory's build-script output
//! becomes `<target>`, and any user's home directory becomes `~`.

use std::cell::Cell;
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
    // A path-remapped distribution build (`tools/build_dist.py`) has no
    // build paths left to scrub and must not embed one here either.
    if option_env!("EMBER_REMAPPED_BUILD").is_some() {
        return "";
    }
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

/// Directory layouts below a cargo home or target directory, and what the
/// directory in front of them is replaced with (see [`scrub_layouts`]).
const CARGO_LAYOUTS: [(&str, &str); 4] = [
    ("registry/src/", "<cargo>"),
    ("git/checkouts/", "<cargo>"),
    ("release/build/", "<target>"),
    ("debug/build/", "<target>"),
];

/// Characters that end a path when scanning backwards from a layout marker.
fn ends_path(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '"' | '\'' | '(' | '[' | '<' | '>' | '=' | ',' | ';' | '`'
        )
}

/// Replaces the directory in front of each [`CARGO_LAYOUTS`] marker with
/// its placeholder, wherever that directory is (a custom `CARGO_HOME` or
/// `CARGO_TARGET_DIR`, a CI runner's layout).
fn scrub_layouts(text: &str) -> String {
    let mut text = text.to_string();
    for (marker, placeholder) in CARGO_LAYOUTS {
        for sep in ['/', '\\'] {
            let marker = marker.replace('/', &sep.to_string());
            let mut out = String::with_capacity(text.len());
            let mut rest = text.as_str();
            while let Some(at) = rest.find(&marker) {
                // The marker must start a path segment, after a directory.
                let before = &rest[..at];
                if !before.ends_with(sep) || before.len() < 2 {
                    out.push_str(&rest[..at + marker.len()]);
                    rest = &rest[at + marker.len()..];
                    continue;
                }
                let dir = &before[..before.len() - 1];
                let start = dir
                    .char_indices()
                    .rev()
                    .find(|(_, c)| ends_path(*c))
                    .map_or(0, |(i, c)| i + c.len_utf8());
                if start == dir.len() || dir[start..].starts_with(placeholder) {
                    out.push_str(&rest[..at + marker.len()]);
                } else {
                    out.push_str(&rest[..start]);
                    out.push_str(placeholder);
                    out.push(sep);
                    out.push_str(&marker);
                }
                rest = &rest[at + marker.len()..];
            }
            out.push_str(rest);
            text = out;
        }
    }
    text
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
    text = scrub_homes(&text, "\\Users\\", true);
    scrub_layouts(&text)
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

thread_local! {
    /// Set while [`catch_platform_panic`] runs a query on this thread.
    static CATCHING: Cell<bool> = const { Cell::new(false) };
}

/// The queries whose failure has been logged as a warning. Queries run on
/// every window move or resize; one warning per query is enough.
static WARNED: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Records a failure of `what`; true the first time.
fn first_failure(what: &str) -> bool {
    WARNED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(what.to_string())
}

/// Runs a query into a platform library that may panic on data the
/// system reports (see the module docs). A panic is caught and logged
/// without a crash report (a warning naming `what` the first time, debug
/// messages after that); returns `None` then.
pub fn catch_platform_panic<T>(what: &str, query: impl FnOnce() -> T) -> Option<T> {
    let was = CATCHING.with(|c| c.replace(true));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(query));
    CATCHING.with(|c| c.set(was));
    match result {
        Ok(v) => Some(v),
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "non-string panic".into());
            if first_failure(what) {
                log::warn!(
                    "{what} failed in the platform layer and was skipped: {message} (repeats are not logged)"
                );
            } else {
                log::debug!("{what} failed again: {message}");
            }
            None
        }
    }
}

/// Installs a panic hook that writes a crash report into `dir` and logs
/// where it went, then runs the previous hook (the default prints the
/// message to stderr). Writing the report never panics.
pub fn install_panic_hook(dir: PathBuf, info: CrashInfo) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        if CATCHING.with(Cell::get) {
            // `catch_platform_panic` logs it; not a crash.
            return;
        }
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

    #[test]
    fn platform_panics_are_caught() {
        assert_eq!(catch_platform_panic("query", || 7), Some(7));
        assert!(first_failure("a query only this test fails"));
        assert!(
            !first_failure("a query only this test fails"),
            "warned once"
        );
        let r: Option<()> = catch_platform_panic("video modes", || {
            panic!("assertion failed: has_flag(mode.dmFields, REQUIRED_FIELDS)")
        });
        assert_eq!(r, None);
        let r: Option<()> = catch_platform_panic("formatted", || panic!("code {}", 3));
        assert_eq!(r, None);
        assert!(!CATCHING.with(Cell::get), "flag restored");
        // Nested use keeps the outer flag.
        let outer = catch_platform_panic("outer", || {
            let _: Option<()> = catch_platform_panic("inner", || panic!("inner"));
            CATCHING.with(Cell::get)
        });
        assert_eq!(outer, Some(true));
    }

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
        assert!(text.contains("<cargo>/registry/src/x/gilrs"), "{text}");
        assert!(text.contains("/rustc/abc123/library/core"), "{text}");
        // Text without paths is unchanged; a bare marker is left alone.
        assert_eq!(scrub_paths("no paths here /home/"), "no paths here /home/");
    }

    #[test]
    fn custom_cargo_and_target_layouts_do_not_leak() {
        let text = scrub_paths(
            "0: gilrs at /opt/acme-builds/cargo/registry/src/index-1/gilrs-0.11/src/lib.rs:3\n\
             1: dep at (D:\\ci\\cargo-home\\git\\checkouts\\dep-123\\src\\x.rs:4)\n\
             2: gen at /srv/jenkins/ws/tgt/release/build/ember-abc/out/gen.rs:1\n\
             3: plain registry/src/ and release/build/ without a directory",
        );
        for leak in ["acme-builds", "ci\\cargo-home", "jenkins"] {
            assert!(!text.contains(leak), "{leak:?} leaked in\n{text}");
        }
        assert!(
            text.contains("<cargo>/registry/src/index-1/gilrs-0.11/src/lib.rs:3"),
            "{text}"
        );
        assert!(
            text.contains("(<cargo>\\git\\checkouts\\dep-123\\src\\x.rs:4)"),
            "{text}"
        );
        assert!(
            text.contains("<target>/release/build/ember-abc/out/gen.rs:1"),
            "{text}"
        );
        assert!(
            text.contains("plain registry/src/ and release/build/ without"),
            "{text}"
        );
        // Scrubbing is idempotent.
        assert_eq!(scrub_paths(&text), text);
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
