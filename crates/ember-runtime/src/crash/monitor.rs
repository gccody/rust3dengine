//! Minidumps of native crashes, written by an out-of-process monitor.
//!
//! A panic runs Rust code ([`super::install_panic_hook`]), but a
//! segmentation fault inside a graphics driver, an `abort()` or a stack
//! overflow ends the process from a signal (Unix) or structured exception
//! (Windows) in which almost nothing is safe to do: the heap may be corrupt,
//! another thread may hold the allocator's lock, the stack may be gone. So
//! the crashed process does not write anything itself. [`start`] re-executes
//! the running program as a small *monitor* process
//! (`<exe> --ember-crash-monitor ...`, handled by [`run_if_requested`] at
//! the top of `main`), connects to it over a local socket and installs a
//! crash handler ([`super::signal`], the engine's isolated `unsafe` module).
//! On a crash the handler sends the signal or exception code and the
//! crashing thread's context to the monitor and waits; the monitor reads
//! the stopped process's threads and memory (`ptrace` on Linux,
//! `MiniDumpWriteDump` on Windows, task ports on macOS) and writes
//!
//! * `crashes/crash-<time>-<pid>.dmp`: a standard minidump (all threads'
//!   registers and stacks, the loaded modules with their build ids), which
//!   `minidump-stackwalk` (rust-minidump), Breakpad, Crashpad, Visual
//!   Studio, WinDbg or Sentry turn into symbolicated backtraces;
//! * `crashes/crash-<time>-<pid>.txt`: the same text report as for a panic
//!   ([`super::CrashReport`]: game and engine versions, platform, the GPU
//!   and driver last recorded with [`super::set_gpu`], the crashing thread),
//!   with the signal in place of the panic message and the minidump's file
//!   name; a panic just before the crash (a panic that ends in an abort) is
//!   named too.
//!
//! The monitor is idle while the game runs (it waits on the socket) and
//! exits when the game exits: its standard input is a pipe from the game,
//! which reaches end-of-file whenever the game ends, however it ends. The
//! socket lives in a fresh owner-only directory (`$XDG_RUNTIME_DIR`, else
//! the temporary directory), which the game deletes as soon as it is
//! connected, so no other user can talk to the monitor and nothing is left
//! behind. Only the newest [`MAX_MINIDUMPS`] minidumps are kept (they are a
//! few MB each).
//!
//! Minidumps contain the game's stack memory and module paths, so unlike the
//! text reports they are not scrubbed of user paths; players attach them to
//! bug reports deliberately.
//!
//! Platforms: Linux, macOS and Windows are tested (`tests/crash_minidump.rs`
//! crashes a real player with a segmentation fault, an abort and a panic
//! followed by an abort). On macOS the crash is a Mach exception
//! (`EXC_BAD_ACCESS`; an abort arrives as `EXC_SOFTWARE` with the signal),
//! the crashing thread is named the way the minidump names it, and the
//! system's crash reporter still writes its own `.ips` report after the
//! monitor's. On Windows the crash is a structured exception caught by an
//! exception filter; `MiniDumpWriteDump` writes straight into the file
//! (the monitor reads it back for the thread name and the faulting data
//! address, which Windows keeps in the exception's parameters), and
//! `std::process::abort` uses `__fastfail`, which bypasses every handler,
//! so only access violations and similar exceptions produce minidumps
//! (an abort, also after a panic, leaves the panic report only).
//! If the monitor cannot start, the game runs as before (panic reports
//! only) and logs a warning.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use minidumper::{Client, LoopAction, MinidumpBinary, Server, ServerHandler, SocketName};

use super::{CrashInfo, CrashReport, GpuInfo};

/// First argument that turns the program into a crash monitor (see the
/// module docs). Programs that call [`start`] must call
/// [`run_if_requested`] at the top of `main`.
pub const MONITOR_FLAG: &str = "--ember-crash-monitor";
/// Hidden player flag that crashes the game on purpose after the monitor
/// started (`segv`, `abort` or `panic-abort`; see [`TestCrash`]), for
/// testing that crashes leave minidumps.
pub const TEST_CRASH_FLAG: &str = "--ember-crash-test";
/// Minidumps kept per game (older ones are deleted).
pub const MAX_MINIDUMPS: usize = 5;
/// How long [`start`] waits for the monitor to listen.
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// The line the monitor prints once it listens.
const READY: &str = "ember-crash-monitor ready";
/// File name of the socket inside its private directory.
const SOCKET_FILE: &str = "monitor.sock";

/// Message: the GPU and driver (JSON [`GpuInfo`]; empty = none).
pub(super) const MSG_GPU: u32 = 1;
/// Message: file name of a panic report just written.
pub(super) const MSG_PANIC: u32 = 2;
/// Message: the crash (see `signal::crash_message`), sent from the handler.
pub(super) const MSG_CRASH: u32 = 3;

/// The connection to the monitor. Set once, before the crash handler that
/// reads it is installed.
static CLIENT: OnceLock<Client> = OnceLock::new();

/// What keeps the monitor running: the handler (dropping it detaches) and
/// the monitor's stdin pipe (closing it ends the monitor).
struct Guards {
    _handler: crash_handler::CrashHandler,
    _stdin: ChildStdin,
    _child: Child,
}

static GUARDS: Mutex<Option<Guards>> = Mutex::new(None);

/// Why the crash monitor could not start (the game then runs without
/// minidumps).
#[derive(Debug, thiserror::Error)]
pub enum MonitorError {
    /// [`start`] was already called in this process.
    #[error("the crash monitor is already running")]
    AlreadyStarted,
    /// The running executable could not be found.
    #[error("cannot find the running executable: {0}")]
    Exe(io::Error),
    /// The socket directory could not be created.
    #[error("cannot create a private socket directory in {dir}: {source}")]
    SocketDir {
        /// Where it was to be created.
        dir: PathBuf,
        /// The error.
        source: io::Error,
    },
    /// The monitor process could not be started.
    #[error("cannot start the crash monitor process: {0}")]
    Spawn(io::Error),
    /// The monitor did not report that it listens.
    #[error("the crash monitor did not start: {0}")]
    Handshake(String),
    /// Connecting to the monitor failed.
    #[error("cannot connect to the crash monitor: {0}")]
    Connect(minidumper::Error),
    /// Installing the signal/exception handler failed.
    #[error("cannot install the crash handler: {0}")]
    Handler(crash_handler::Error),
}

