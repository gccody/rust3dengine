//! The compact heightfield: only the walkable *open* space above the solid spans, with
//! connections between neighbouring spans an agent can move between.
//!
//! On it the pipeline erodes the walkable area by the agent radius, cuts holes for
//! obstacles and no-go volumes, paints area types, and partitions the surface into
//! regions with a watershed over the distance-to-boundary field. Watershed regions are
//! compact blobs, which later become few, well-shaped polygons (monotone partitioning
//! is faster but produces long slivers).

use std::collections::{BTreeSet, VecDeque};

use glam::Vec3;

use crate::config::AREA_NONE;
use crate::geometry::{AreaVolume, Obstacle};
use crate::heightfield::{Heightfield, MAX_SPAN_HEIGHT};

/// No neighbour in that direction.
pub(crate) const NOT_CONNECTED: u8 = 0xff;
/// Flag on region ids of the tile's border padding.
pub(crate) const BORDER_REG: u16 = 0x8000;

/// Column offsets of the four directions (-x, +z, +x, -z).
pub(crate) const DX: [i32; 4] = [-1, 0, 1, 0];
/// Row offsets of the four directions.
pub(crate) const DZ: [i32; 4] = [0, 1, 0, -1];

/// One walkable open span.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CompactSpan {
    /// Floor height (cells).
    pub(crate) y: u16,
    /// Head room (cells).
    pub(crate) h: u16,
    /// Index of the connected span within each neighbour column.
    pub(crate) con: [u8; 4],
}

/// See the module docs.
#[derive(Debug)]
pub(crate) struct CompactHeightfield {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) border: i32,
    pub(crate) walkable_height: i32,
    pub(crate) walkable_climb: i32,
    pub(crate) bmin: Vec3,
    pub(crate) cs: f32,
    pub(crate) ch: f32,
    /// `(first span, count)` of each column.
    pub(crate) cells: Vec<(u32, u32)>,
    pub(crate) spans: Vec<CompactSpan>,
    pub(crate) areas: Vec<u8>,
    pub(crate) regs: Vec<u16>,
    pub(crate) dist: Vec<u16>,
    pub(crate) max_regions: u16,
}

impl CompactHeightfield {
    /// Builds the open-space representation of the walkable spans of `hf`.
    pub(crate) fn build(
        hf: &Heightfield,
        border: i32,
        walkable_height: i32,
        walkable_climb: i32,
    ) -> Self {
        let w = hf.width;
        let h = hf.height;
        let mut cells = Vec::with_capacity((w * h) as usize);
        let mut spans = Vec::new();
        let mut areas = Vec::new();
        for z in 0..h {
            for x in 0..w {
                let start = spans.len() as u32;
                let mut it = hf.column(x, z).peekable();
                while let Some(s) = it.next() {
                    if s.area == AREA_NONE {
                        continue;
                    }
                    let bot = s.smax;
                    let top = it.peek().map_or(MAX_SPAN_HEIGHT, |n| n.smin);
                    spans.push(CompactSpan {
                        y: bot.min(MAX_SPAN_HEIGHT) as u16,
                        h: top.saturating_sub(bot).min(MAX_SPAN_HEIGHT) as u16,
                        con: [NOT_CONNECTED; 4],
                    });
                    areas.push(s.area);
                }
                cells.push((start, spans.len() as u32 - start));
            }
        }
        let n = spans.len();
        let mut chf = CompactHeightfield {
            width: w,
            height: h,
            border,
            walkable_height,
            walkable_climb,
            bmin: hf.bmin,
            cs: hf.cs,
            ch: hf.ch,
            cells,
            spans,
            areas,
            regs: vec![0; n],
            dist: vec![0; n],
            max_regions: 0,
        };
        chf.connect();
        chf
    }

