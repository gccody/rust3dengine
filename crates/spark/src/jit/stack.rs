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
//! * the thread's stack bounds come from the platform
//!   (`pthread_getattr_np` on Linux and Android,
//!   `pthread_get_stackaddr_np` on Apple platforms,
//!   `GetCurrentThreadStackLimits` on Windows), once per thread;
//! * the floor is [`NATIVE_STACK`] below the entry point, but never less
//!   than [`RESERVE`] above the end of the stack; with less than
//!   [`RESERVE`] + [`MIN_NATIVE`] left at the entry point, machine code is
//!   not entered at all (the interpreter runs the call);
//! * nothing is compiled with less than [`COMPILE_RESERVE`] left;
//! * without known bounds (other platforms) the allowance shrinks to
//!   [`FALLBACK_NATIVE`] and native calls never compile.
//!
//! [`RESERVE`] covers one native frame (bounded by the IR budget of a
//! function, `translate::MAX_IR`) plus a helper call (host functions run
//! there; the interpreter would run them at a shallower depth, but with
//! the same Rust frames below them).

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

thread_local! {
    /// Lowest usable address of this thread's stack (0: not looked up
    /// yet, 1: unknown).
    static STACK_LOW: Cell<usize> = const { Cell::new(0) };
}

/// Lowest usable address of the current thread's stack, if known.
pub(super) fn stack_low() -> Option<usize> {
    let low = STACK_LOW.with(|c| {
        if c.get() == 0 {
            c.set(query_low().unwrap_or(1));
        }
        c.get()
    });
    (low > 1).then_some(low)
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
    match stack_low() {
        Some(low) => {
            let left = sp.checked_sub(low)?;
            if left < RESERVE + MIN_NATIVE {
                return None;
            }
            Some(sp.saturating_sub(NATIVE_STACK).max(low + RESERVE))
        }
        None => Some(sp.saturating_sub(FALLBACK_NATIVE)),
    }
}

/// Whether code at stack pointer `sp` may compile a function: with
/// [`COMPILE_RESERVE`] left, or, if the bounds are unknown, only from the
/// interpreter (`native`: from machine code, whose depth is unknown).
pub(super) fn may_compile(sp: usize, native: bool) -> bool {
    match stack_low() {
        Some(low) => sp.saturating_sub(low) >= COMPILE_RESERVE,
        None => !native,
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn query_low() -> Option<usize> {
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
        (r == 0 && !addr.is_null() && size > 0).then_some(addr as usize)
    }
    .and_then(|low| plausible(low, here()))
}

#[cfg(target_vendor = "apple")]
fn query_low() -> Option<usize> {
    // SAFETY: both functions only read the calling thread's descriptor.
    let (high, size) = unsafe {
        let t = libc::pthread_self();
        (
            libc::pthread_get_stackaddr_np(t) as usize,
            libc::pthread_get_stacksize_np(t),
        )
    };
    high.checked_sub(size)
        .and_then(|low| plausible(low, here()))
}

#[cfg(windows)]
fn query_low() -> Option<usize> {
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
    (high > low)
        .then_some(low)
        .and_then(|l| plausible(l, here()))
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    windows
)))]
fn query_low() -> Option<usize> {
    None
}

/// `low` if the stack pointer `sp` is above it (the platform answered for
/// this thread's stack).
#[allow(dead_code)]
fn plausible(low: usize, sp: usize) -> Option<usize> {
    (low < sp).then_some(low)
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
        }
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
