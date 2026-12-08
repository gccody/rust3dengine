//! How much native stack machine code may use.
//!
//! Native calls between compiled functions recurse on the machine stack,
//! and helpers, host functions, `print` handlers and the compiler itself
//! (a native call can compile its callee) run below the deepest native
//! frame. The interpreter needs none of that: its frames live in the VM's
//! register stack. So before machine code runs, the JIT works out a
//! *floor* — native calls leave machine code (a soft side exit) when the
//! stack pointer is below it — that keeps a fixed reserve between the
//! floor and the real end of the thread's stack:
//!
//! * the thread's stack bounds (both ends) come from the platform
//!   (`pthread_getattr_np` on Linux and Android,
//!   `pthread_get_stackaddr_np` on Apple platforms,
//!   `GetCurrentThreadStackLimits` on Windows), once per thread;
//! * if the stack pointer is not between them (code running on a stack
//!   the platform does not know about: a fiber, a coroutine, a signal
//!   stack), machine code is not entered and nothing is compiled;
//! * the floor is [`NATIVE_STACK`] below the entry point, but never less
//!   than [`RESERVE`] above the end of the stack; with less than
//!   [`RESERVE`] + [`MIN_NATIVE`] left at the entry point, machine code is
//!   not entered at all (the interpreter runs the call);
//! * nothing is compiled with less than [`COMPILE_RESERVE`] left;
//! * without known bounds (other platforms) the allowance shrinks to
//!   [`FALLBACK_NATIVE`] and native calls never compile.
//!
//! [`RESERVE`] covers the native frame that crosses the floor (at most
//! `translate::MAX_FRAME`, 64 KiB) plus the helper calls below it. Host
//! functions, `print` handlers and the compiler run there: a host function
//! called from machine code may run up to [`NATIVE_STACK`] plus one native
//! frame (320 KiB) deeper than the interpreter would have called it, and
//! always with at least [`RESERVE`] minus one native frame (192 KiB) of
//! stack left. Host functions that need more than that on a thread whose
//! stack is nearly used up must not be called from hot script code.
//!
//! On Linux the main thread's stack grows on demand, and `glibc` reports
//! its low end as the end of the mapping below it (when the stack size
//! limit is large) or as `limit` below its top. The kernel keeps a guard
//! gap (`stack_guard_gap`, 256 pages by default) between a growing stack
//! and the mapping below it, so the usable low end of the main thread's
//! stack is taken to be [`LINUX_GUARD_GAP_PAGES`] pages above the reported
//! one. Other threads have fixed stacks whose guard page lies below the
//! reported range.

use std::cell::Cell;

/// Most native stack machine code uses below its entry point.
pub(super) const NATIVE_STACK: usize = 256 << 10;

/// Stack kept free below the floor for the frame that crosses it and the
/// helpers it calls.
pub(super) const RESERVE: usize = 256 << 10;

/// Least native stack worth entering machine code for.
pub(super) const MIN_NATIVE: usize = 32 << 10;

/// Stack a native call needs left to compile its callee (Cranelift).
pub(super) const COMPILE_RESERVE: usize = 1 << 20;

/// Native stack one level of native calls may take without checking the
/// floor itself: functions whose frame (with return address and stack
/// arguments) fits, and leaf functions, rely on the depth budget
/// `jit::enter` computes; others check the floor in their prologue.
pub(super) const FRAME_UNIT: usize = 1 << LOG_FRAME_UNIT;

/// `log2(FRAME_UNIT)`.
pub(super) const LOG_FRAME_UNIT: u32 = 8;

/// Stack between `jit::enter`'s stack pointer and the entered function's
/// frame (the rest of `enter`'s frame and the host-entry wrapper's).
pub(super) const ENTRY_SLACK: usize = 1 << 10;

/// The native allowance when the thread's stack bounds are unknown.
pub(super) const FALLBACK_NATIVE: usize = 64 << 10;

/// Pages kept free above the reported low end of a Linux main thread's
/// stack: the kernel's default `stack_guard_gap`.
#[allow(dead_code)]
const LINUX_GUARD_GAP_PAGES: usize = 256;

