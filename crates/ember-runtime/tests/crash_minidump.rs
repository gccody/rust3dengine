//! Native crashes of the player leave a minidump and a report
//! (`ember_runtime::crash::monitor`).
//!
//! Each test runs the real `ember-player` with the hidden
//! `--ember-crash-test` flag, which crashes it right after its crash monitor
//! started, and checks the files the monitor wrote into the game's data
//! directory (`EMBER_DATA_DIR`, a temporary directory). `Command::output`
//! returns only once every holder of the player's stderr pipe closed it,
//! the monitor included, so a returning test also proves that the monitor
//! exits after the game. Linux, macOS and Windows; the minidumps' exception
//! codes and the report's crash names differ between them: signals on
//! Linux, Mach exceptions on macOS, structured exceptions on Windows. On
//! Windows `abort` is a fail-fast (`__fastfail`), which ends the process
//! without running any handler, so an abort leaves no minidump there by
//! design (the tests check exactly that).
#![cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};

use ember_runtime::core::project::create_project;

/// How a crash ends the player: the signal on Unix, the exception code as
/// the exit code on Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Death {
    Signal(i32),
    Code(u32),
}

fn death(status: ExitStatus) -> Option<Death> {
    #[cfg(unix)]
    {
        status.signal().map(Death::Signal)
    }
    #[cfg(windows)]
    {
        status.code().map(|c| Death::Code(c as u32))
    }
}

/// The segmentation fault: SIGSEGV, or `EXCEPTION_ACCESS_VIOLATION`.
const SEGV_DEATH: Death = if cfg!(windows) {
    Death::Code(0xC000_0005)
} else {
    Death::Signal(11)
};
/// An abort: SIGABRT, or the fail-fast's `STATUS_STACK_BUFFER_OVERRUN`.
const ABORT_DEATH: Death = if cfg!(windows) {
    Death::Code(0xC000_0409)
} else {
    Death::Signal(6)
};
/// Whether an abort leaves a minidump (not on Windows: see the module docs).
const ABORT_DUMPS: bool = !cfg!(windows);

/// The minidump's exception code of the segmentation fault: the signal on
/// Linux, `EXC_BAD_ACCESS` on macOS, the exception code on Windows.
const SEGV_CODE: u32 = if cfg!(target_os = "macos") {
    1
} else if cfg!(windows) {
    0xC000_0005
} else {
    11
};
/// The minidump's exception code of an abort: the signal on Linux,
/// `EXC_SOFTWARE` (with `EXC_SOFT_SIGNAL`, `crash-handler`'s SIGABRT hook) on
/// macOS.
const ABORT_CODE: u32 = if cfg!(target_os = "macos") { 5 } else { 6 };
/// How the report names the segmentation fault.
const SEGV_TEXT: &str = if cfg!(target_os = "macos") {
    "Native crash: EXC_BAD_ACCESS (invalid memory access) at address 0x10"
} else if cfg!(windows) {
    "Native crash: EXCEPTION_ACCESS_VIOLATION (invalid memory access) at address 0x10"
} else {
    "Native crash: SIGSEGV (invalid memory access) at address 0x10"
};
/// How the report names an abort.
const ABORT_TEXT: &str = if cfg!(target_os = "macos") {
    "Native crash: EXC_SOFTWARE / SIGABRT (abort)"
} else {
    "Native crash: SIGABRT (abort)"
};
/// The crashing main thread's name: the process name on Linux, the
/// thread's own name (Rust names it `main`) on macOS and Windows (from the
/// minidump's thread names there).
const MAIN_THREAD: &str = if cfg!(target_os = "linux") {
    "ember-player"
} else {
    "main"
};
/// The end of the player's module path in the dump's module list.
const PLAYER_MODULE: &str = if cfg!(windows) {
    "\\ember-player.exe"
} else {
    "/ember-player"
};

/// A project and a data directory; returns (project dir, crash dir).
fn setup(root: &Path) -> (PathBuf, PathBuf) {
    let project = root.join("game");
    let manifest = create_project(&project, "Crash Test Game").unwrap();
    let crashes = root
        .join("data")
        .join(manifest.data_identity())
        .join("crashes");
    (project, crashes)
}

fn run_player(root: &Path, project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ember-player"))
        .arg("--project")
        .arg(project)
        .args(args)
        .env("EMBER_DATA_DIR", root.join("data"))
        .env("RUST_BACKTRACE", "0")
        .stdin(Stdio::null())
        .output()
        .expect("the player runs")
}

fn files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.retain(|p| p.extension().is_some_and(|e| e == ext));
    v.sort();
    v
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

/// What the test reads from a minidump.
#[derive(Debug)]
struct Dump {
    exception_code: u32,
    exception_address: u64,
    /// `ExceptionInformation[1]` when the record has two or more
    /// parameters: the data address of a Windows access violation.
    fault_parameter: Option<u64>,
    crashing_thread: u32,
    threads: u32,
    /// File names of the loaded modules (the module list's
    /// `MINIDUMP_MODULE.ModuleNameRva` strings).
    modules: Vec<String>,
}

