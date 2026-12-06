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
    /// This thread's stack bounds (`None`: not looked up yet, or looked
    /// up from a foreign stack).
    static BOUNDS: Cell<Option<Bounds>> = const { Cell::new(None) };
}

/// The current thread's stack bounds, looked up once.
fn bounds() -> Bounds {
    bounds_from(here())
}

/// [`bounds`] looked up (if not cached yet) with the stack pointer at
/// `sp`. Only answers that hold for the whole thread are cached: known
/// bounds, and "the platform cannot tell".
fn bounds_from(sp: usize) -> Bounds {
    BOUNDS.with(|c| {
        if let Some(b) = c.get() {
            return b;
        }
        let b = match query() {
            None => Bounds::Unknown,
            Some((low, high)) => match plausible(low, high, sp) {
                Some((low, high)) => Bounds::Known { low, high },
                None => return Bounds::Foreign,
            },
        };
        c.set(Some(b));
        b
    })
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

    /// A first lookup from a foreign stack (a fiber, a signal stack) is
    /// not cached: the thread's own stack is still recognized afterwards.
    #[test]
    fn a_first_lookup_from_a_foreign_stack_is_not_cached() {
        std::thread::spawn(|| {
            let Some((low, _)) = query() else {
                return;
            };
            // A fresh thread: nothing cached yet.
            assert_eq!(bounds_from(low / 2), Bounds::Foreign);
            assert_eq!(BOUNDS.with(Cell::get), None);
            // Looked up again from the thread's own stack: known, cached.
            assert!(matches!(bounds(), Bounds::Known { .. }));
            assert!(floor(here()).is_some());
            assert!(matches!(bounds_from(low / 2), Bounds::Known { .. }));
            // A foreign stack pointer is still refused.
            assert!(floor(low / 2).is_none());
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
                if stack_low().is_some() {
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