/// What is known about the current thread's stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bounds {
    /// The platform cannot tell.
    Unknown,
    /// Usable addresses `low..high`.
    Known { low: usize, high: usize },
    /// The platform answered, but the stack pointer was not on the stack
    /// it described (a fiber, a coroutine or a signal stack): never
    /// cached, so a later lookup from the thread's own stack succeeds.
    Foreign,
}

thread_local! {
    /// What the platform reported for this thread's stack (`None`: not
    /// asked yet; `Some(None)`: it cannot tell). Asked once per thread:
    /// on Linux the main thread's answer comes from parsing
    /// `/proc/self/maps`, far too slow for every poll of the JIT.
    static REPORTED: Cell<Option<Option<(usize, usize)>>> = const { Cell::new(None) };
    /// Platform queries made by this thread (tests check there is one).
    #[cfg(test)]
    static QUERIES: Cell<u32> = const { Cell::new(0) };
}

/// On Windows the reported bounds are those of the running fiber, read
/// from the thread's environment block at no cost: they are asked again
/// whenever the stack pointer is not between the bounds reported before
/// (another fiber), instead of refusing that fiber for good.
const REPORT_FOLLOWS_FIBERS: bool = cfg!(windows);

/// The current thread's stack bounds, looked up once.
fn bounds() -> Bounds {
    bounds_from(here())
}

/// The platform's report for this thread, asked at most once (see
/// [`REPORTED`]), or again on a fiber where [`REPORT_FOLLOWS_FIBERS`].
fn reported(sp: usize) -> Option<(usize, usize)> {
    REPORTED.with(|c| {
        if let Some(r) = c.get()
            && !(REPORT_FOLLOWS_FIBERS
                && r.is_some_and(|(low, high)| plausible(low, high, sp).is_none()))
        {
            return r;
        }
        #[cfg(test)]
        QUERIES.with(|q| q.set(q.get() + 1));
        let r = query();
        c.set(Some(r));
        r
    })
}

/// [`bounds`] with the stack pointer at `sp`: the thread's reported
/// stack (asked once), and whether `sp` is on it. A stack pointer that
/// is not (a fiber, a coroutine or a signal stack the platform does not
/// report) is [`Bounds::Foreign`] for this lookup only: a later lookup
/// from the thread's own stack still finds it.
fn bounds_from(sp: usize) -> Bounds {
    match reported(sp) {
        None => Bounds::Unknown,
        Some((low, high)) => match plausible(low, high, sp) {
            Some((low, high)) => Bounds::Known { low, high },
            None => Bounds::Foreign,
        },
    }
}

/// What [`floor`] and [`may_compile`] work with at stack pointer `sp`.
enum Room {
    /// The bounds are unknown on this platform.
    Unknown,
    /// `sp` is not on the thread's known stack.
    Foreign,
    /// Bytes between `sp` and the usable low end.
    Left { low: usize, left: usize },
}

fn room(sp: usize) -> Room {
    match bounds() {
        Bounds::Unknown => Room::Unknown,
        Bounds::Known { low, high } if low < sp && sp < high => Room::Left {
            low,
            left: sp - low,
        },
        Bounds::Known { .. } | Bounds::Foreign => Room::Foreign,
    }
}

/// Lowest usable address of the current thread's stack, if known.
#[cfg(test)]
fn stack_low() -> Option<usize> {
    match bounds() {
        Bounds::Known { low, .. } => Some(low),
        Bounds::Unknown | Bounds::Foreign => None,
    }
}

/// The current stack pointer (approximately: the address of a local).
#[inline(always)]
pub(super) fn here() -> usize {
    let marker = 0u8;
    std::ptr::addr_of!(marker) as usize
}

/// The floor for machine code entered with the stack pointer at `sp`, or
/// `None` if there is too little stack left to enter it.
pub(super) fn floor(sp: usize) -> Option<usize> {
    match room(sp) {
        Room::Left { low, left } => {
            if left < RESERVE + MIN_NATIVE {
                return None;
            }
            Some(sp.saturating_sub(NATIVE_STACK).max(low + RESERVE))
        }
        Room::Foreign => None,
        Room::Unknown => Some(sp.saturating_sub(FALLBACK_NATIVE)),
    }
}

