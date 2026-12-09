//! Native crashes of the player leave a minidump and a report
//! (`ember_runtime::crash::monitor`).
//!
//! Each test runs the real `ember-player` with the hidden
//! `--ember-crash-test` flag, which crashes it right after its crash monitor
//! started, and checks the files the monitor wrote into the game's data
//! directory (`EMBER_DATA_DIR`, a temporary directory). `Command::output`
//! returns only once every holder of the player's stderr pipe closed it,
//! the monitor included, so a returning test also proves that the monitor
//! exits after the game. Linux only: the handler is untested on Windows and
//! macOS (see the module docs).
#![cfg(target_os = "linux")]

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ember_runtime::core::project::create_project;

const SIGABRT: i32 = 6;
const SIGSEGV: i32 = 11;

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
    crashing_thread: u32,
    threads: u32,
    modules: u32,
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
        threads: u32_at(bytes, threads),
        modules: u32_at(bytes, modules),
    }
}

/// Runs a crash test and returns (dump, report text, player output).
fn crash(kind: &str, signal: i32) -> (Dump, String, Output) {
    let root = tempfile::tempdir().unwrap();
    let (project, crashes) = setup(root.path());
    let out = run_player(root.path(), &project, &["--ember-crash-test", kind]);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(
        out.status.signal(),
        Some(signal),
        "the player dies of the crash ({:?})\n{stderr}",
        out.status
    );
    assert!(
        stderr.contains("crash monitor started"),
        "monitor started:\n{stderr}"
    );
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
    let leftovers: Vec<_> = std::fs::read_dir(&crashes)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with('.'))
        .collect();
    assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
    assert!(
        dump.threads >= 1 && dump.modules >= 1,
        "threads and modules recorded: {dump:?}"
    );
    (dump, report, out)
}

#[test]
fn segfault_leaves_a_minidump_and_report() {
    let (dump, report, _) = crash("segv", SIGSEGV);
    assert_eq!(dump.exception_code, SIGSEGV as u32, "{dump:?}");
    assert_eq!(dump.exception_address, 16, "the faulting address: {dump:?}");
    assert!(
        report.contains("Native crash: SIGSEGV (invalid memory access) at address 0x10"),
        "{report}"
    );
    assert!(
        report.contains(&format!("(thread id {})", dump.crashing_thread)),
        "report names the crashing thread of the dump:\n{report}"
    );
    assert!(
        report.contains("Thread:         ember-player (thread id"),
        "the main thread, by its OS name:\n{report}"
    );
}

#[test]
fn abort_leaves_a_minidump_and_report() {
    let (dump, report, _) = crash("abort", SIGABRT);
    assert_eq!(dump.exception_code, SIGABRT as u32, "{dump:?}");
    assert!(report.contains("Native crash: SIGABRT (abort)"), "{report}");
    assert!(!report.contains("After a panic"), "{report}");
}

#[test]
fn panic_then_abort_names_the_panic_report() {
    let (dump, report, out) = crash("panic-abort", SIGABRT);
    assert_eq!(dump.exception_code, SIGABRT as u32, "{dump:?}");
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