    fn connect(&mut self) {
        for z in 0..self.height {
            for x in 0..self.width {
                let (start, count) = self.cells[(x + z * self.width) as usize];
                for i in start..start + count {
                    let s = self.spans[i as usize];
                    for dir in 0..4 {
                        let nx = x + DX[dir];
                        let nz = z + DZ[dir];
                        if nx < 0 || nz < 0 || nx >= self.width || nz >= self.height {
                            continue;
                        }
                        let (ns, nc) = self.cells[(nx + nz * self.width) as usize];
                        for k in ns..ns + nc {
                            let n = self.spans[k as usize];
                            let bot = i32::from(s.y.max(n.y));
                            let top = (i32::from(s.y) + i32::from(s.h))
                                .min(i32::from(n.y) + i32::from(n.h));
                            if top - bot >= self.walkable_height
                                && (i32::from(n.y) - i32::from(s.y)).abs() <= self.walkable_climb
                            {
                                let layer = k - ns;
                                if layer < u32::from(NOT_CONNECTED) {
                                    self.spans[i as usize].con[dir] = layer as u8;
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    /// The span connected to span `i` (in column `x, z`) in direction `dir`.
    #[inline]
    pub(crate) fn neighbor(
        &self,
        x: i32,
        z: i32,
        i: usize,
        dir: usize,
    ) -> Option<(i32, i32, usize)> {
        let c = self.spans[i].con[dir];
        if c == NOT_CONNECTED {
            return None;
        }
        let nx = x + DX[dir];
        let nz = z + DZ[dir];
        let (start, _) = self.cells[(nx + nz * self.width) as usize];
        Some((nx, nz, start as usize + c as usize))
    }

    /// World position of the floor of span `i` in column `(x, z)`.
    pub(crate) fn span_pos(&self, x: i32, z: i32, i: usize) -> Vec3 {
        Vec3::new(
            self.bmin.x + (x as f32 + 0.5) * self.cs,
            self.bmin.y + f32::from(self.spans[i].y) * self.ch,
            self.bmin.z + (z as f32 + 0.5) * self.cs,
        )
    }

    /// Calls `f(x, z, span index)` for every span, row by row.
    fn for_each_span(&self, mut f: impl FnMut(i32, i32, usize)) {
        for z in 0..self.height {
            for x in 0..self.width {
                let (start, count) = self.cells[(x + z * self.width) as usize];
                for i in start..start + count {
                    f(x, z, i as usize);
                }
            }
        }
    }

    /// Makes the spans covered by carving obstacles and no-go volumes unwalkable (before
    /// erosion, so agents keep their radius away from them).
    pub(crate) fn mark_holes(&mut self, obstacles: &[Obstacle], volumes: &[AreaVolume]) {
        let holes: Vec<&AreaVolume> = volumes.iter().filter(|v| v.area == AREA_NONE).collect();
        if obstacles.is_empty() && holes.is_empty() {
            return;
        }
        let climb = self.walkable_climb as f32 * self.ch;
        let mut cleared = Vec::new();
        self.for_each_span(|x, z, i| {
            let p = self.span_pos(x, z, i);
            if obstacles.iter().any(|o| o.covers(p, climb)) || holes.iter().any(|v| v.contains(p)) {
                cleared.push(i);
            }
        });
        for i in cleared {
            self.areas[i] = AREA_NONE;
        }
    }

    /// Makes the spans outside `b` unwalkable (bake bounds).
    pub(crate) fn clip_to(&mut self, b: &crate::geometry::Aabb) {
        let mut cleared = Vec::new();
        self.for_each_span(|x, z, i| {
            let p = self.span_pos(x, z, i);
            if p.x < b.min.x
                || p.x > b.max.x
                || p.z < b.min.z
                || p.z > b.max.z
                || p.y < b.min.y
                || p.y > b.max.y + self.ch * 2.0
            {
                cleared.push(i);
            }
        });
        for i in cleared {
            self.areas[i] = AREA_NONE;
        }
    }

    /// Paints the walkable spans inside area volumes (after erosion).
    pub(crate) fn mark_areas(&mut self, volumes: &[AreaVolume]) {
        let paint: Vec<&AreaVolume> = volumes.iter().filter(|v| v.area != AREA_NONE).collect();
        if paint.is_empty() {
            return;
        }
        let mut changes = Vec::new();
        self.for_each_span(|x, z, i| {
            if self.areas[i] == AREA_NONE {
                return;
            }
            let p = self.span_pos(x, z, i);
            // Later volumes win, so authors can stack them.
            if let Some(v) = paint.iter().rev().find(|v| v.contains(p)) {
                changes.push((i, v.area));
            }
        });
        for (i, a) in changes {
            self.areas[i] = a;
        }
    }

    /// Two-pass chamfer distance transform (orthogonal steps cost 2, diagonal 3) seeded
    /// with 0 on the given spans.
    fn chamfer(&self, dist: &mut [u16]) {
        let w = self.width;
        let h = self.height;
        let relax = |dist: &mut [u16], i: usize, ai: usize, cost: u16| {
            let d = dist[ai].saturating_add(cost);
            if d < dist[i] {
                dist[i] = d;
            }
        };
        for z in 0..h {
            for x in 0..w {
                let (start, count) = self.cells[(x + z * w) as usize];
                for i in start as usize..(start + count) as usize {
                    if let Some((ax, az, ai)) = self.neighbor(x, z, i, 0) {
                        relax(dist, i, ai, 2);
                        if let Some((_, _, aai)) = self.neighbor(ax, az, ai, 3) {
                            relax(dist, i, aai, 3);
                        }
                    }
                    if let Some((ax, az, ai)) = self.neighbor(x, z, i, 3) {
                        relax(dist, i, ai, 2);
                        if let Some((_, _, aai)) = self.neighbor(ax, az, ai, 2) {
                            relax(dist, i, aai, 3);
                        }
                    }
                }
            }
        }
        for z in (0..h).rev() {
            for x in (0..w).rev() {
                let (start, count) = self.cells[(x + z * w) as usize];
                for i in start as usize..(start + count) as usize {
                    if let Some((ax, az, ai)) = self.neighbor(x, z, i, 2) {
                        relax(dist, i, ai, 2);
                        if let Some((_, _, aai)) = self.neighbor(ax, az, ai, 1) {
                            relax(dist, i, aai, 3);
                        }
                    }
                    if let Some((ax, az, ai)) = self.neighbor(x, z, i, 1) {
                        relax(dist, i, ai, 2);
                        if let Some((_, _, aai)) = self.neighbor(ax, az, ai, 0) {
                            relax(dist, i, aai, 3);
                        }
                    }
                }
            }
        }
    }

    /// Removes the walkable spans closer than `radius` cells to an unwalkable span or the
    /// edge of the walkable surface.
    pub(crate) fn erode(&mut self, radius: i32) {
        if radius <= 0 {
            return;
        }
        let n = self.spans.len();
        let mut dist = vec![u16::MAX; n];
        self.for_each_span(|x, z, i| {
            if self.areas[i] == AREA_NONE {
                dist[i] = 0;
                return;
            }
            let walkable_neighbors = (0..4)
                .filter(|&d| {
                    self.neighbor(x, z, i, d)
                        .is_some_and(|(_, _, ai)| self.areas[ai] != AREA_NONE)
                })
                .count();
            if walkable_neighbors != 4 {
                dist[i] = 0;
            }
        });
        self.chamfer(&mut dist);
        let thr = (radius * 2).min(i32::from(u16::MAX)) as u16;
        for i in 0..n {
            if dist[i] < thr {
                self.areas[i] = AREA_NONE;
            }
        }
    }

    /// Distance of every span to the nearest area boundary, smoothed.
    pub(crate) fn build_distance_field(&mut self) {
        let n = self.spans.len();
        let mut dist = vec![u16::MAX; n];
        self.for_each_span(|x, z, i| {
            let area = self.areas[i];
            let same = (0..4)
                .filter(|&d| {
                    self.neighbor(x, z, i, d)
                        .is_some_and(|(_, _, ai)| self.areas[ai] == area)
                })
                .count();
            if same != 4 {
                dist[i] = 0;
            }
        });
        self.chamfer(&mut dist);
        // Box blur to smooth the watershed seeds.
        let mut blurred = dist.clone();
        self.for_each_span(|x, z, i| {
            let cd = u32::from(dist[i]);
            if cd <= 2 {
                blurred[i] = cd as u16;
                return;
            }
            let mut d = cd;
            for dir in 0..4 {
                if let Some((ax, az, ai)) = self.neighbor(x, z, i, dir) {
                    d += u32::from(dist[ai]);
                    match self.neighbor(ax, az, ai, (dir + 1) & 3) {
                        Some((_, _, a2)) => d += u32::from(dist[a2]),
                        None => d += cd,
                    }
                } else {
                    d += cd * 2;
                }
            }
            blurred[i] = ((d + 5) / 9) as u16;
        });
        self.dist = blurred;
    }

    /// Watershed partitioning of the walkable spans into regions.
    pub(crate) fn build_regions(&mut self, min_region_cells: usize, merge_region_cells: usize) {
        let n = self.spans.len();
        let mut regs = vec![0u16; n];
        let mut rdist = vec![0u16; n];
        let mut next_id: u16 = 1;
        // The border padding belongs to the neighbouring tiles: give each side its own
        // region so nothing grows into it.
        let b = self.border;
        if b > 0 {
            let w = self.width;
            let h = self.height;
            let bw = b.min(w);
            let bh = b.min(h);
            for (x0, x1, z0, z1) in [
                (0, bw, 0, h),
                (w - bw, w, 0, h),
                (0, w, 0, bh),
                (0, w, h - bh, h),
            ] {
                let id = next_id | BORDER_REG;
                for z in z0..z1 {
                    for x in x0..x1 {
                        let (start, count) = self.cells[(x + z * w) as usize];
                        for i in start as usize..(start + count) as usize {
                            if self.areas[i] != AREA_NONE {
                                regs[i] = id;
                            }
                        }
                    }
                }
                next_id += 1;
            }
        }
        let max_dist = self.dist.iter().copied().max().unwrap_or(0);
        let mut level = (max_dist + 1) & !1;
        let mut stack: Vec<usize> = Vec::new();
        let mut flood: Vec<usize> = Vec::new();
        while level > 0 {
            level = level.saturating_sub(2);
            self.expand_regions(8, level, &mut regs, &mut rdist, &mut stack);
            for z in 0..self.height {
                for x in 0..self.width {
                    let (start, count) = self.cells[(x + z * self.width) as usize];
                    for i in start as usize..(start + count) as usize {
                        if self.dist[i] < level || regs[i] != 0 || self.areas[i] == AREA_NONE {
                            continue;
                        }
                        if next_id >= BORDER_REG - 1 {
                            continue;
                        }
                        if self.flood_region(
                            x, z, i, level, next_id, &mut regs, &mut rdist, &mut flood,
                        ) {
                            next_id += 1;
                        }
                    }
                }
            }
        }
        // Grow the regions over whatever is left.
        self.expand_regions(0, 0, &mut regs, &mut rdist, &mut stack);
        self.regs = regs;
        self.max_regions = next_id;
        self.merge_and_filter_regions(min_region_cells, merge_region_cells);
    }

    fn expand_regions(
        &self,
        max_iter: usize,
        level: u16,
        regs: &mut [u16],
        rdist: &mut [u16],
        stack: &mut Vec<usize>,
    ) {
        stack.clear();
        self.for_each_span(|_, _, i| {
            if self.dist[i] >= level && regs[i] == 0 && self.areas[i] != AREA_NONE {
                stack.push(i);
            }
        });
        // Column coordinates of each stacked span, needed for neighbour lookup.
        let coords: Vec<(i32, i32)> = stack.iter().map(|&i| self.coords_of(i)).collect();
        let mut iter = 0;
        let mut dirty: Vec<(usize, u16, u16)> = Vec::new();
        loop {
            dirty.clear();
            for (k, &i) in stack.iter().enumerate() {
                if regs[i] != 0 {
                    continue;
                }
                let (x, z) = coords[k];
                let mut r = 0u16;
                let mut d = u16::MAX;
                for dir in 0..4 {
                    let Some((_, _, ai)) = self.neighbor(x, z, i, dir) else {
                        continue;
                    };
                    if self.areas[ai] != self.areas[i] {
                        continue;
                    }
                    let rr = regs[ai];
                    if rr > 0 && rr & BORDER_REG == 0 && rdist[ai].saturating_add(2) < d {
                        r = rr;
                        d = rdist[ai].saturating_add(2);
                    }
                }
                if r != 0 {
                    dirty.push((i, r, d));
                }
            }
            if dirty.is_empty() {
                break;
            }
            for &(i, r, d) in &dirty {
                regs[i] = r;
                rdist[i] = d;
            }
            if level > 0 {
                iter += 1;
                if iter >= max_iter {
                    break;
                }
            }
        }
    }

    /// Column coordinates of span `i` (binary search over the column table).
    fn coords_of(&self, i: usize) -> (i32, i32) {
        let i = i as u32;
        let col = self
            .cells
            .partition_point(|&(start, count)| start + count <= i);
        let col = col as i32;
        (col % self.width, col / self.width)
    }

    #[allow(clippy::too_many_arguments)]
    fn flood_region(
        &self,
        x: i32,
        z: i32,
        i: usize,
        level: u16,
        r: u16,
        regs: &mut [u16],
        rdist: &mut [u16],
        stack: &mut Vec<usize>,
    ) -> bool {
        let area = self.areas[i];
        stack.clear();
        stack.push(i);
        regs[i] = r;
        rdist[i] = 0;
        let lev = level.saturating_sub(2);
        let mut count = 0;
        let mut coords = vec![(x, z, i)];
        stack.clear();
        while let Some((cx, cz, ci)) = coords.pop() {
            // A span touching another region (orthogonally or diagonally) stays unassigned so
            // regions do not leak into each other.
            let mut touches_other = false;
            'dirs: for dir in 0..4 {
                if let Some((ax, az, ai)) = self.neighbor(cx, cz, ci, dir) {
                    if self.areas[ai] != area {
                        continue;
                    }
                    let nr = regs[ai];
                    if nr & BORDER_REG != 0 {
                        continue;
                    }
                    if nr != 0 && nr != r {
                        touches_other = true;
                        break 'dirs;
                    }
                    if let Some((_, _, a2)) = self.neighbor(ax, az, ai, (dir + 1) & 3) {
                        if self.areas[a2] != area {
                            continue;
                        }
                        let nr2 = regs[a2];
                        if nr2 & BORDER_REG == 0 && nr2 != 0 && nr2 != r {
                            touches_other = true;
                            break 'dirs;
                        }
                    }
                }
            }
            if touches_other {
                regs[ci] = 0;
                continue;
            }
            count += 1;
            for dir in 0..4 {
                if let Some((ax, az, ai)) = self.neighbor(cx, cz, ci, dir)
                    && self.areas[ai] == area
                    && self.dist[ai] >= lev
                    && regs[ai] == 0
                {
                    regs[ai] = r;
                    rdist[ai] = 0;
                    coords.push((ax, az, ai));
                }
            }
        }
        count > 0
    }

    /// Removes small isolated islands and merges small regions into neighbours, then
    /// renumbers the regions densely.
    fn merge_and_filter_regions(&mut self, min_cells: usize, merge_cells: usize) {
        let nreg = self.max_regions as usize + 1;
        let mut span_count = vec![0usize; nreg];
        let mut area = vec![AREA_NONE; nreg];
        let mut touches_border = vec![false; nreg];
        let mut neighbors: Vec<BTreeSet<u16>> = vec![BTreeSet::new(); nreg];
        let regs = &self.regs;
        let mut scan = |x: i32, z: i32, i: usize| {
            let r = regs[i];
            if r == 0 || r & BORDER_REG != 0 {
                return;
            }
            let ri = r as usize;
            span_count[ri] += 1;
            area[ri] = self.areas[i];
            for dir in 0..4 {
                match self.neighbor(x, z, i, dir) {
                    Some((_, _, ai)) => {
                        let nr = regs[ai];
                        if nr & BORDER_REG != 0 {
                            touches_border[ri] = true;
                        } else if nr != 0 && nr != r {
                            neighbors[ri].insert(nr);
                        }
                    }
                    None => {
                        // At the very edge of the grid (no padding), the region may continue
                        // in the next tile.
                        let nx = x + DX[dir];
                        let nz = z + DZ[dir];
                        if nx < 0 || nz < 0 || nx >= self.width || nz >= self.height {
                            touches_border[ri] = true;
                        }
                    }
                }
            }
        };
        self.for_each_span(&mut scan);
        let mut remap: Vec<u16> = (0..nreg as u16).collect();
        // Remove small islands (connected groups of regions) that do not reach the tile
        // border: they cannot continue in a neighbouring tile.
        let mut visited = vec![false; nreg];
        for start in 1..nreg {
            if visited[start] || span_count[start] == 0 {
                continue;
            }
            let mut group = vec![start];
            let mut queue = VecDeque::from([start]);
            visited[start] = true;
            let mut total = 0;
            let mut border = false;
            while let Some(r) = queue.pop_front() {
                total += span_count[r];
                border |= touches_border[r];
                for &nr in &neighbors[r] {
                    let nr = nr as usize;
                    if !visited[nr] && span_count[nr] > 0 {
                        visited[nr] = true;
                        group.push(nr);
                        queue.push_back(nr);
                    }
                }
            }
            if total < min_cells && !border {
                for r in group {
                    remap[r] = 0;
                    span_count[r] = 0;
                }
            }
        }
        // Merge small regions into their smallest same-area neighbour.
        let find = |remap: &[u16], mut r: u16| {
            let mut guard = 0;
            while remap[r as usize] != r && guard < nreg {
                r = remap[r as usize];
                guard += 1;
            }
            r
        };
        loop {
            let mut merged = false;
            for r in 1..nreg {
                if span_count[r] == 0 || remap[r] as usize != r {
                    continue;
                }
                if span_count[r] > merge_cells {
                    continue;
                }
                let mut best: Option<(usize, u16)> = None;
                for &nr in &neighbors[r] {
                    let m = find(&remap, nr);
                    if m == 0 || m as usize == r || area[m as usize] != area[r] {
                        continue;
                    }
                    let c = span_count[m as usize];
                    if c == 0 {
                        continue;
                    }
                    if best.is_none_or(|(bc, bid)| c < bc || (c == bc && m < bid)) {
                        best = Some((c, m));
                    }
                }
                if let Some((_, m)) = best {
                    let m = m as usize;
                    remap[r] = m as u16;
                    span_count[m] += span_count[r];
                    span_count[r] = 0;
                    touches_border[m] |= touches_border[r];
                    let moved: Vec<u16> = std::mem::take(&mut neighbors[r]).into_iter().collect();
                    for nr in moved {
                        if nr as usize != m {
                            neighbors[m].insert(nr);
                        }
                    }
                    merged = true;
                }
            }
            if !merged {
                break;
            }
        }
        // Dense renumbering in id order.
        let mut dense = vec![0u16; nreg];
        let mut next = 1u16;
        for r in 1..nreg {
            let root = find(&remap, r as u16) as usize;
            if root == 0 || span_count[root] == 0 {
                continue;
            }
            if dense[root] == 0 {
                dense[root] = next;
                next += 1;
            }
        }
        for reg in &mut self.regs {
            if *reg == 0 || *reg & BORDER_REG != 0 {
                continue;
            }
            let root = find(&remap, *reg) as usize;
            *reg = dense[root];
        }
        self.max_regions = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(w: i32, h: i32) -> CompactHeightfield {
        let mut hf = Heightfield::new(
            w,
            h,
            Vec3::ZERO,
            Vec3::new(w as f32, 10.0, h as f32),
            1.0,
            1.0,
            100_000,
        );
        for z in 0..h {
            for x in 0..w {
                hf.add_span(x, z, 0, 1, 1, 1);
            }
        }
        CompactHeightfield::build(&hf, 0, 2, 1)
    }

    #[test]
    fn flat_grid_is_fully_connected() {
        let chf = flat(4, 4);
        assert_eq!(chf.spans.len(), 16);
        let inner = 5; // (1, 1)
        assert!(chf.spans[inner].con.iter().all(|&c| c != NOT_CONNECTED));
        assert_eq!(chf.spans[0].con[0], NOT_CONNECTED);
    }

    #[test]
    fn erosion_removes_the_rim() {
        let mut chf = flat(8, 8);
        chf.erode(1);
        let walkable = chf.areas.iter().filter(|&&a| a != AREA_NONE).count();
        assert_eq!(walkable, 36); // 6 x 6 interior
    }

    #[test]
    fn one_flat_area_becomes_one_region() {
        let mut chf = flat(16, 16);
        chf.build_distance_field();
        chf.build_regions(0, 400);
        let mut ids: Vec<u16> = chf.regs.clone();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids, vec![1]);
    }

    #[test]
    fn coords_lookup_matches_columns() {
        let chf = flat(5, 3);
        for z in 0..3 {
            for x in 0..5 {
                let (start, _) = chf.cells[(x + z * 5) as usize];
                assert_eq!(chf.coords_of(start as usize), (x, z));
            }
        }
    }
}