/// Whether code at stack pointer `sp` may compile a function: with
/// [`COMPILE_RESERVE`] left, or, if the bounds are unknown, only from the
/// interpreter (`native`: from machine code, whose depth is unknown).
pub(super) fn may_compile(sp: usize, native: bool) -> bool {
    match room(sp) {
        Room::Left { left, .. } => left >= COMPILE_RESERVE,
        Room::Foreign => false,
        Room::Unknown => !native,
    }
}

/// Whether code at stack pointer `sp` may run the interpreter nested
/// under machine code (`helpers::jit_call_interp`), which needs `need`
/// bytes itself on top of what entering machine code again needs. Never
/// where the bounds are unknown: each nested run may enter machine code
/// with a fresh allowance, so only known bounds keep the nesting finite.
pub(super) fn may_nest(sp: usize, need: usize) -> bool {
    match room(sp) {
        Room::Left { left, .. } => left >= RESERVE + MIN_NATIVE + need,
        Room::Foreign | Room::Unknown => false,
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn query() -> Option<(usize, usize)> {
    let mut attr = std::mem::MaybeUninit::<libc::pthread_attr_t>::uninit();
    // SAFETY: `pthread_getattr_np` initializes `attr` for the calling
    // thread when it returns 0 (and only then is it read or destroyed);
    // `pthread_attr_getstack` writes the two out-parameters, which are
    // valid locals. The attribute object is destroyed exactly once.
    unsafe {
        if libc::pthread_getattr_np(libc::pthread_self(), attr.as_mut_ptr()) != 0 {
            return None;
        }
        let mut addr: *mut libc::c_void = std::ptr::null_mut();
        let mut size: libc::size_t = 0;
        let r = libc::pthread_attr_getstack(attr.as_ptr(), &raw mut addr, &raw mut size);
        libc::pthread_attr_destroy(attr.as_mut_ptr());
        (r == 0 && !addr.is_null() && size > 0).then_some((addr as usize, size))
    }
    .and_then(|(low, size)| {
        let high = low.checked_add(size)?;
        // The main thread (its id is the process id): keep clear of the
        // kernel's guard gap below its growable stack.
        // SAFETY: both calls only return ids of the calling process and
        // thread.
        let main = unsafe { libc::getpid() == libc::gettid() };
        // SAFETY: `sysconf` only reads a system constant.
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
        Some((usable_low(low, main, page)?, high))
    })
}

/// The usable low end of a stack reported to start at `low`: the main
/// thread's keeps the kernel's guard gap of [`LINUX_GUARD_GAP_PAGES`]
/// pages of `page` bytes clear.
#[allow(dead_code)]
fn usable_low(low: usize, main: bool, page: usize) -> Option<usize> {
    if main {
        low.checked_add(LINUX_GUARD_GAP_PAGES.checked_mul(page)?)
    } else {
        Some(low)
    }
}

#[cfg(target_vendor = "apple")]
fn query() -> Option<(usize, usize)> {
    // SAFETY: both functions only read the calling thread's descriptor.
    let (high, size) = unsafe {
        let t = libc::pthread_self();
        (
            libc::pthread_get_stackaddr_np(t) as usize,
            libc::pthread_get_stacksize_np(t),
        )
    };
    high.checked_sub(size).map(|low| (low, high))
}

#[cfg(windows)]
fn query() -> Option<(usize, usize)> {
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: the function writes the two out-parameters, valid locals.
    unsafe {
        windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits(
            &raw mut low,
            &raw mut high,
        );
    }
    // The lowest pages are the guard region the stack grows into; keep
    // clear of them (the reserve is far larger anyway).
    (high > low).then_some((low, high))
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    windows
)))]
fn query() -> Option<(usize, usize)> {
    None
}

