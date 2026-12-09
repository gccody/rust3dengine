// Modified for Ember: see third_party/README.md.
use self::velocity_solver::VelocitySolver;
use crate::alloc_prelude::*;

use contact_constraint::*;
pub(crate) use joint_constraint::MotorParameters;
pub use joint_constraint::*;
use solver_body::SolverVel;

mod categorization;
mod contact_constraint;
mod interaction_groups;
mod joint_constraint;
pub(crate) mod manifold_store;
mod soft_constraint;
pub(crate) use soft_constraint::soft_element_constraint::symmetric_eigen;
#[cfg(feature = "fem")]
pub(crate) mod soft_fem;
mod solver_body;
pub(crate) mod solver_contact_graph;
mod staged_island_solver;
pub(crate) use staged_island_solver::StagedIslandSolver;
mod velocity_solver;

// TODO: SAFETY: restrict with bytemuck::Zeroable to make this safe.
/// Sets `buffer` to exactly `len` elements while REUSING the existing content:
/// surviving elements keep their stale-but-initialized bytes from the previous
/// step (only growth is zero-filled). Callers must overwrite, at generation
/// time, every field that is later read — the contact `generate` paths do
/// (including explicit accumulator zeroing). This removes the per-step
/// O(constraint-arena) memset that [`reset_buffer`] pays.
///
/// # Safety
/// Same contract as [`reset_buffer`] for the grown region; `T` must be plain
/// old data (no drop, any bit pattern valid).
pub unsafe fn reset_buffer_reusing<T>(buffer: &mut Vec<T>, len: usize) {
    if len <= buffer.len() {
        buffer.truncate(len);
    } else {
        let old_len = buffer.len();
        buffer.reserve(len - old_len);
        unsafe {
            let grown = buffer.as_mut_ptr().add(old_len);
            zero_fill(grown as *mut u8, (len - old_len) * core::mem::size_of::<T>());
            buffer.set_len(len);
        }
    }
}

/// Ember: zeroes `bytes` bytes at `ptr`, on the thread pool when there are many. The
/// first step of a pile-up grows the contact constraint buffers from nothing to ~100 MB,
/// and the fill (page faults included) took ~30 ms on one thread.
///
/// # Safety
/// `ptr..ptr + bytes` must be valid for writes and not accessed concurrently.
unsafe fn zero_fill(ptr: *mut u8, bytes: usize) {
    #[cfg(feature = "parallel")]
    {
        const BLOCK: usize = 1 << 18;
        if bytes >= 16 * BLOCK && rayon::current_num_threads() > 1 {
            use rayon::prelude::*;
            let base = crate::utils::SyncPtr(ptr);
            (0..bytes.div_ceil(BLOCK)).into_par_iter().for_each(|block| {
                let start = block * BLOCK;
                // SAFETY: the blocks are disjoint and within the caller's range.
                unsafe { base.add(start).write_bytes(0, BLOCK.min(bytes - start)) };
            });
            return;
        }
    }
    // SAFETY: the caller's contract.
    unsafe { ptr.write_bytes(0, bytes) };
}

pub unsafe fn reset_buffer<T>(buffer: &mut Vec<T>, len: usize) {
    buffer.clear();
    buffer.reserve(len);

    unsafe {
        // NOTE: writing zeros is faster than u8::MAX.
        buffer.as_mut_ptr().write_bytes(0, len);
        buffer.set_len(len);
    }
}
