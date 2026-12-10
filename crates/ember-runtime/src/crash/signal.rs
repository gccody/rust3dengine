//! The crash handler inside the game process: the engine's only code that
//! runs in a signal (Linux), exception-filter (Windows) or exception-port
//! (macOS) context.
//!
//! [`attach`] installs [`crash_handler`]'s handler with a callback that
//! hands the crash to the out-of-process monitor ([`super::monitor`]) and
//! returns. Everything difficult — reading the crashed process's threads and
//! memory, writing the minidump, writing the text report — happens in the
//! monitor, because the crashed process may have a corrupted heap, a held
//! allocator lock or an overflowed stack.
//!
//! This is one of the engine's few `unsafe` modules (listed in AGENTS.md).
//! `crash_handler::make_crash_event` is an `unsafe fn` because the callback
//! runs in that compromised context, and it is up to the caller to keep the
//! callback async-signal-safe. [`on_crash`] therefore does only this:
//!
//! * reads a `&'static` [`minidumper::Client`] (set once, before the
//!   handler is installed; no lock, no lazy initialisation);
//! * fills a fixed-size byte array on the stack with the signal or exception
//!   code, the crashing thread and the fault address;
//! * sends it and the crash context over the already connected socket
//!   (`sendmsg` with stack-allocated `iovec`s and no ancillary data, so the
//!   `uds` crate allocates nothing) and waits for the monitor's
//!   acknowledgement (`recv` into a stack buffer).
//!
//! No allocation, no formatting, no logging, no locks of ours, no panics
//! (all results are ignored). `send`, `sendmsg` and `recv` are on POSIX's
//! list of async-signal-safe functions.
//!
//! [`fault`] is the deliberate crash behind the player's hidden
//! `--ember-crash-test` flag, which the integration tests use to prove that
//! a real fault produces a minidump.
#![allow(unsafe_code)]

use crash_handler::{CrashContext, CrashEventResult, CrashHandler};
use minidumper::Client;

/// Size of the crash message [`on_crash`] sends before the dump request.
pub(super) const CRASH_MESSAGE_LEN: usize = 24;

/// Installs the crash handler. `client` is connected to the monitor whose
/// process id is `monitor_pid` (on Linux, the only process the crashed game
/// then allows to `ptrace` it, as Yama's `ptrace_scope = 1` requires).
pub(super) fn attach(
    client: &'static Client,
    monitor_pid: u32,
) -> Result<CrashHandler, crash_handler::Error> {
    // SAFETY: `make_crash_event` requires the callback to be safe to run in
    // a signal handler / exception filter of a possibly corrupted process.
    // `on_crash` only reads the `'static` client and stack memory and makes
    // the system calls listed in the module docs (no allocation, locks,
    // formatting or panics), which is async-signal-safe.
    let event = unsafe { crash_handler::make_crash_event(move |cx| on_crash(client, cx)) };
    // Keep the MinGW stand-in for `_invoke_watson` (below) in the link: a
    // linker scans this crate's archive before `crash-handler`'s, so the
    // object defining it must already be pulled in by a real reference.
    #[cfg(all(windows, target_env = "gnu"))]
    std::hint::black_box(_invoke_watson as extern "C" fn() -> !);
    let handler = CrashHandler::attach(event)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    handler.set_ptracer(Some(monitor_pid));
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = monitor_pid;
    Ok(handler)
}

/// The CRT's last-resort exit for invalid parameters, which
/// `crash-handler`'s invalid-parameter handler calls when no earlier
/// handler exists. The Universal CRT of MSVC builds exports it; MinGW-w64's
/// `msvcrt` import library does not, so without this definition every
/// `x86_64-pc-windows-gnu` program that links `crash-handler` (the player,
/// the editor, `ember-ctl`) fails to link with "undefined reference to
/// `_invoke_watson`". Like the CRT's own it ends the process at once with
/// a fail-fast (`std::process::abort` is `__fastfail` on Windows), which no
/// handler intercepts.
#[cfg(all(windows, target_env = "gnu"))]
#[unsafe(no_mangle)]
pub extern "C" fn _invoke_watson() -> ! {
    std::process::abort()
}

