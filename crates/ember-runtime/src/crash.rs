//! Crash reports for shipped games.
//!
//! A released game runs on machines the developer never sees, often
//! without a console (Windows release builds use the GUI subsystem), so a
//! panic that only prints to stderr is lost. [`install_panic_hook`] keeps
//! the default stderr output and additionally writes a self-contained
//! report — message, source location, thread, backtrace, game and engine
//! versions, platform and the GPU with its driver ([`set_gpu`]; a crash in
//! a graphics driver is often specific to one driver version) — into the
//! game's per-user `crashes` directory
//! ([`ember_core::userdata::crashes_dir`]), where a player can find it and
//! attach it to a bug report. Only the most recent [`MAX_CRASH_REPORTS`]
//! reports are kept.
//!
//! The panic hook covers Rust panics. A crash that is not a panic (a
//! segmentation fault inside a graphics driver, an abort, a stack overflow)
//! ends the process without running it; for those, [`monitor::start`] runs
//! an out-of-process crash monitor that writes a minidump
//! (`crash-<time>-<pid>.dmp`) and the same kind of text report next to the
//! panic reports. Its signal/exception handler is the isolated `unsafe`
//! module `crash/signal.rs` (listed in AGENTS.md).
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

pub mod monitor;
mod signal;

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
    /// The GPU and driver the game was rendering with ([`set_gpu`]), if any.
    pub gpu: Option<GpuInfo>,
    /// File name of the minidump written with this report (native crashes,
    /// see [`monitor`]), in the same directory.
    pub minidump: Option<String>,
}

/// The GPU a game renders with, as crash reports show it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GpuInfo {
    /// Adapter name (`NVIDIA GeForce RTX 4070`).
    pub name: String,
    /// Graphics API (`Vulkan`, `Dx12`, `Metal`, `Gl`).
    pub backend: String,
    /// Integrated, discrete, virtual or software (CPU) device.
    pub device_type: String,
    /// PCI vendor and device ids (0 where the API has none).
    pub vendor: u32,
    /// PCI device id.
    pub device: u32,
    /// Driver name (may be empty).
    pub driver: String,
    /// Driver version and details (may be empty).
    pub driver_info: String,
}

impl GpuInfo {
    /// What wgpu reports about an adapter.
    pub fn from_adapter(info: &ember_renderer::wgpu::AdapterInfo) -> Self {
        Self {
            name: info.name.clone(),
            backend: format!("{:?}", info.backend),
            device_type: match info.device_type {
                ember_renderer::wgpu::DeviceType::IntegratedGpu => "integrated",
                ember_renderer::wgpu::DeviceType::DiscreteGpu => "discrete",
                ember_renderer::wgpu::DeviceType::VirtualGpu => "virtual",
                ember_renderer::wgpu::DeviceType::Cpu => "software",
                ember_renderer::wgpu::DeviceType::Other => "other",
            }
            .to_string(),
            vendor: info.vendor,
            device: info.device,
            driver: info.driver.clone(),
            driver_info: info.driver_info.clone(),
        }
    }

    /// One line: `NVIDIA GeForce RTX 4070 (Vulkan, discrete, 10de:2786; driver NVIDIA 575.64)`.
    pub fn describe(&self) -> String {
        let name = if self.name.is_empty() {
            "unknown GPU"
        } else {
            self.name.as_str()
        };
        let mut out = format!("{name} ({}, {}", self.backend, self.device_type);
        if self.vendor != 0 || self.device != 0 {
            let _ = write!(out, ", {:04x}:{:04x}", self.vendor, self.device);
        }
        let driver = [self.driver.trim(), self.driver_info.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !driver.is_empty() {
            let _ = write!(out, "; driver {driver}");
        }
        out.push(')');
        // Driver strings are external data: one line, bounded.
        out.retain(|c| c != '\n' && c != '\r');
        if out.len() > 300 {
            let mut cut = 300;
            while !out.is_char_boundary(cut) {
                cut -= 1;
            }
            out.truncate(cut);
            out.push('…');
        }
        out
    }
}

/// The GPU crash reports name (see [`set_gpu`]).
static GPU: std::sync::Mutex<Option<GpuInfo>> = std::sync::Mutex::new(None);

/// Records the GPU the game renders with (or `None` without one), for the
/// crash reports written from now on. Hosts call it whenever they create a
/// GPU device (also after recreating a lost one).
pub fn set_gpu(info: Option<GpuInfo>) {
    monitor::send_gpu(info.as_ref());
    *GPU.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = info;
}

/// The GPU recorded with [`set_gpu`]. Never blocks: a panic while the
/// record is being replaced reports no GPU rather than deadlocking.
fn current_gpu() -> Option<GpuInfo> {
    match GPU.try_lock() {
        Ok(g) => g.clone(),
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().clone(),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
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
        let _ = writeln!(
            out,
            "GPU:            {}",
            self.gpu
                .as_ref()
                .map_or_else(|| "none".to_string(), GpuInfo::describe)
        );
        if let Some(dump) = &self.minidump {
            let _ = writeln!(out, "Minidump:       {dump}");
        }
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
    write_report_for(dir, report, std::process::id())
}

/// [`write_report`] for the process `pid` (the crash monitor reports
/// another process's crash).
fn write_report_for(dir: &Path, report: &CrashReport, pid: u32) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("crash-{}-{pid}.txt", report.unix_time));
    ember_core::fsutil::atomic_write(&path, report.render().as_bytes())?;
    prune(dir, "txt", MAX_CRASH_REPORTS);
    Ok(path)
}