/// Starts the crash monitor for this process (see the module docs):
/// native crashes from now on leave a minidump and a report in `crash_dir`.
/// Blocks until the monitor listens (a few milliseconds).
pub fn start(crash_dir: &Path, info: &CrashInfo) -> Result<(), MonitorError> {
    let mut guards = GUARDS.lock().unwrap_or_else(PoisonError::into_inner);
    if guards.is_some() || CLIENT.get().is_some() {
        return Err(MonitorError::AlreadyStarted);
    }
    let exe = std::env::current_exe().map_err(MonitorError::Exe)?;
    let socket_dir = create_socket_dir()?;
    let socket = socket_dir.join(SOCKET_FILE);
    let started = spawn_monitor(&exe, &socket, crash_dir, info);
    let result =
        started.map(|(child, stdin)| (child, stdin, Client::with_name(SocketName::Path(&socket))));
    // Connected sockets outlive their path: remove it right away, so no
    // other process can connect and nothing is left behind.
    let _ = std::fs::remove_file(&socket);
    let _ = std::fs::remove_dir(&socket_dir);
    let (mut child, stdin, client) = result?;
    let client = match client {
        Ok(c) => c,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(MonitorError::Connect(e));
        }
    };
    let monitor_pid = child.id();
    let client: &'static Client = CLIENT.get_or_init(|| client);
    let handler = super::signal::attach(client, monitor_pid).map_err(MonitorError::Handler)?;
    *guards = Some(Guards {
        _handler: handler,
        _stdin: stdin,
        _child: child,
    });
    drop(guards);
    // A GPU recorded before the monitor existed.
    send_gpu(super::current_gpu().as_ref());
    log::info!("crash monitor started (process {monitor_pid}): native crashes leave minidumps");
    Ok(())
}

/// Whether [`start`] connected this process to a monitor.
pub fn is_running() -> bool {
    CLIENT.get().is_some()
}

/// Starts the monitor process and waits until it listens.
fn spawn_monitor(
    exe: &Path,
    socket: &Path,
    crash_dir: &Path,
    info: &CrashInfo,
) -> Result<(Child, ChildStdin), MonitorError> {
    let mut child = Command::new(exe)
        .arg(MONITOR_FLAG)
        .arg(socket)
        .arg(crash_dir)
        .arg(std::process::id().to_string())
        .arg(&info.game)
        .arg(&info.game_version)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(MonitorError::Spawn)?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(MonitorError::Handshake("no pipes to the monitor".into()));
    };
    // Read the ready line on a helper thread, so a monitor that hangs
    // cannot hang the game.
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::Builder::new()
        .name("ember-crash-monitor-start".into())
        .spawn(move || {
            let mut line = String::new();
            let read = BufReader::new(stdout).read_line(&mut line);
            let _ = tx.send(read.map(|_| line));
        });
    let ready = match reader {
        Ok(_) => match rx.recv_timeout(START_TIMEOUT) {
            Ok(Ok(line)) if line.trim_end() == READY => Ok(()),
            Ok(Ok(line)) if line.is_empty() => Err("it exited".to_string()),
            Ok(Ok(line)) => Err(format!("unexpected output {:?}", line.trim_end())),
            Ok(Err(e)) => Err(e.to_string()),
            Err(_) => Err(format!("no answer within {} s", START_TIMEOUT.as_secs())),
        },
        Err(e) => Err(e.to_string()),
    };
    if let Err(reason) = ready {
        let _ = child.kill();
        let _ = child.wait();
        return Err(MonitorError::Handshake(reason));
    }
    Ok((child, stdin))
}

/// Creates a fresh directory only this user can enter, for the socket.
fn create_socket_dir() -> Result<PathBuf, MonitorError> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|d| cfg!(unix) && d.is_absolute() && d.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let mut last = None;
    for attempt in 0..8u32 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or_default();
        let dir = base.join(format!(
            "ember-crash-{}-{:08x}",
            std::process::id(),
            nanos.wrapping_add(attempt)
        ));
        match private_dir_builder().create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => {
                return Err(MonitorError::SocketDir {
                    dir: base,
                    source: e,
                });
            }
        }
    }
    Err(MonitorError::SocketDir {
        dir: base,
        source: last.unwrap_or_else(|| io::Error::other("no free name")),
    })
}

/// A directory builder for directories only this user can enter (Unix
/// mode 0700; on Windows the per-user temporary directory already is).
fn private_dir_builder() -> std::fs::DirBuilder {
    #[cfg(unix)]
    {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
    }
    #[cfg(not(unix))]
    std::fs::DirBuilder::new()
}

/// Tells the monitor about the GPU (called by [`super::set_gpu`]).
pub(super) fn send_gpu(gpu: Option<&GpuInfo>) {
    if let Some(client) = CLIENT.get() {
        let bytes = gpu
            .and_then(|g| serde_json::to_vec(g).ok())
            .unwrap_or_default();
        if let Err(e) = client.send_message(MSG_GPU, bytes) {
            log::debug!("could not tell the crash monitor about the GPU: {e}");
        }
    }
}

/// Tells the monitor that a panic report was written (called by the panic
/// hook), so a crash that follows (a panic ending in an abort) names it.
pub(super) fn send_panic(report: &Path) {
    if let (Some(client), Some(name)) = (CLIENT.get(), report.file_name()) {
        let _ = client.send_message(MSG_PANIC, name.to_string_lossy().as_bytes());
    }
}

/// A deliberate crash for testing ([`TEST_CRASH_FLAG`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestCrash {
    /// An invalid memory access (SIGSEGV / access violation).
    Segfault,
    /// `std::process::abort` (SIGABRT).
    Abort,
    /// A panic (with its report), then an abort.
    PanicThenAbort,
}

impl TestCrash {
    /// The crash `--ember-crash-test <kind>` asks for, if any. An unknown
    /// kind is an error naming the known ones.
    pub fn from_args(args: &[String]) -> Option<Result<Self, String>> {
        let at = args.iter().position(|a| a == TEST_CRASH_FLAG)?;
        Some(match args.get(at + 1).map(String::as_str) {
            Some("segv") => Ok(Self::Segfault),
            Some("abort") => Ok(Self::Abort),
            Some("panic-abort") => Ok(Self::PanicThenAbort),
            other => Err(format!(
                "{TEST_CRASH_FLAG} takes segv, abort or panic-abort, not {other:?}"
            )),
        })
    }