/// `(low, high)` if the stack pointer `sp` is between them (the platform
/// answered for this thread's stack).
fn plausible(low: usize, high: usize, sp: usize) -> Option<(usize, usize)> {
    (low < sp && sp < high).then_some((low, high))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stack_bounds_of_this_platform_are_known() {
        if cfg!(any(
            target_os = "linux",
            target_os = "android",
            target_vendor = "apple",
            windows
        )) {
            let low = stack_low().expect("stack bounds should be known here");
            assert!(low < here());
            let Bounds::Known { high, .. } = bounds() else {
                panic!("bounds unknown");
            };
            assert!(here() < high);
        }
    }

    /// A stack pointer outside the thread's known stack (as on a fiber or
    /// signal stack): machine code is not entered and nothing compiles.
    #[test]
    fn foreign_stacks_are_not_used() {
        let Bounds::Known { low, high } = bounds() else {
            return;
        };
        for sp in [low / 2, low.saturating_sub(4 << 20), high + (1 << 20)] {
            assert!(floor(sp).is_none(), "{sp:#x}");
            assert!(!may_compile(sp, false), "{sp:#x}");
            assert!(!may_compile(sp, true), "{sp:#x}");
        }
        assert!(floor(here()).is_some());
    }

    /// A first lookup from a foreign stack (a fiber, a signal stack) does
    /// not disable machine code for the thread: its own stack is still
    /// recognized afterwards. And the platform is asked once, however
    /// often the foreign stack polls (on Linux's main thread every query
    /// parses `/proc/self/maps`).
    #[test]
    fn a_first_lookup_from_a_foreign_stack_is_not_cached() {
        std::thread::spawn(|| {
            let Some((low, _)) = query() else {
                return;
            };
            // A fresh thread: nothing asked yet.
            assert_eq!(QUERIES.with(Cell::get), 0);
            assert_eq!(bounds_from(low / 2), Bounds::Foreign);
            for _ in 0..1000 {
                assert_eq!(bounds_from(low / 2), Bounds::Foreign);
                assert!(floor(low / 2).is_none());
                assert!(!may_compile(low / 2, false));
            }
            // Looked up again from the thread's own stack: known.
            assert!(matches!(bounds(), Bounds::Known { .. }));
            assert!(floor(here()).is_some());
            // A foreign stack pointer is still refused.
            assert!(floor(low / 2).is_none());
            if !REPORT_FOLLOWS_FIBERS {
                assert_eq!(QUERIES.with(Cell::get), 1);
            }
        })
        .join()
        .unwrap();
    }

    /// The main thread's usable low end keeps the kernel's guard gap
    /// above the low end `glibc` reports; other threads' do not move.
    #[test]
    fn the_main_thread_keeps_the_guard_gap() {
        assert_eq!(
            usable_low(0x10_0000, true, 4096),
            Some(0x10_0000 + (1 << 20))
        );
        assert_eq!(
            usable_low(0x10_0000, true, 65536),
            Some(0x10_0000 + (16 << 20))
        );
        assert_eq!(usable_low(0x10_0000, false, 4096), Some(0x10_0000));
        assert_eq!(usable_low(usize::MAX - 10, true, 4096), None);
    }

    #[test]
    fn small_stacks_get_no_native_allowance() {
        let t = std::thread::Builder::new()
            .stack_size(RESERVE + MIN_NATIVE / 2)
            .spawn(|| {
                // Windows rounds a thread's stack up (to 64 KiB): judged by
                // what the thread got, not what it asked for.
                if let Some(low) = stack_low()
                    && here() - low < RESERVE + MIN_NATIVE
                {
                    assert!(floor(here()).is_none());
                    assert!(!may_compile(here(), false));
                }
            })
            .unwrap();
        t.join().unwrap();
        let t = std::thread::Builder::new()
            .stack_size(4 << 20)
            .spawn(|| {
                let sp = here();
                if let Some(low) = stack_low() {
                    let f = floor(sp).unwrap();
                    assert!(f >= low + RESERVE && f < sp && sp - f <= NATIVE_STACK);
                    assert!(may_compile(sp, true));
                }
            })
            .unwrap();
        t.join().unwrap();
    }
}
