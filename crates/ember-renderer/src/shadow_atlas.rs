//! Space management of the local-light shadow atlas: square tiles of several sizes.
//!
//! A shadowed spot light needs one tile and a point light six, but lights do not need the
//! same resolution: a torch across the hall covers a few dozen pixels on screen, the lamp
//! the camera stands under covers all of it. Rendering every light at the largest size
//! spends fill rate (and atlas space) on texels nobody sees, so `lights::assign_shadows`
//! gives each light a tile size from its screen coverage, and this module places those
//! tiles.
//!
//! Tile sizes are the largest tile halved up to twice, so the atlas is a grid of cells of the
//! smallest size and a tile is an aligned square block of `1`, `2²` or `4²` cells, like the
//! nodes of a quadtree. Free blocks are searched in Morton (Z) order: blocks of one size
//! nest inside the blocks of the next size up, so placing large tiles before small ones
//! packs a power-of-two atlas without gaps (any set whose area fits, fits), while small tiles
//! placed later fill the holes left by tiles that stayed from the previous frame.
//!
//! Tiles stay where they were while their light keeps its view and size
//! (`reserve` before `allocate`), so the depth rendered into them can be reused across
//! frames (`shadow_cache`).

/// A square tile of the atlas, in texels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AtlasRect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Edge length.
    pub size: u32,
}

impl AtlasRect {
    /// Whether the two tiles share any texel.
    #[must_use]
    pub(crate) fn overlaps(&self, other: &Self) -> bool {
        self.x < other.x + other.size
            && other.x < self.x + self.size
            && self.y < other.y + other.size
            && other.y < self.y + self.size
    }
}

/// Occupancy of the atlas on a grid of its smallest tile size.
#[derive(Clone, Debug)]
pub(crate) struct AtlasAllocator {
    /// Edge of one grid cell (the smallest tile) in texels.
    cell: u32,
    /// Cells per atlas row and column.
    grid: u32,
    used: Vec<bool>,
}

/// The `n`-th point of the Z-order curve.
fn morton_decode(n: u32) -> (u32, u32) {
    let compact = |mut v: u32| {
        v &= 0x5555_5555;
        v = (v | (v >> 1)) & 0x3333_3333;
        v = (v | (v >> 2)) & 0x0f0f_0f0f;
        v = (v | (v >> 4)) & 0x00ff_00ff;
        (v | (v >> 8)) & 0x0000_ffff
    };
    (compact(n), compact(n >> 1))
}

impl AtlasAllocator {
    /// An empty atlas of edge `atlas` texels split into cells of `cell` texels.
    #[must_use]
    pub(crate) fn new(atlas: u32, cell: u32) -> Self {
        let cell = cell.max(1);
        let grid = (atlas / cell).clamp(1, 1024);
        Self {
            cell,
            grid,
            used: vec![false; (grid * grid) as usize],
        }
    }

    /// Number of cells of the atlas.
    #[must_use]
    pub(crate) fn capacity(&self) -> u32 {
        self.grid * self.grid
    }

    /// Cells a tile of `size` texels covers.
    #[must_use]
    pub(crate) fn cells(&self, size: u32) -> u32 {
        let n = size / self.cell;
        n * n
    }

    /// The cell block `(x, y, edge)` of a tile, when it lies on the grid inside the atlas.
    fn block(&self, r: &AtlasRect) -> Option<(u32, u32, u32)> {
        let n = r.size / self.cell;
        let aligned = n > 0
            && n.is_power_of_two()
            && r.size.is_multiple_of(self.cell)
            && r.x.is_multiple_of(r.size)
            && r.y.is_multiple_of(r.size);
        let (x, y) = (r.x / self.cell, r.y / self.cell);
        (aligned && x + n <= self.grid && y + n <= self.grid).then_some((x, y, n))
    }

    fn is_free(&self, x: u32, y: u32, n: u32) -> bool {
        (y..y + n).all(|row| {
            let start = (row * self.grid + x) as usize;
            self.used[start..start + n as usize].iter().all(|u| !u)
        })
    }

    fn mark(&mut self, x: u32, y: u32, n: u32, value: bool) {
        for row in y..y + n {
            let start = (row * self.grid + x) as usize;
            self.used[start..start + n as usize].fill(value);
        }
    }

    /// Frees every tile.
    pub(crate) fn clear(&mut self) {
        self.used.fill(false);
    }

    /// Takes the tile `r` when it lies on the grid and is free.
    pub(crate) fn reserve(&mut self, r: &AtlasRect) -> bool {
        match self.block(r) {
            Some((x, y, n)) if self.is_free(x, y, n) => {
                self.mark(x, y, n, true);
                true
            }
            _ => false,
        }
    }

    /// Gives a tile back (it must have been reserved or allocated).
    pub(crate) fn release(&mut self, r: &AtlasRect) {
        if let Some((x, y, n)) = self.block(r) {
            self.mark(x, y, n, false);
        }
    }