    /// Crashes the process. Records a placeholder GPU first, so the report
    /// shows that GPU information reaches the monitor.
    pub fn crash(self) -> ! {
        super::set_gpu(Some(GpuInfo {
            name: "Crash Test GPU".into(),
            backend: "none".into(),
            device_type: "test".into(),
            ..GpuInfo::default()
        }));
        match self {
            Self::Segfault => super::signal::fault(),
            Self::Abort => std::process::abort(),
            Self::PanicThenAbort => {
                let _ = std::panic::catch_unwind(|| panic!("crash test panic"));
                std::process::abort()
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The monitor process.

/// Command-line arguments of the monitor process.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MonitorArgs {
    socket: PathBuf,
    crash_dir: PathBuf,
    pid: u32,
    info: CrashInfo,
}

impl MonitorArgs {
    fn parse(args: &[String]) -> Option<Result<Self, String>> {
        if args.get(1).map(String::as_str) != Some(MONITOR_FLAG) {
            return None;
        }
        let [socket, dir, pid, game, version] = args.get(2..)? else {
            return Some(Err(format!(
                "{MONITOR_FLAG} takes <socket> <crash dir> <pid> <game> <version>"
            )));
        };
        Some(match pid.parse::<u32>() {
            Ok(pid) => Ok(Self {
                socket: PathBuf::from(socket),
                crash_dir: PathBuf::from(dir),
                pid,
                info: CrashInfo {
                    game: game.clone(),
                    game_version: version.clone(),
                },
            }),
            Err(_) => Err(format!("{MONITOR_FLAG}: {pid:?} is not a process id")),
        })
    }
}

/// Runs the crash monitor if `args` (the program's arguments) ask for it
/// and returns its exit code; `None` for a normal start. Call it at the top
/// of `main` of every program that calls [`start`].
pub fn run_if_requested(args: &[String]) -> Option<i32> {
    let args = MonitorArgs::parse(args)?;
    Some(match args {
        Ok(args) => run_monitor(&args),
        Err(e) => {
            eprintln!("ember crash monitor: {e}");
            2
        }
    })
}

fn run_monitor(args: &MonitorArgs) -> i32 {
    let mut server = match Server::with_name(SocketName::Path(&args.socket)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ember crash monitor: cannot listen: {e}");
            return 1;
        }
    };
    {
        let mut out = io::stdout().lock();
        if writeln!(out, "{READY}").and_then(|()| out.flush()).is_err() {
            return 1;
        }
    }
    // The game holds the other end of stdin: end-of-file means it is gone.
    let shutdown = Arc::new(AtomicBool::new(false));
    let watch = shutdown.clone();
    let watcher = std::thread::Builder::new()
        .name("parent-watch".into())
        .spawn(move || {
            let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
            watch.store(true, Ordering::Relaxed);
        });
    if watcher.is_err() {
        return 1;
    }
    let handler = MonitorHandler::new(args.clone());
    match server.run(Box::new(handler), &shutdown, None) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("ember crash monitor: {e}");
            1
        }
    }
}

/// What the game said about a crash (see `signal::crash_message`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CrashSignal {
    code: u32,
    subcode: i32,
    thread: u32,
    address: u64,
}

impl CrashSignal {
    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != super::signal::CRASH_MESSAGE_LEN {
            return None;
        }
        let u32_at =
            |i: usize| u32::from_ne_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        let mut address = [0u8; 8];
        address.copy_from_slice(&bytes[16..24]);
        Some(Self {
            code: u32_at(0),
            subcode: u32_at(4) as i32,
            thread: u32_at(8),
            address: u64::from_ne_bytes(address),
        })
    }

    /// One line for the report: `SIGSEGV (invalid memory access) at 0x10`.
    fn describe(&self) -> String {
        let (name, what) = crash_name(self.code);
        let mut out = match name {
            Some(name) => format!("{name} ({what})"),
            None => format!("{what} {:#x}", self.code),
        };
        // macOS raises no exception for an abort: `crash-handler` catches
        // SIGABRT and reports it as EXC_SOFTWARE with the code
        // EXC_SOFT_SIGNAL and the signal number as the subcode (which the
        // crash message carries in `address`).
        if cfg!(target_os = "macos") && self.code == EXC_SOFTWARE && self.subcode == EXC_SOFT_SIGNAL
        {
            out = match self.address {
                6 => "EXC_SOFTWARE / SIGABRT (abort)".to_string(),
                signal => format!("EXC_SOFTWARE / signal {signal}"),
            };
        }
        if fault_has_address(self.code) {
            out.push_str(&format!(" at address {:#x}", self.address));
        }
        out
    }
}

/// macOS' `EXC_SOFTWARE` exception type.
const EXC_SOFTWARE: u32 = 5;
/// macOS' `EXC_SOFT_SIGNAL` code of `EXC_SOFTWARE`: a Unix signal.
const EXC_SOFT_SIGNAL: i32 = 0x10003;

/// The name and a plain description of a signal (Unix) or exception code
/// (Windows) or exception type (macOS).
fn crash_name(code: u32) -> (Option<&'static str>, &'static str) {
    #[cfg(target_os = "windows")]
    let known: &[(u32, &str, &str)] = &[
        (
            0xC000_0005,
            "EXCEPTION_ACCESS_VIOLATION",
            "invalid memory access",
        ),
        (0xC000_00FD, "EXCEPTION_STACK_OVERFLOW", "stack overflow"),
        (
            0xC000_0409,
            "STATUS_STACK_BUFFER_OVERRUN",
            "fail-fast or stack buffer overrun",
        ),
        (
            0xC000_001D,
            "EXCEPTION_ILLEGAL_INSTRUCTION",
            "illegal instruction",
        ),
        (
            0xC000_0094,
            "EXCEPTION_INT_DIVIDE_BY_ZERO",
            "integer division by zero",
        ),
        (
            0xC000_0006,
            "EXCEPTION_IN_PAGE_ERROR",
            "page could not be read",
        ),
        (0x8000_0003, "EXCEPTION_BREAKPOINT", "breakpoint"),
        (0xC000_0374, "STATUS_HEAP_CORRUPTION", "heap corruption"),
    ];
    #[cfg(target_os = "macos")]
    let known: &[(u32, &str, &str)] = &[
        (1, "EXC_BAD_ACCESS", "invalid memory access"),
        (2, "EXC_BAD_INSTRUCTION", "illegal instruction"),
        (3, "EXC_ARITHMETIC", "arithmetic error"),
        (5, "EXC_SOFTWARE", "software exception"),
        (6, "EXC_BREAKPOINT", "breakpoint or trap"),
        (10, "EXC_CRASH", "abort"),
        (11, "EXC_RESOURCE", "resource limit exceeded"),
        (12, "EXC_GUARD", "guarded resource violation"),
    ];
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let known: &[(u32, &str, &str)] = &[
        (11, "SIGSEGV", "invalid memory access"),
        (6, "SIGABRT", "abort"),
        (7, "SIGBUS", "bus error"),
        (8, "SIGFPE", "arithmetic error"),
        (4, "SIGILL", "illegal instruction"),
        (5, "SIGTRAP", "trap"),
    ];
    known
        .iter()
        .find(|(c, ..)| *c == code)
        .map_or((None, "crash code"), |(_, name, what)| (Some(*name), *what))
}

/// Windows' `EXCEPTION_ACCESS_VIOLATION`.
const WINDOWS_ACCESS_VIOLATION: u32 = 0xC000_0005;
/// Windows' `EXCEPTION_IN_PAGE_ERROR`.
const WINDOWS_IN_PAGE_ERROR: u32 = 0xC000_0006;

