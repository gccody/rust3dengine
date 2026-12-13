//! Shared vertex and index buffers for rigid meshes.
//!
//! A level is mostly unique meshes, and instancing cannot merge them: every visible mesh is
//! one draw in the depth prepass, the forward pass and each shadow view that sees it. With
//! a vertex and an index buffer per mesh, each of those draws also rebinds both buffers,
//! and wgpu validates and translates all three commands when the frame is finished, so
//! the bindings cost as much as the draws. (Godot's TPS demo level: 1,150 meshes, 3,400
//! draws a frame.)
//!
//! Rigid meshes therefore live in **pages**: a vertex buffer and an index buffer each
//! mesh takes a range of (`base_vertex`, `first_index`). Draws of meshes on the same page
//! bind it once per pass. Pages start small (a few cubes do not reserve megabytes) and
//! each new page doubles the last, up to [`MAX_PAGE_VERTICES`]; a mesh larger than that gets
//! a page of its own. Freed ranges are reused (first fit, neighbours merged) and a page
//! with nothing left in it is released, except the newest.
//!
//! Each page also holds a [`SlimVertex`] copy of its vertices at the same positions, the
//! stream the depth prepass and shadow casters of opaque rigid meshes read (a third of the
//! bytes per vertex; see `SlimVertex`).
//!
//! Deformed meshes keep their own buffers: their skin stream and morph deltas are indexed
//! from vertex 0, and a `base_vertex` would shift those reads too.

use crate::mesh::{SlimVertex, Vertex};

/// Vertices of the first page (4 MiB).
const FIRST_PAGE_VERTICES: u32 = 1 << 16;
/// Largest page grown by doubling (64 MiB of vertices).
const MAX_PAGE_VERTICES: u32 = 1 << 20;
/// Indices per vertex reserved in a page (three per vertex covers typical meshes; a page
/// that runs out of either opens the next one).
const INDICES_PER_VERTEX: u32 = 3;

/// Where a pooled mesh lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PoolSlot {
    /// Page index (see [`MeshPool::page`]).
    pub page: u32,
    /// First vertex of the mesh in the page (the draws' `base_vertex`).
    pub base_vertex: u32,
    pub vertex_count: u32,
    /// First index of the mesh in the page.
    pub first_index: u32,
    pub index_count: u32,
}

/// First-fit allocator of ranges in `0..capacity`.
#[derive(Debug)]
struct Ranges {
    capacity: u32,
    /// Free ranges `(start, length)`, sorted by start, never adjacent.
    free: Vec<(u32, u32)>,
}

impl Ranges {
    fn new(capacity: u32) -> Self {
        Self {
            capacity,
            free: if capacity > 0 {
                vec![(0, capacity)]
            } else {
                Vec::new()
            },
        }
    }

    /// Takes `len` units (`len > 0`), returning the start.
    fn alloc(&mut self, len: u32) -> Option<u32> {
        let i = self.free.iter().position(|&(_, l)| l >= len)?;
        let (start, l) = self.free[i];
        if l == len {
            self.free.remove(i);
        } else {
            self.free[i] = (start + len, l - len);
        }
        Some(start)
    }

    /// Returns a range taken with [`Self::alloc`].
    fn release(&mut self, start: u32, len: u32) {
        if len == 0 {
            return;
        }
        let i = self.free.partition_point(|&(s, _)| s < start);
        self.free.insert(i, (start, len));
        // Merge with the next range, then with the previous one.
        if i + 1 < self.free.len() && start + len == self.free[i + 1].0 {
            self.free[i].1 += self.free[i + 1].1;
            self.free.remove(i + 1);
        }
        if i > 0 && self.free[i - 1].0 + self.free[i - 1].1 == start {
            self.free[i - 1].1 += self.free[i].1;
            self.free.remove(i);
        }
    }

    fn is_empty(&self) -> bool {
        self.free.len() == 1 && self.free[0] == (0, self.capacity) || self.capacity == 0
    }
}

/// One vertex buffer and one index buffer shared by many meshes.
#[derive(Debug)]
pub(crate) struct Page {
    pub vertex: wgpu::Buffer,
    /// The [`SlimVertex`] copies of `vertex`, at the same vertex positions.
    pub slim: wgpu::Buffer,
    pub index: wgpu::Buffer,
    vertices: Ranges,
    indices: Ranges,
}

/// The pages of rigid mesh geometry.
#[derive(Debug, Default)]
pub(crate) struct MeshPool {
    pages: Vec<Option<Page>>,
    /// Vertex capacity of the most recently opened page.
    last_vertices: u32,
}

impl MeshPool {
    /// The page a slot refers to (`None` once released; slots of live meshes keep theirs).
    pub(crate) fn page(&self, page: u32) -> Option<&Page> {
        self.pages.get(page as usize)?.as_ref()
    }