/// The `MINIDUMP_STRING` at `at`: a byte length, then UTF-16LE.
fn minidump_string(bytes: &[u8], at: usize) -> String {
    let len = u32_at(bytes, at) as usize;
    assert!(at + 4 + len <= bytes.len(), "string in bounds");
    let units: Vec<u16> = bytes[at + 4..at + 4 + len]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    String::from_utf16_lossy(&units)
}

/// Parses the parts of the minidump format (`MINIDUMP_HEADER`, the stream
/// directory, the exception, thread list and module list streams) the test
/// checks, validating every offset.
fn parse_minidump(bytes: &[u8]) -> Dump {
    assert!(
        bytes.len() >= 32,
        "minidump too small: {} bytes",
        bytes.len()
    );
    assert_eq!(&bytes[0..4], b"MDMP", "minidump signature");
    assert_eq!(u32_at(bytes, 4) & 0xffff, 0xa793, "minidump version");
    let streams = u32_at(bytes, 8) as usize;
    let directory = u32_at(bytes, 12) as usize;
    assert!(
        directory + streams * 12 <= bytes.len(),
        "directory in bounds"
    );
    let find = |kind: u32| -> (usize, usize) {
        (0..streams)
            .map(|i| directory + i * 12)
            .find(|&e| u32_at(bytes, e) == kind)
            .map(|e| (u32_at(bytes, e + 8) as usize, u32_at(bytes, e + 4) as usize))
            .inspect(|&(rva, size)| assert!(rva + size <= bytes.len(), "stream {kind} in bounds"))
            .unwrap_or_else(|| panic!("no stream of type {kind}"))
    };
    const THREAD_LIST: u32 = 3;
    const MODULE_LIST: u32 = 4;
    const EXCEPTION: u32 = 6;
    const SYSTEM_INFO: u32 = 7;
    let (exception, size) = find(EXCEPTION);
    assert!(size >= 168, "exception stream size {size}");
    let (threads, _) = find(THREAD_LIST);
    let (modules, _) = find(MODULE_LIST);
    find(SYSTEM_INFO);
    Dump {
        crashing_thread: u32_at(bytes, exception),
        exception_code: u32_at(bytes, exception + 8),
        exception_address: u64_at(bytes, exception + 24),
        fault_parameter: (u32_at(bytes, exception + 32) >= 2)
            .then(|| u64_at(bytes, exception + 48)),
        threads: u32_at(bytes, threads),
        modules: (0..u32_at(bytes, modules) as usize)
            .map(|i| {
                // MINIDUMP_MODULE: 108 bytes, the name's RVA at 20.
                let module = modules + 4 + i * 108;
                minidump_string(bytes, u32_at(bytes, module + 20) as usize)
            })
            .collect(),
    }
}

/// Runs a crash test that ends the player with `expected` and returns the
/// crash folder and the player's output.
fn crash_run(kind: &str, expected: Death) -> (tempfile::TempDir, PathBuf, Output) {
    let root = tempfile::tempdir().unwrap();
    let (project, crashes) = setup(root.path());
    let out = run_player(root.path(), &project, &["--ember-crash-test", kind]);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(
        death(out.status),
        Some(expected),
        "the player dies of the crash ({:?})\n{stderr}",
        out.status
    );
    assert!(
        stderr.contains("crash monitor started"),
        "monitor started:\n{stderr}"
    );
    (root, crashes, out)
}