/// Deletes the oldest `crash-<time>-<pid>.<extension>` files beyond `keep`
/// (by time, then name).
fn prune(dir: &Path, extension: &str, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let suffix = format!(".{extension}");
    let mut reports: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_string();
            let time = name
                .strip_prefix("crash-")?
                .strip_suffix(suffix.as_str())?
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
            gpu: current_gpu(),
            minidump: None,
        };
        match write_report(&dir, &report) {
            Ok(path) => {
                log::error!("crash report written to {}", path.display());
                monitor::send_panic(&path);
            }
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
            gpu: None,
            minidump: None,
        }
    }

    #[test]
    fn reports_name_the_gpu_and_driver() {
        assert!(report(0).render().contains("GPU:            none"));
        let mut info = ember_renderer::wgpu::AdapterInfo::new(
            ember_renderer::wgpu::DeviceType::DiscreteGpu,
            ember_renderer::wgpu::Backend::Vulkan,
        );
        info.name = "NVIDIA GeForce RTX 4070".into();
        info.vendor = 0x10de;
        info.device = 0x2786;
        info.driver = "NVIDIA".into();
        info.driver_info = "575.64\n".into();
        let gpu = GpuInfo::from_adapter(&info);
        assert_eq!(
            gpu.describe(),
            "NVIDIA GeForce RTX 4070 (Vulkan, discrete, 10de:2786; driver NVIDIA 575.64)"
        );
        let mut r = report(0);
        r.gpu = Some(gpu.clone());
        assert!(
            r.render()
                .contains("GPU:            NVIDIA GeForce RTX 4070 (Vulkan, discrete")
        );
        // Software rendering without ids or a driver string.
        let soft = GpuInfo {
            name: String::new(),
            backend: "Gl".into(),
            device_type: "software".into(),
            ..GpuInfo::default()
        };
        assert_eq!(soft.describe(), "unknown GPU (Gl, software)");
        // A hostile driver string stays one bounded line.
        let long = GpuInfo {
            driver_info: "x\n".repeat(1000),
            ..gpu
        };
        let line = long.describe();
        assert!(!line.contains('\n') && line.len() <= 310, "{}", line.len());
        // The hook reads what the host recorded.
        set_gpu(Some(soft.clone()));
        assert_eq!(current_gpu(), Some(soft));
        set_gpu(None);
        assert_eq!(current_gpu(), None);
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
        assert!(!text.contains("Minidump:"), "panic reports have no dump");
        r.minidump = Some("crash-0-1.dmp".into());
        assert!(r.render().contains("Minidump:       crash-0-1.dmp"));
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
        std::fs::write(crashes.join("crash-1-2.dmp"), "dump").unwrap();
        prune(&crashes, "txt", MAX_CRASH_REPORTS);
        let names: Vec<String> = std::fs::read_dir(&crashes)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names
                .iter()
                .filter(|n| n.starts_with("crash-") && n.ends_with(".txt"))
                .count(),
            MAX_CRASH_REPORTS
        );
        assert!(!first.exists(), "oldest report pruned");
        assert!(names.contains(&"notes.txt".to_string()), "other files kept");
        assert!(
            names.contains(&"crash-1-2.dmp".to_string()),
            "dumps pruned apart"
        );
        // Minidumps have their own, smaller limit.
        for t in 2..10 {
            std::fs::write(crashes.join(format!("crash-{t}-2.dmp")), "dump").unwrap();
        }
        prune(&crashes, "dmp", monitor::MAX_MINIDUMPS);
        let dumps = std::fs::read_dir(&crashes)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".dmp"))
            .count();
        assert_eq!(dumps, monitor::MAX_MINIDUMPS);
        assert!(crashes.join("crash-9-2.dmp").exists(), "newest kept");
        assert_eq!(
            std::fs::read_dir(&crashes)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".txt"))
                .count(),
            MAX_CRASH_REPORTS + 1,
            "reports untouched"
        );
    }
}