/// The crash callback (see the module docs for what it may do).
fn on_crash(client: &Client, cx: &CrashContext) -> CrashEventResult {
    let message = crash_message(cx);
    let _ = client.send_message(super::monitor::MSG_CRASH, message);
    // macOS delivers the dump request over a mach port, not the socket the
    // message went through: a ping round trip makes sure the monitor read
    // the message first.
    #[cfg(target_os = "macos")]
    let _ = client.ping();
    let dumped = client.request_dump(cx).is_ok();
    // On Linux, hand the signal on to the handlers installed before ours
    // (Rust's stack-overflow reporter prints its message, then the default
    // action ends the process). On Windows, a written dump ends the process
    // without the system's error reporting dialog. On macOS the answer only
    // decides how the kernel continues: `crash-handler` restores the
    // previous exception ports either way, so the faulting thread faults
    // again (or `abort` goes on) and the system's crash reporter also
    // writes its `.ips` report before the process ends.
    if cfg!(any(target_os = "linux", target_os = "android")) {
        CrashEventResult::Handled(false)
    } else {
        CrashEventResult::Handled(dumped)
    }
}

/// The crash message: signal or exception code (`u32`), sub-code (`i32`:
/// `si_code` on Linux), crashing thread id (`u32`), 4 bytes of padding and
/// the fault address (`u64`), native-endian (the monitor is the same
/// binary on the same machine). See `monitor::CrashSignal::decode`.
fn crash_message(cx: &CrashContext) -> [u8; CRASH_MESSAGE_LEN] {
    let (code, subcode, thread, address) = crash_fields(cx);
    let mut out = [0u8; CRASH_MESSAGE_LEN];
    out[0..4].copy_from_slice(&code.to_ne_bytes());
    out[4..8].copy_from_slice(&subcode.to_ne_bytes());
    out[8..12].copy_from_slice(&thread.to_ne_bytes());
    out[16..24].copy_from_slice(&address.to_ne_bytes());
    out
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn crash_fields(cx: &CrashContext) -> (u32, i32, u32, u64) {
    let info = &cx.siginfo;
    // `crash-handler` 0.8 copies the kernel's `siginfo_t` bytes into this
    // `signalfd_siginfo` unchanged, so `ssi_addr` does not hold `si_addr`:
    // the fault address sits where `siginfo_t` keeps it, at byte 16 on
    // 64-bit targets (`ssi_uid`, `ssi_fd`) and byte 12 on 32-bit ones
    // (`ssi_pid`). A `ssi_addr` set by a fixed version wins.
    #[cfg(target_pointer_width = "64")]
    let raw = {
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&info.ssi_uid.to_ne_bytes());
        bytes[4..].copy_from_slice(&info.ssi_fd.to_ne_bytes());
        u64::from_ne_bytes(bytes)
    };
    #[cfg(not(target_pointer_width = "64"))]
    let raw = u64::from(info.ssi_pid);
    let address = if info.ssi_addr != 0 {
        info.ssi_addr
    } else {
        raw
    };
    (info.ssi_signo, info.ssi_code, cx.tid as u32, address)
}

#[cfg(target_os = "windows")]
fn crash_fields(cx: &CrashContext) -> (u32, i32, u32, u64) {
    (cx.exception_code as u32, 0, cx.thread_id, 0)
}

/// macOS: the exception type, its code and subcode. No thread: the
/// context names the crashing thread by a port name of this process, which
/// means nothing elsewhere; the monitor takes the thread from the minidump.
#[cfg(target_os = "macos")]
fn crash_fields(cx: &CrashContext) -> (u32, i32, u32, u64) {
    match &cx.exception {
        Some(e) => (e.kind, e.code as i32, 0, e.subcode.unwrap_or_default()),
        None => (0, 0, 0, 0),
    }
}

/// Crashes this process with a real invalid memory access (a segmentation
/// fault on Unix, an access violation on Windows), for testing the crash
/// handler. Never returns.
pub(super) fn fault() -> ! {
    // An address in the never-mapped first page: non-null and aligned, so
    // the store is emitted as written and faults in the hardware.
    let address = std::ptr::without_provenance_mut::<u8>(16);
    // SAFETY: not safe, on purpose: this store faults, and the crash handler
    // (or the default action) ends the process. Nothing runs after it.
    unsafe { address.write_volatile(1) };
    // Unreachable unless the page is mapped (it never is on supported
    // systems); end the process anyway.
    std::process::abort()
}