    /// Reserves room for `vertices` vertices and `indices` indices (both non-zero and
    /// within the device's buffer size), opening a page when none has room.
    pub(crate) fn alloc(
        &mut self,
        device: &wgpu::Device,
        vertices: u32,
        indices: u32,
    ) -> Option<PoolSlot> {
        for (i, page) in self.pages.iter_mut().enumerate() {
            let Some(page) = page else { continue };
            if let Some(slot) = Self::alloc_in(page, i as u32, vertices, indices) {
                return Some(slot);
            }
        }
        let max_bytes = device.limits().max_buffer_size;
        let vertex_size = size_of::<Vertex>() as u64;
        let grown = if self.last_vertices == 0 {
            FIRST_PAGE_VERTICES
        } else {
            self.last_vertices.saturating_mul(2).min(MAX_PAGE_VERTICES)
        };
        let page_vertices = (u64::from(grown.max(vertices)))
            .min(max_bytes / vertex_size)
            .max(u64::from(vertices)) as u32;
        let page_indices = (u64::from(page_vertices) * u64::from(INDICES_PER_VERTEX))
            .min(max_bytes / 4)
            .max(u64::from(indices)) as u32;
        if u64::from(page_vertices) * vertex_size > max_bytes
            || u64::from(page_indices) * 4 > max_bytes
        {
            return None;
        }
        self.last_vertices = page_vertices;
        let mut page = Page {
            vertex: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mesh pool vertices"),
                size: u64::from(page_vertices) * vertex_size,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            slim: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mesh pool slim vertices"),
                size: u64::from(page_vertices) * SlimVertex::STRIDE,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            index: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mesh pool indices"),
                size: u64::from(page_indices) * 4,
                // COPY_SRC: read back once to build a wireframe edge list.
                usage: wgpu::BufferUsages::INDEX
                    | wgpu::BufferUsages::COPY_DST
                    | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            vertices: Ranges::new(page_vertices),
            indices: Ranges::new(page_indices),
        };
        let index = match self.pages.iter().position(Option::is_none) {
            Some(free) => free,
            None => {
                self.pages.push(None);
                self.pages.len() - 1
            }
        };
        let slot = Self::alloc_in(&mut page, index as u32, vertices, indices)?;
        self.pages[index] = Some(page);
        Some(slot)
    }

    fn alloc_in(page: &mut Page, index: u32, vertices: u32, indices: u32) -> Option<PoolSlot> {
        let base_vertex = page.vertices.alloc(vertices)?;
        let Some(first_index) = page.indices.alloc(indices) else {
            page.vertices.release(base_vertex, vertices);
            return None;
        };
        Some(PoolSlot {
            page: index,
            base_vertex,
            vertex_count: vertices,
            first_index,
            index_count: indices,
        })
    }

    /// Returns a slot's ranges. A page left empty is released unless it is the newest
    /// (the next meshes will fill it).
    pub(crate) fn free(&mut self, slot: PoolSlot) {
        let newest = self
            .pages
            .iter()
            .rposition(Option::is_some)
            .is_some_and(|i| i == slot.page as usize);
        let Some(Some(page)) = self.pages.get_mut(slot.page as usize) else {
            return;
        };
        page.vertices.release(slot.base_vertex, slot.vertex_count);
        page.indices.release(slot.first_index, slot.index_count);
        if !newest && page.vertices.is_empty() && page.indices.is_empty() {
            self.pages[slot.page as usize] = None;
        }
    }

    /// Pages currently allocated.
    #[cfg(test)]
    pub(crate) fn page_count(&self) -> usize {
        self.pages.iter().flatten().count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_reuse_and_merge_freed_space() {
        let mut r = Ranges::new(100);
        let a = r.alloc(30).unwrap();
        let b = r.alloc(30).unwrap();
        let c = r.alloc(30).unwrap();
        assert_eq!((a, b, c), (0, 30, 60));
        assert_eq!(r.alloc(20), None, "only 10 left");
        r.release(b, 30);
        // First fit: the hole in the middle.
        assert_eq!(r.alloc(10), Some(30));
        r.release(30, 10);
        r.release(a, 30);
        r.release(c, 30);
        // Every neighbour merged back into one range.
        assert!(r.is_empty());
        assert_eq!(r.alloc(100), Some(0));
    }

    #[test]
    fn ranges_merge_in_any_release_order() {
        for order in [[0, 1, 2], [2, 1, 0], [1, 0, 2], [0, 2, 1]] {
            let mut r = Ranges::new(9);
            let starts = [
                r.alloc(3).unwrap(),
                r.alloc(3).unwrap(),
                r.alloc(3).unwrap(),
            ];
            for i in order {
                r.release(starts[i], 3);
            }
            assert_eq!(r.free, vec![(0, 9)], "{order:?}");
        }
    }

    /// A context (not a bare device clone, so the device is torn down with the context).
    fn gpu() -> Option<crate::GpuContext> {
        let ctx = crate::GpuContext::new_headless().ok();
        if ctx.is_none() {
            log::warn!("no GPU adapter; skipping");
        }
        ctx
    }

    #[test]
    fn pages_grow_hold_big_meshes_and_are_released_when_empty() {
        let Some(ctx) = gpu() else { return };
        let device = ctx.device.clone();
        let mut pool = MeshPool::default();
        let a = pool.alloc(&device, 1000, 3000).unwrap();
        let b = pool.alloc(&device, 1000, 3000).unwrap();
        assert_eq!(a.page, b.page, "small meshes share a page");
        assert_eq!(b.base_vertex, 1000);
        assert_eq!(b.first_index, 3000);
        // Larger than the first page: a second, bigger page.
        let big = pool.alloc(&device, FIRST_PAGE_VERTICES + 1, 10).unwrap();
        assert_ne!(big.page, a.page);
        assert_eq!(pool.page_count(), 2);
        // More indices than the page reserved per vertex still fit (a page of their own).
        let dense = pool.alloc(&device, 10, FIRST_PAGE_VERTICES * 8).unwrap();
        assert!(dense.index_count == FIRST_PAGE_VERTICES * 8);
        assert_eq!(pool.page_count(), 3);
        // The first page empties and goes; the newest stays even when empty.
        pool.free(a);
        pool.free(b);
        assert!(pool.page(a.page).is_none());
        pool.free(dense);
        assert!(pool.page(dense.page).is_some());
        // Existing pages are searched before a new one opens.
        let again = pool.alloc(&device, 10, 30).unwrap();
        assert!(pool.page(again.page).is_some());
        pool.free(big);
        pool.free(again);
    }
}