/// Whether the crash's address is meaningful (memory access faults).
fn fault_has_address(code: u32) -> bool {
    if cfg!(target_os = "windows") {
        matches!(code, WINDOWS_ACCESS_VIOLATION | WINDOWS_IN_PAGE_ERROR)
    } else if cfg!(target_os = "macos") {
        code == 1
    } else {
        matches!(code, 7 | 11)
    }
}

/// `(rva, size)` of the first stream of type `kind` in a minidump, checked
/// to lie inside `bytes`; `None` for anything malformed.
fn stream_location(bytes: &[u8], kind: u32) -> Option<(usize, usize)> {
    if bytes.get(0..4)? != b"MDMP" {
        return None;
    }
    let streams = u32_le(bytes, 8)? as usize;
    let directory = u32_le(bytes, 12)? as usize;
    let entry = (0..streams.min(4096))
        .map(|i| directory + i * 12)
        .find(|&entry| u32_le(bytes, entry) == Some(kind))?;
    let size = u32_le(bytes, entry + 4)? as usize;
    let rva = u32_le(bytes, entry + 8)? as usize;
    (rva.checked_add(size)? <= bytes.len()).then_some((rva, size))
}

/// The little-endian `u32` at `at`, if `bytes` holds it.
fn u32_le(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// The exception stream's type in the minidump stream directory.
const EXCEPTION_STREAM: u32 = 6;
/// The thread names stream's type (`MINIDUMP_THREAD_NAME_LIST`).
const THREAD_NAMES_STREAM: u32 = 24;

/// Byte offset of the exception address (`MINIDUMP_EXCEPTION_STREAM.
/// ExceptionRecord.ExceptionAddress`) in a minidump, if it has an exception
/// stream. Every offset is checked: `None` for anything malformed.
fn exception_address_offset(bytes: &[u8]) -> Option<usize> {
    let (rva, size) = stream_location(bytes, EXCEPTION_STREAM)?;
    // thread id (4), alignment (4), code (4), flags (4), record (8), address.
    let at = rva.checked_add(24)?;
    (at + 8 <= rva + size).then_some(at)
}

/// The data address a Windows access violation or in-page error faulted
/// on: the exception record's `ExceptionInformation[1]` (`[0]` says read,
/// write or execute). Windows minidumps keep the faulting *instruction* in
/// `ExceptionAddress`, and the exception filter's message carries no
/// address, so the report takes it from here. `None` for other exceptions
/// and anything malformed.
fn dump_fault_address(bytes: &[u8]) -> Option<u64> {
    let (rva, size) = stream_location(bytes, EXCEPTION_STREAM)?;
    // thread id (4), alignment (4), then MINIDUMP_EXCEPTION: code (4),
    // flags (4), record (8), address (8), parameter count (4), alignment
    // (4), 15 parameters (8 each).
    let code = u32_le(bytes, rva.checked_add(8)?)?;
    if !matches!(code, WINDOWS_ACCESS_VIOLATION | WINDOWS_IN_PAGE_ERROR) {
        return None;
    }
    let parameters = u32_le(bytes, rva + 32)?;
    let at = rva + 48;
    if parameters < 2 || at + 8 > rva + size {
        return None;
    }
    let b = bytes.get(at..at + 8)?;
    Some(u64::from_le_bytes(b.try_into().ok()?))
}

/// The crashing thread's id as the minidump records it (the exception
/// stream's `ThreadId`, what `minidump-stackwalk` prints as its `tid`). On
/// macOS it is the thread's port name in the monitor, which only the dump
/// gives: the crashed game knows the thread under another name.
fn dump_crashing_thread(bytes: &[u8]) -> Option<u32> {
    let (rva, size) = stream_location(bytes, EXCEPTION_STREAM)?;
    if size < 4 {
        return None;
    }
    u32_le(bytes, rva)
}

/// The name the minidump's thread names stream gives `thread` (at most 64
/// characters; `None` when there is none or it is empty). Linux minidumps
/// have no such stream; the monitor reads `/proc` there instead.
fn dump_thread_name(bytes: &[u8], thread: u32) -> Option<String> {
    let (rva, size) = stream_location(bytes, THREAD_NAMES_STREAM)?;
    // A count, then `MINIDUMP_THREAD_NAME`s: thread id (4), RVA64 of the
    // name (8), packed.
    let count = u32_le(bytes, rva)? as usize;
    let entry = (0..count.min(size.saturating_sub(4) / 12))
        .map(|i| rva + 4 + i * 12)
        .find(|&e| u32_le(bytes, e) == Some(thread))?;
    let name_rva =
        u64::from(u32_le(bytes, entry + 4)?) | (u64::from(u32_le(bytes, entry + 8)?) << 32);
    let name_at = usize::try_from(name_rva).ok()?;
    // A `MINIDUMP_STRING`: its length in bytes, then UTF-16LE code units.
    let len = (u32_le(bytes, name_at)? as usize).min(1024);
    let units = bytes.get(name_at + 4..(name_at + 4).checked_add(len & !1)?)?;
    let utf16: Vec<u16> = units
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect();
    let name: String = String::from_utf16_lossy(&utf16)
        .trim_end_matches('\0')
        .chars()
        .take(64)
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Writes the fault address into the minidump's exception record where the
/// writer left it 0. `crash-handler` 0.8 hands the kernel's `siginfo_t` on
/// as a `signalfd_siginfo`, whose `ssi_addr` sits elsewhere, so
/// `minidump-writer` records address 0 for every fault on Linux; the crash
/// message carries the real one (see `signal::crash_fields`).
fn fix_exception_address(file: &mut File, bytes: &[u8], crash: &CrashSignal) -> io::Result<()> {
    use std::io::{Seek, SeekFrom};
    if !cfg!(any(target_os = "linux", target_os = "android"))
        || !fault_has_address(crash.code)
        || crash.address == 0
    {
        return Ok(());
    }
    let Some(at) = exception_address_offset(bytes) else {
        return Ok(());
    };
    if bytes[at..at + 8] != [0; 8] {
        return Ok(());
    }
    file.seek(SeekFrom::Start(at as u64))?;
    file.write_all(&crash.address.to_le_bytes())?;
    Ok(())
}

/// Largest minidump [`read_dump`] reads back (the monitor's dumps are a
/// few hundred KB to a few MB).
const MAX_DUMP_READ: u64 = 64 << 20;

/// The bytes of a minidump just written to `path`, when the writer did not
/// return them (Windows); `None` if it cannot be read or is implausibly
/// large.
fn read_dump(path: &Path) -> Option<Vec<u8>> {
    let len = std::fs::metadata(path).ok()?.len();
    if len > MAX_DUMP_READ {
        return None;
    }
    std::fs::read(path).ok()
}

/// The crashing thread's name, read while the crashed process waits.
fn thread_name(pid: u32, thread: u32) -> Option<String> {
    if !cfg!(any(target_os = "linux", target_os = "android")) {
        return None;
    }
    let comm = std::fs::read(format!("/proc/{pid}/task/{thread}/comm")).ok()?;
    let name: String = String::from_utf8_lossy(&comm)
        .trim_end()
        .chars()
        .take(64)
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Monitor state, filled by the game's messages.
#[derive(Debug, Default)]
struct MonitorState {
    gpu: Option<GpuInfo>,
    panic_report: Option<String>,
    crash: Option<CrashSignal>,
    thread_name: Option<String>,
    /// The minidump being written: (unix time, temporary path, final path).
    dump: Option<(u64, PathBuf, PathBuf)>,
    reported: bool,
}

impl MonitorState {
    /// Completes the crash from the written minidump: names the crashing
    /// thread the way the dump does (its id there, and its name from the
    /// dump where `/proc` gave none: macOS, Windows), and on Windows takes
    /// the faulting data address from it ([`dump_fault_address`]).
    fn complete_from_dump(&mut self, dump: &[u8]) {
        let Some(crash) = self.crash.as_mut() else {
            return;
        };
        if cfg!(target_os = "windows")
            && crash.address == 0
            && let Some(address) = dump_fault_address(dump)
        {
            crash.address = address;
        }
        let Some(thread) = dump_crashing_thread(dump) else {
            return;
        };
        if thread != crash.thread {
            crash.thread = thread;
            self.thread_name = None;
        }
        if self.thread_name.is_none() {
            self.thread_name = dump_thread_name(dump, thread);
        }
    }
}

/// How writing the minidump went.
#[derive(Debug)]
enum DumpOutcome {
    Written(String),
    Failed(String),
}

#[derive(Debug)]
struct MonitorHandler {
    args: MonitorArgs,
    state: Mutex<MonitorState>,
}

impl MonitorHandler {
    fn new(args: MonitorArgs) -> Self {
        Self {
            args,
            state: Mutex::new(MonitorState::default()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, MonitorState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn dump_name(&self, time: u64) -> String {
        format!("crash-{time}-{}.dmp", self.args.pid)
    }

    /// Completes the minidump and renames it into place.
    fn finish_dump(
        &self,
        mut file: File,
        contents: Option<&[u8]>,
        crash: Option<&CrashSignal>,
        part: &Path,
        path: &Path,
    ) -> io::Result<()> {
        if let (Some(bytes), Some(crash)) = (contents, crash) {
            fix_exception_address(&mut file, bytes, crash)?;
        }
        file.sync_all()?;
        drop(file);
        std::fs::rename(part, path)?;
        #[cfg(unix)]
        if let Ok(dir) = File::open(&self.args.crash_dir) {
            let _ = dir.sync_all();
        }
        super::prune(&self.args.crash_dir, "dmp", MAX_MINIDUMPS);
        Ok(())
    }

    /// Writes the text report for the crash.
    fn write_report(&self, state: &mut MonitorState, time: u64, dump: DumpOutcome) {
        state.reported = true;
        let mut message = match &state.crash {
            Some(c) => format!("Native crash: {}", c.describe()),
            None => "Native crash (no details received)".to_string(),
        };
        if let Some(panic) = &state.panic_report {
            message.push_str(&format!("\nAfter a panic, reported in {panic}."));
        }
        let minidump = match dump {
            DumpOutcome::Written(name) => Some(name),
            DumpOutcome::Failed(reason) => {
                message.push_str(&format!("\nThe minidump could not be written: {reason}"));
                None
            }
        };
        let thread = match (&state.thread_name, &state.crash) {
            (Some(name), Some(c)) => format!("{name} (thread id {})", c.thread),
            (None, Some(c)) if c.thread != 0 => format!("thread id {}", c.thread),
            _ => "unknown".to_string(),
        };
        let backtrace = if minidump.is_some() {
            "Not captured in the crashed process. The minidump holds every \
             thread's stack: open it with minidump-stackwalk (rust-minidump), \
             Breakpad, Crashpad, WinDbg or Visual Studio, with the game's symbols."
        } else {
            "Not captured (native crash without a minidump)."
        };
        let report = CrashReport {
            info: self.args.info.clone(),
            message,
            location: None,
            thread,
            backtrace: backtrace.to_string(),
            unix_time: time,
            gpu: state.gpu.clone(),
            minidump,
        };
        if let Err(e) = super::write_report_for(&self.args.crash_dir, &report, self.args.pid) {
            eprintln!(
                "ember crash monitor: cannot write a crash report to {}: {e}",
                self.args.crash_dir.display()
            );
        }
    }
}

impl ServerHandler for MonitorHandler {
    fn create_minidump_file(&self) -> Result<(File, PathBuf), io::Error> {
        std::fs::create_dir_all(&self.args.crash_dir)?;
        let time = super::unix_now();
        let name = self.dump_name(time);
        let part = self
            .args
            .crash_dir
            .join(format!("{}{name}", ember_core::fsutil::TEMP_PREFIX));
        let file = File::create(&part)?;
        self.state().dump = Some((time, part.clone(), self.args.crash_dir.join(name)));
        Ok((file, part))
    }

    fn on_minidump_created(&self, result: Result<MinidumpBinary, minidumper::Error>) -> LoopAction {
        let mut state = self.state();
        let pending = state.dump.take();
        let time = pending.as_ref().map_or_else(super::unix_now, |p| p.0);
        let outcome = match (result, pending) {
            (Ok(binary), Some((time, part, path))) => {
                // Windows' `MiniDumpWriteDump` writes straight into the
                // file and hands back no bytes: read them back from there.
                let read_back = match binary.contents {
                    Some(_) => None,
                    None => read_dump(&part),
                };
                let contents = binary.contents.as_deref().or(read_back.as_deref());
                if let Some(bytes) = contents {
                    state.complete_from_dump(bytes);
                }
                let crash = state.crash;
                match self.finish_dump(binary.file, contents, crash.as_ref(), &part, &path) {
                    Ok(()) => DumpOutcome::Written(self.dump_name(time)),
                    Err(e) => {
                        let _ = std::fs::remove_file(&part);
                        DumpOutcome::Failed(e.to_string())
                    }
                }
            }
            (Err(e), pending) => {
                if let Some((_, part, _)) = pending {
                    let _ = std::fs::remove_file(part);
                }
                DumpOutcome::Failed(e.to_string())
            }
            (Ok(_), None) => DumpOutcome::Failed("no minidump file was created".into()),
        };
        self.write_report(&mut state, time, outcome);
        LoopAction::Exit
    }

    fn on_message(&self, kind: u32, buffer: Vec<u8>) {
        let mut state = self.state();
        match kind {
            MSG_GPU => state.gpu = serde_json::from_slice(&buffer).ok(),
            MSG_PANIC => {
                let name: String = String::from_utf8_lossy(&buffer).chars().take(200).collect();
                state.panic_report = Some(name);
            }
            MSG_CRASH => {
                if let Some(crash) = CrashSignal::decode(&buffer) {
                    state.thread_name = thread_name(self.args.pid, crash.thread);
                    state.crash = Some(crash);
                }
            }
            _ => {}
        }
    }

    fn on_client_disconnected(&self, num_clients: usize) -> LoopAction {
        if num_clients > 0 {
            return LoopAction::Continue;
        }
        // The game is gone. A crash it announced without a finished
        // minidump still gets its report.
        let mut state = self.state();
        if state.crash.is_some() && !state.reported {
            if let Some((_, part, _)) = state.dump.take() {
                let _ = std::fs::remove_file(part);
            }
            let time = super::unix_now();
            self.write_report(
                &mut state,
                time,
                DumpOutcome::Failed("the game ended before it was written".into()),
            );
        }
        LoopAction::Exit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(dir: &Path) -> MonitorArgs {
        MonitorArgs {
            socket: dir.join("s"),
            crash_dir: dir.join("crashes"),
            pid: 4242,
            info: CrashInfo {
                game: "Monitor Test".into(),
                game_version: "0.1.0".into(),
            },
        }
    }

    fn crash_bytes(code: u32, subcode: i32, thread: u32, address: u64) -> Vec<u8> {
        let mut out = vec![0u8; super::super::signal::CRASH_MESSAGE_LEN];
        out[0..4].copy_from_slice(&code.to_ne_bytes());
        out[4..8].copy_from_slice(&subcode.to_ne_bytes());
        out[8..12].copy_from_slice(&thread.to_ne_bytes());
        out[16..24].copy_from_slice(&address.to_ne_bytes());
        out
    }

    fn reports(dir: &Path, ext: &str) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|r| r.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        v.retain(|p| p.extension().is_some_and(|e| e == ext));
        v.sort();
        v
    }

    #[test]
    fn parses_monitor_arguments() {
        let s = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(MonitorArgs::parse(&s(&["player", "--project", "x"])), None);
        assert_eq!(MonitorArgs::parse(&s(&["player"])), None);
        let parsed = MonitorArgs::parse(&s(&[
            "player",
            MONITOR_FLAG,
            "/run/s",
            "/data/crashes",
            "17",
            "My Game",
            "1.0",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(parsed.pid, 17);
        assert_eq!(parsed.info.game, "My Game");
        assert_eq!(parsed.crash_dir, PathBuf::from("/data/crashes"));
        assert!(
            MonitorArgs::parse(&s(&["p", MONITOR_FLAG, "/s"]))
                .unwrap()
                .is_err()
        );
        assert!(
            MonitorArgs::parse(&s(&["p", MONITOR_FLAG, "a", "b", "pid", "g", "v"]))
                .unwrap()
                .is_err()
        );
        assert_eq!(run_if_requested(&s(&["p", MONITOR_FLAG])), Some(2));
    }

    #[test]
    fn parses_test_crash_flag() {
        let s = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(TestCrash::from_args(&s(&["p"])), None);
        assert_eq!(
            TestCrash::from_args(&s(&["p", TEST_CRASH_FLAG, "segv"])),
            Some(Ok(TestCrash::Segfault))
        );
        assert_eq!(
            TestCrash::from_args(&s(&["p", "--project", "x", TEST_CRASH_FLAG, "abort"])),
            Some(Ok(TestCrash::Abort))
        );
        assert_eq!(
            TestCrash::from_args(&s(&["p", TEST_CRASH_FLAG, "panic-abort"])),
            Some(Ok(TestCrash::PanicThenAbort))
        );
        assert!(matches!(
            TestCrash::from_args(&s(&["p", TEST_CRASH_FLAG])),
            Some(Err(_))
        ));
    }

    #[test]
    fn crash_messages_decode_and_describe() {
        let c = CrashSignal::decode(&crash_bytes(11, 1, 77, 0x10)).unwrap();
        assert_eq!(
            c,
            CrashSignal {
                code: 11,
                subcode: 1,
                thread: 77,
                address: 0x10
            }
        );
        assert!(CrashSignal::decode(&[0u8; 5]).is_none(), "wrong size");
        let unknown = CrashSignal {
            code: 0xdead,
            subcode: 0,
            thread: 0,
            address: 0,
        };
        assert!(
            unknown.describe().contains("0xdead"),
            "{}",
            unknown.describe()
        );
        if cfg!(target_os = "linux") {
            assert_eq!(
                c.describe(),
                "SIGSEGV (invalid memory access) at address 0x10"
            );
            let abort = CrashSignal { code: 6, ..c };
            assert_eq!(abort.describe(), "SIGABRT (abort)");
        }
        if cfg!(target_os = "macos") {
            let segv = CrashSignal { code: 1, ..c };
            assert_eq!(
                segv.describe(),
                "EXC_BAD_ACCESS (invalid memory access) at address 0x10"
            );
            // What `crash-handler` reports for SIGABRT.
            let abort = CrashSignal {
                code: EXC_SOFTWARE,
                subcode: EXC_SOFT_SIGNAL,
                thread: 0,
                address: 6,
            };
            assert_eq!(abort.describe(), "EXC_SOFTWARE / SIGABRT (abort)");
            let other = CrashSignal {
                address: 9,
                ..abort
            };
            assert_eq!(other.describe(), "EXC_SOFTWARE / signal 9");
            let software = CrashSignal {
                subcode: 1,
                ..abort
            };
            assert_eq!(software.describe(), "EXC_SOFTWARE (software exception)");
        }
    }

    #[test]
    fn writes_minidump_and_report() {
        let dir = tempfile::tempdir().unwrap();
        let handler = MonitorHandler::new(args(dir.path()));
        let gpu = GpuInfo {
            name: "Test GPU".into(),
            backend: "Vulkan".into(),
            device_type: "discrete".into(),
            driver_info: "1.2.3".into(),
            ..GpuInfo::default()
        };
        handler.on_message(MSG_GPU, serde_json::to_vec(&gpu).unwrap());
        handler.on_message(MSG_PANIC, b"crash-1-4242.txt".to_vec());
        handler.on_message(MSG_CRASH, crash_bytes(6, -6, 99, 0));
        handler.on_message(999, b"ignored".to_vec());
        let (mut file, part) = handler.create_minidump_file().unwrap();
        file.write_all(b"MDMP fake").unwrap();
        let action = handler.on_minidump_created(Ok(MinidumpBinary {
            file,
            path: part.clone(),
            contents: None,
        }));
        assert!(action == LoopAction::Exit);
        let crashes = dir.path().join("crashes");
        assert!(!part.exists(), "temporary renamed");
        let dumps = reports(&crashes, "dmp");
        assert_eq!(dumps.len(), 1);
        assert_eq!(std::fs::read(&dumps[0]).unwrap(), b"MDMP fake");
        let texts = reports(&crashes, "txt");
        assert_eq!(texts.len(), 1);
        assert_eq!(
            texts[0].file_stem(),
            dumps[0].file_stem(),
            "report and dump share a name"
        );
        let text = std::fs::read_to_string(&texts[0]).unwrap();
        let dump_name = dumps[0].file_name().unwrap().to_string_lossy().into_owned();
        for needle in [
            "Monitor Test crashed",
            "Game version:   0.1.0",
            "GPU:            Test GPU (Vulkan, discrete; driver 1.2.3)",
            &format!("Minidump:       {dump_name}"),
            "After a panic, reported in crash-1-4242.txt.",
            "thread id 99",
            "minidump-stackwalk",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in\n{text}");
        }
        if cfg!(target_os = "linux") {
            assert!(text.contains("Native crash: SIGABRT (abort)"), "{text}");
        }
        // The game's disconnect afterwards writes nothing more.
        assert!(handler.on_client_disconnected(0) == LoopAction::Exit);
        assert_eq!(reports(&crashes, "txt").len(), 1);
    }

    /// A minimal minidump: header, a two-entry directory, an exception
    /// stream with `address`.
    fn fake_minidump(address: u64) -> Vec<u8> {
        let mut b = vec![0u8; 32 + 24 + 168];
        b[0..4].copy_from_slice(b"MDMP");
        b[4..8].copy_from_slice(&0xa793u32.to_le_bytes());
        b[8..12].copy_from_slice(&2u32.to_le_bytes());
        b[12..16].copy_from_slice(&32u32.to_le_bytes());
        // Entry 0: some other stream; entry 1: the exception stream at 56.
        b[32..36].copy_from_slice(&3u32.to_le_bytes());
        b[44..48].copy_from_slice(&6u32.to_le_bytes());
        b[48..52].copy_from_slice(&168u32.to_le_bytes());
        b[52..56].copy_from_slice(&56u32.to_le_bytes());
        b[56 + 24..56 + 32].copy_from_slice(&address.to_le_bytes());
        b
    }

    #[test]
    fn finds_and_fixes_the_exception_address() {
        let dump = fake_minidump(0);
        assert_eq!(exception_address_offset(&dump), Some(56 + 24));
        assert_eq!(exception_address_offset(b"MDMP"), None, "truncated");
        assert_eq!(
            exception_address_offset(&dump[..85]),
            None,
            "stream cut off"
        );
        let mut not_a_dump = dump.clone();
        not_a_dump[0] = b'X';
        assert_eq!(exception_address_offset(&not_a_dump), None);
        let mut no_exception = dump.clone();
        no_exception[44] = 9;
        assert_eq!(exception_address_offset(&no_exception), None);
        let mut huge = dump.clone();
        huge[52..56].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(exception_address_offset(&huge), None, "offset overflow");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("d.dmp");
        let write = |bytes: &[u8], crash: &CrashSignal| {
            std::fs::write(&path, bytes).unwrap();
            let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            fix_exception_address(&mut file, bytes, crash).unwrap();
            drop(file);
            let out = std::fs::read(&path).unwrap();
            u64::from_le_bytes(out[80..88].try_into().unwrap())
        };
        let segv = CrashSignal {
            code: 11,
            subcode: 1,
            thread: 1,
            address: 0x10,
        };
        if cfg!(target_os = "linux") {
            assert_eq!(write(&dump, &segv), 0x10, "patched");
        }
        assert_eq!(
            write(&fake_minidump(0x20), &segv),
            0x20,
            "a recorded address is kept"
        );
        let abort = CrashSignal { code: 6, ..segv };
        assert_eq!(write(&dump, &abort), 0, "no address for an abort");
    }

    /// [`fake_minidump`] with a crashing thread and a thread names stream
    /// naming `names` (thread id, name).
    fn fake_minidump_with_threads(crashing: u32, names: &[(u32, &str)]) -> Vec<u8> {
        let mut b = fake_minidump(0x10);
        b[56..60].copy_from_slice(&crashing.to_le_bytes());
        // Entry 0 becomes the thread names stream, appended at the end.
        let list = b.len();
        let size = 4 + 12 * names.len();
        b[32..36].copy_from_slice(&24u32.to_le_bytes());
        b[36..40].copy_from_slice(&(size as u32).to_le_bytes());
        b[40..44].copy_from_slice(&(list as u32).to_le_bytes());
        b.extend_from_slice(&(names.len() as u32).to_le_bytes());
        b.resize(list + size, 0);
        for (i, (id, name)) in names.iter().enumerate() {
            let string = b.len() as u64;
            let units: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            b.extend_from_slice(&(units.len() as u32).to_le_bytes());
            b.extend_from_slice(&units);
            b.extend_from_slice(&[0, 0]);
            let e = list + 4 + i * 12;
            b[e..e + 4].copy_from_slice(&id.to_le_bytes());
            b[e + 4..e + 12].copy_from_slice(&string.to_le_bytes());
        }
        b
    }

    #[test]
    fn reads_the_crashing_thread_from_the_minidump() {
        let dump = fake_minidump_with_threads(6659, &[(5, "worker"), (6659, "main")]);
        assert_eq!(dump_crashing_thread(&dump), Some(6659));
        assert_eq!(dump_thread_name(&dump, 6659).as_deref(), Some("main"));
        assert_eq!(dump_thread_name(&dump, 5).as_deref(), Some("worker"));
        assert_eq!(dump_thread_name(&dump, 7), None, "unknown thread");
        let unnamed = fake_minidump_with_threads(3, &[(3, "")]);
        assert_eq!(dump_thread_name(&unnamed, 3), None, "empty name");
        assert_eq!(dump_thread_name(&fake_minidump(0), 0), None, "no stream");
        assert_eq!(dump_crashing_thread(b"MDMP"), None, "truncated");
        // A name pointing outside the dump, or a count larger than the stream.
        let mut bad = dump.clone();
        let entry = fake_minidump(0).len() + 4 + 12;
        bad[entry + 4..entry + 12].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(dump_thread_name(&bad, 6659), None);
        let mut bad = dump.clone();
        let list = fake_minidump(0).len();
        bad[list..list + 4].copy_from_slice(&1000u32.to_le_bytes());
        assert_eq!(dump_thread_name(&bad, 6659).as_deref(), Some("main"));
        let long = "x".repeat(300);
        let dump = fake_minidump_with_threads(1, &[(1, &long)]);
        assert_eq!(dump_thread_name(&dump, 1).map(|n| n.len()), Some(64));

        // The report names the thread the way the dump does.
        let dir = tempfile::tempdir().unwrap();
        let handler = MonitorHandler::new(args(dir.path()));
        handler.on_message(MSG_CRASH, crash_bytes(11, 1, 0, 0x10));
        let (mut file, part) = handler.create_minidump_file().unwrap();
        let dump = fake_minidump_with_threads(6659, &[(6659, "main")]);
        file.write_all(&dump).unwrap();
        handler.on_minidump_created(Ok(MinidumpBinary {
            file,
            path: part,
            contents: Some(dump),
        }));
        let text =
            std::fs::read_to_string(&reports(&dir.path().join("crashes"), "txt")[0]).unwrap();
        assert!(
            text.contains("Thread:         main (thread id 6659)"),
            "{text}"
        );

        // A writer that returns no bytes (Windows' `MiniDumpWriteDump`
        // writes straight into the file): the dump is read back from there.
        let dir = tempfile::tempdir().unwrap();
        let handler = MonitorHandler::new(args(dir.path()));
        handler.on_message(MSG_CRASH, crash_bytes(11, 1, 0, 0x10));
        let (mut file, part) = handler.create_minidump_file().unwrap();
        file.write_all(&fake_minidump_with_threads(7720, &[(7720, "main")]))
            .unwrap();
        handler.on_minidump_created(Ok(MinidumpBinary {
            file,
            path: part,
            contents: None,
        }));
        let text =
            std::fs::read_to_string(&reports(&dir.path().join("crashes"), "txt")[0]).unwrap();
        assert!(
            text.contains("Thread:         main (thread id 7720)"),
            "{text}"
        );
    }

    /// [`fake_minidump`] whose exception record is a Windows exception
    /// `code` with `parameters` (`ExceptionInformation`).
    fn fake_windows_minidump(code: u32, parameters: &[u64]) -> Vec<u8> {
        let mut b = fake_minidump(0x7ff6_1234_5678);
        b[56 + 8..56 + 12].copy_from_slice(&code.to_le_bytes());
        let count = u32::try_from(parameters.len()).unwrap();
        b[56 + 32..56 + 36].copy_from_slice(&count.to_le_bytes());
        for (i, p) in parameters.iter().enumerate() {
            b[56 + 40 + i * 8..56 + 48 + i * 8].copy_from_slice(&p.to_le_bytes());
        }
        b
    }

    #[test]
    fn reads_the_windows_fault_address_from_the_minidump() {
        // A write (1) to 0x10: the address is the second parameter, not
        // the faulting instruction in `ExceptionAddress`.
        let dump = fake_windows_minidump(WINDOWS_ACCESS_VIOLATION, &[1, 0x10]);
        assert_eq!(dump_fault_address(&dump), Some(0x10));
        let dump = fake_windows_minidump(WINDOWS_IN_PAGE_ERROR, &[0, 0xdead_0000, 0xC000_009C]);
        assert_eq!(dump_fault_address(&dump), Some(0xdead_0000));
        // Other exceptions, missing parameters and malformed dumps: none.
        let breakpoint = fake_windows_minidump(0x8000_0003, &[1, 0x10]);
        assert_eq!(dump_fault_address(&breakpoint), None);
        let short = fake_windows_minidump(WINDOWS_ACCESS_VIOLATION, &[1]);
        assert_eq!(dump_fault_address(&short), None);
        let full = fake_windows_minidump(WINDOWS_ACCESS_VIOLATION, &[1, 0x10]);
        assert_eq!(dump_fault_address(&full[..56 + 50]), None, "cut off");
        assert_eq!(dump_fault_address(&fake_minidump(0)), None, "code 0");
        assert_eq!(dump_fault_address(b"MDMP"), None);

        // On Windows the report names the address of the access.
        let dir = tempfile::tempdir().unwrap();
        let handler = MonitorHandler::new(args(dir.path()));
        handler.on_message(MSG_CRASH, crash_bytes(WINDOWS_ACCESS_VIOLATION, 0, 8408, 0));
        let (mut file, part) = handler.create_minidump_file().unwrap();
        let dump = fake_windows_minidump(WINDOWS_ACCESS_VIOLATION, &[1, 0x10]);
        file.write_all(&dump).unwrap();
        handler.on_minidump_created(Ok(MinidumpBinary {
            file,
            path: part,
            contents: Some(dump),
        }));
        let text =
            std::fs::read_to_string(&reports(&dir.path().join("crashes"), "txt")[0]).unwrap();
        if cfg!(target_os = "windows") {
            assert!(
                text.contains(
                    "Native crash: EXCEPTION_ACCESS_VIOLATION (invalid memory access) at address 0x10"
                ),
                "{text}"
            );
        } else {
            // Elsewhere the code is not a crash code and has no address.
            assert!(!text.contains("at address"), "{text}");
        }
    }

    #[test]
    fn failed_minidump_still_reports() {
        let dir = tempfile::tempdir().unwrap();
        let handler = MonitorHandler::new(args(dir.path()));
        handler.on_message(MSG_CRASH, crash_bytes(11, 1, 5, 0x10));
        let (_file, part) = handler.create_minidump_file().unwrap();
        let action = handler.on_minidump_created(Err(minidumper::Error::UnknownClientPid));
        assert!(action == LoopAction::Exit);
        assert!(!part.exists(), "temporary removed");
        let crashes = dir.path().join("crashes");
        assert!(reports(&crashes, "dmp").is_empty());
        let text = std::fs::read_to_string(&reports(&crashes, "txt")[0]).unwrap();
        assert!(text.contains("The minidump could not be written"), "{text}");
        assert!(!text.contains("Minidump:"), "{text}");
        assert!(text.contains("GPU:            none"), "{text}");
    }

    #[test]
    fn disconnect_reports_an_announced_crash_once() {
        let dir = tempfile::tempdir().unwrap();
        let handler = MonitorHandler::new(args(dir.path()));
        // Another connection is still open: keep running.
        assert!(handler.on_client_disconnected(1) == LoopAction::Continue);
        // A normal exit: nothing to report.
        assert!(handler.on_client_disconnected(0) == LoopAction::Exit);
        let crashes = dir.path().join("crashes");
        assert!(reports(&crashes, "txt").is_empty());
        // A crash announced, then the game vanished mid-dump.
        handler.on_message(MSG_CRASH, crash_bytes(11, 1, 5, 0x10));
        let (_file, part) = handler.create_minidump_file().unwrap();
        assert!(handler.on_client_disconnected(0) == LoopAction::Exit);
        assert!(!part.exists());
        let text = std::fs::read_to_string(&reports(&crashes, "txt")[0]).unwrap();
        assert!(
            text.contains("the game ended before it was written"),
            "{text}"
        );
        assert!(handler.on_client_disconnected(0) == LoopAction::Exit);
        assert_eq!(reports(&crashes, "txt").len(), 1, "reported once");
    }
}