    /// The first free aligned tile of `size` texels (a cell size times a power of two) in
    /// Z order, taken; `None` when none is free.
    pub(crate) fn allocate(&mut self, size: u32) -> Option<AtlasRect> {
        let n = size / self.cell;
        if n == 0 || !n.is_power_of_two() || !size.is_multiple_of(self.cell) || n > self.grid {
            return None;
        }
        let blocks = self.grid / n;
        let side = blocks.next_power_of_two();
        for code in 0..side * side {
            let (bx, by) = morton_decode(code);
            if bx >= blocks || by >= blocks {
                continue;
            }
            let (x, y) = (bx * n, by * n);
            if self.is_free(x, y, n) {
                self.mark(x, y, n, true);
                return Some(AtlasRect {
                    x: x * self.cell,
                    y: y * self.cell,
                    size,
                });
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: u32, y: u32, size: u32) -> AtlasRect {
        AtlasRect { x, y, size }
    }

    #[test]
    fn morton_order_nests_blocks() {
        let points: Vec<(u32, u32)> = (0..8).map(morton_decode).collect();
        assert_eq!(
            points,
            vec![
                (0, 0),
                (1, 0),
                (0, 1),
                (1, 1),
                (2, 0),
                (3, 0),
                (2, 1),
                (3, 1)
            ]
        );
    }

    #[test]
    fn mixed_sizes_pack_without_overlap_or_gaps() {
        // 1024² atlas, 128 cells: one 512 tile, ten 256 tiles and eight 128 tiles fill it
        // exactly when placed largest first.
        let mut a = AtlasAllocator::new(1024, 128);
        assert_eq!(a.capacity(), 64);
        let mut tiles = vec![a.allocate(512).unwrap()];
        tiles.extend((0..10).map(|_| a.allocate(256).unwrap()));
        tiles.extend((0..8).map(|_| a.allocate(128).unwrap()));
        let area: u32 = tiles.iter().map(|t| a.cells(t.size)).sum();
        assert_eq!(area, 64);
        assert!(a.allocate(128).is_none(), "full");
        for (i, t) in tiles.iter().enumerate() {
            assert_eq!((t.x % t.size, t.y % t.size), (0, 0), "aligned");
            assert!(t.x + t.size <= 1024 && t.y + t.size <= 1024);
            for u in &tiles[i + 1..] {
                assert!(!t.overlaps(u), "{t:?} {u:?}");
            }
        }
        assert_eq!(tiles[0], rect(0, 0, 512));
        assert_eq!(tiles[1], rect(512, 0, 256));
    }

    #[test]
    fn reserved_tiles_stay_and_small_tiles_fill_around_them() {
        let mut a = AtlasAllocator::new(1024, 256);
        assert!(a.reserve(&rect(256, 0, 256)));
        assert!(!a.reserve(&rect(256, 0, 256)), "taken");
        assert!(!a.reserve(&rect(0, 0, 512)), "overlaps a reserved tile");
        assert!(!a.reserve(&rect(128, 0, 256)), "not aligned");
        assert!(!a.reserve(&rect(1024, 0, 256)), "outside");
        assert!(!a.reserve(&rect(0, 0, 768)), "not a power-of-two block");
        assert!(!a.reserve(&rect(0, 0, 0)), "empty");
        // The 512 block containing the reserved tile is skipped.
        assert_eq!(a.allocate(512), Some(rect(512, 0, 512)));
        assert_eq!(a.allocate(256), Some(rect(0, 0, 256)));
        a.release(&rect(256, 0, 256));
        assert_eq!(a.allocate(256), Some(rect(256, 0, 256)), "released");
        assert_eq!(a.allocate(100), None, "not a cell multiple");
        assert_eq!(a.allocate(2048), None, "larger than the atlas");
    }

    #[test]
    fn atlases_that_are_not_powers_of_two_use_whole_cells() {
        // 1000 / 128 = 7 cells: three 256 tiles per row at most, the rest are 128s.
        let mut a = AtlasAllocator::new(1000, 128);
        let big: Vec<AtlasRect> = std::iter::from_fn(|| a.allocate(256)).collect();
        assert_eq!(big.len(), 9);
        let small: Vec<AtlasRect> = std::iter::from_fn(|| a.allocate(128)).collect();
        assert_eq!(small.len(), 49 - 36);
        assert!(
            small
                .iter()
                .all(|t| t.x + t.size <= 896 && t.y + t.size <= 896)
        );
    }

    #[test]
    fn overlap_is_symmetric_and_edges_do_not_touch() {
        let a = rect(0, 0, 256);
        assert!(a.overlaps(&rect(128, 128, 128)));
        assert!(rect(128, 128, 128).overlaps(&a));
        assert!(!a.overlaps(&rect(256, 0, 256)));
        assert!(!a.overlaps(&rect(0, 256, 128)));
    }
}