/// Checks that the monitor cleaned up: no temporaries.
fn assert_no_leftovers(crashes: &Path) {
    let leftovers: Vec<_> = std::fs::read_dir(crashes)
        .map(|r| {
            r.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
}

/// Runs a crash test and returns (dump, report text, player output).
fn crash(kind: &str, expected: Death) -> (Dump, String, Output) {
    let (_root, crashes, out) = crash_run(kind, expected);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let dumps = files(&crashes, "dmp");
    assert_eq!(dumps.len(), 1, "one minidump in {crashes:?}\n{stderr}");
    let dump = parse_minidump(&std::fs::read(&dumps[0]).unwrap());
    let stem = dumps[0].file_stem().unwrap().to_string_lossy().into_owned();
    let report_path = crashes.join(format!("{stem}.txt"));
    let report = std::fs::read_to_string(&report_path)
        .unwrap_or_else(|e| panic!("no report {report_path:?} next to the dump: {e}\n{stderr}"));
    let name = dumps[0].file_name().unwrap().to_string_lossy().into_owned();
    for needle in [
        "Crash Test Game crashed",
        &format!("Minidump:       {name}"),
        "GPU:            Crash Test GPU (none, test)",
        "minidump-stackwalk",
    ] {
        assert!(report.contains(needle), "missing {needle:?} in\n{report}");
    }
    // The monitor cleaned up: no temporaries, no socket directory needed.
    assert_no_leftovers(&crashes);
    assert!(
        dump.threads >= 1 && !dump.modules.is_empty(),
        "threads and modules recorded: {dump:?}"
    );
    // The game's own executable is named, so its frames can be symbolicated
    // (macOS dumps once left it nameless, see third_party/README.md).
    assert!(
        dump.modules.iter().any(|m| m.ends_with(PLAYER_MODULE)),
        "the player is among the modules: {:?}",
        dump.modules
    );
    (dump, report, out)
}

#[test]
fn segfault_leaves_a_minidump_and_report() {
    let (dump, report, _) = crash("segv", SEGV_DEATH);
    assert_eq!(dump.exception_code, SEGV_CODE, "{dump:?}");
    if cfg!(windows) {
        // Windows records the faulting instruction as the exception
        // address and the data address (and write = 1) as parameters.
        assert_ne!(dump.exception_address, 0, "{dump:?}");
        assert_eq!(
            dump.fault_parameter,
            Some(16),
            "the faulting address: {dump:?}"
        );
    } else {
        assert_eq!(dump.exception_address, 16, "the faulting address: {dump:?}");
    }
    assert!(report.contains(SEGV_TEXT), "{report}");
    assert!(
        report.contains(&format!("(thread id {})", dump.crashing_thread))
            || report.contains(&format!(
                "Thread:         thread id {}",
                dump.crashing_thread
            )),
        "report names the crashing thread of the dump:\n{report}"
    );
    assert!(
        report.contains(&format!("Thread:         {MAIN_THREAD} (thread id")),
        "the main thread, by its OS name:\n{report}"
    );
}

#[test]
fn abort_leaves_a_minidump_and_report() {
    if !ABORT_DUMPS {
        // The fail-fast ends the player before any handler runs: no dump,
        // and the monitor (which never heard of a crash) writes nothing.
        let (_root, crashes, _) = crash_run("abort", ABORT_DEATH);
        assert!(files(&crashes, "dmp").is_empty());
        assert!(files(&crashes, "txt").is_empty());
        assert_no_leftovers(&crashes);
        return;
    }
    let (dump, report, _) = crash("abort", ABORT_DEATH);
    assert_eq!(dump.exception_code, ABORT_CODE, "{dump:?}");
    assert!(report.contains(ABORT_TEXT), "{report}");
    assert!(!report.contains("After a panic"), "{report}");
}

#[test]
fn panic_then_abort_names_the_panic_report() {
    if !ABORT_DUMPS {
        // Only the panic's own report: the abort after it is a fail-fast.
        let (_root, crashes, out) = crash_run("panic-abort", ABORT_DEATH);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("crash test panic"), "{stderr}");
        assert!(files(&crashes, "dmp").is_empty());
        let reports = files(&crashes, "txt");
        assert_eq!(reports.len(), 1, "{reports:?}");
        let report = std::fs::read_to_string(&reports[0]).unwrap();
        assert!(report.contains("crash test panic"), "{report}");
        assert!(!report.contains("Native crash"), "{report}");
        return;
    }
    let (dump, report, out) = crash("panic-abort", ABORT_DEATH);
    assert_eq!(dump.exception_code, ABORT_CODE, "{dump:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("crash test panic"), "{stderr}");
    let panic_report = report
        .lines()
        .find_map(|l| l.strip_prefix("After a panic, reported in "))
        .and_then(|l| l.strip_suffix('.'))
        .unwrap_or_else(|| panic!("no panic note in\n{report}"))
        .to_string();
    assert!(
        panic_report.starts_with("crash-") && panic_report.ends_with(".txt"),
        "{panic_report}"
    );
}

#[test]
fn a_normal_exit_leaves_nothing() {
    let root = tempfile::tempdir().unwrap();
    let (project, crashes) = setup(root.path());
    // An unknown crash kind is an ordinary error exit after the monitor
    // started: the monitor must end with the game and write nothing.
    let out = run_player(
        root.path(),
        &project,
        &["--ember-crash-test", "no-such-crash"],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("crash monitor started"), "{stderr}");
    assert!(stderr.contains("segv, abort or panic-abort"), "{stderr}");
    assert!(files(&crashes, "dmp").is_empty());
    assert!(files(&crashes, "txt").is_empty());
}

#[test]
fn monitor_exits_when_its_game_is_gone() {
    // A monitor whose game never connects ends when its stdin closes.
    let root = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ember-player"))
        .arg("--ember-crash-monitor")
        .arg(root.path().join("m.sock"))
        .arg(root.path().join("crashes"))
        .arg("1")
        .arg("Game")
        .arg("1.0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(child.stdout.take().unwrap()),
        &mut line,
    )
    .unwrap();
    assert_eq!(line.trim_end(), "ember-crash-monitor ready");
    drop(child.stdin.take());
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert!(!root.path().join("crashes").exists(), "nothing written");
    // Bad arguments are rejected.
    let out = Command::new(env!("CARGO_BIN_EXE_ember-player"))
        .args(["--ember-crash-monitor", "only-a-socket"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
