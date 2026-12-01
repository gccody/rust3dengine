//! Voxelisation: triangles are rasterised into a column grid of solid spans, then the
//! spans an agent cannot stand on are filtered out.
//!
//! This is the first stage of the Recast-style pipeline. Working on voxels makes the
//! later stages independent of how messy the input is (overlapping, intersecting or
//! non-manifold triangles are all fine): only "is there solid here, and can the top of it
//! be walked on" matters. The three filters encode the agent: low-hanging obstacles it can
//! step onto, ledges it would fall off and spans without head room.

use glam::Vec3;

use crate::config::AREA_NONE;

/// Largest span height in cells.
pub(crate) const MAX_SPAN_HEIGHT: u32 = 0xffff;

const NONE: u32 = u32::MAX;

/// A solid span of one column: `smin..smax` in cells above the heightfield's base.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Span {
    pub(crate) smin: u32,
    pub(crate) smax: u32,
    /// Area of the span's top surface (`AREA_NONE` when not walkable).
    pub(crate) area: u8,
    /// Next span above in the same column (pool index or `NONE`).
    pub(crate) next: u32,
}

/// A grid of span columns.
#[derive(Debug)]
pub(crate) struct Heightfield {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) bmin: Vec3,
    pub(crate) bmax: Vec3,
    pub(crate) cs: f32,
    pub(crate) ch: f32,
    /// First (lowest) span of each column.
    pub(crate) columns: Vec<u32>,
    pub(crate) spans: Vec<Span>,
    free: u32,
    max_spans: usize,
    /// Set when `max_spans` was exceeded (further spans are dropped).
    pub(crate) overflow: bool,
}

impl Heightfield {
    pub(crate) fn new(
        width: i32,
        height: i32,
        bmin: Vec3,
        bmax: Vec3,
        cs: f32,
        ch: f32,
        max_spans: usize,
    ) -> Self {
        Self {
            width,
            height,
            bmin,
            bmax,
            cs,
            ch,
            columns: vec![NONE; (width * height) as usize],
            spans: Vec::new(),
            free: NONE,
            max_spans,
            overflow: false,
        }
    }

    fn alloc(&mut self, span: Span) -> Option<u32> {
        if self.free != NONE {
            let i = self.free;
            self.free = self.spans[i as usize].next;
            self.spans[i as usize] = span;
            return Some(i);
        }
        if self.spans.len() >= self.max_spans {
            self.overflow = true;
            return None;
        }
        self.spans.push(span);
        Some(self.spans.len() as u32 - 1)
    }

    fn release(&mut self, i: u32) {
        self.spans[i as usize].next = self.free;
        self.free = i;
    }

    /// Adds a solid span to column `(x, z)`, merging it with the spans it overlaps. When
    /// the tops of merged spans are within `merge_thr` cells the walkable area wins.
    pub(crate) fn add_span(
        &mut self,
        x: i32,
        z: i32,
        smin: u32,
        smax: u32,
        area: u8,
        merge_thr: i32,
    ) {
        let col = (x + z * self.width) as usize;
        let mut new = Span {
            smin,
            smax,
            area,
            next: NONE,
        };
        let mut prev = NONE;
        let mut cur = self.columns[col];
        while cur != NONE {
            let c = self.spans[cur as usize];
            if c.smin > new.smax {
                break;
            }
            if c.smax < new.smin {
                prev = cur;
                cur = c.next;
                continue;
            }
            // Overlap: merge.
            new.smin = new.smin.min(c.smin);
            new.smax = new.smax.max(c.smax);
            if (new.smax as i32 - c.smax as i32).abs() <= merge_thr {
                new.area = new.area.max(c.area);
            }
            let next = c.next;
            self.release(cur);
            if prev == NONE {
                self.columns[col] = next;
            } else {
                self.spans[prev as usize].next = next;
            }
            cur = next;
        }
        let Some(i) = self.alloc(new) else {
            return;
        };
        if prev == NONE {
            self.spans[i as usize].next = self.columns[col];
            self.columns[col] = i;
        } else {
            self.spans[i as usize].next = self.spans[prev as usize].next;
            self.spans[prev as usize].next = i;
        }
    }

    /// Clips a triangle to the grid cells and calls `f(x, z, ymin, ymax)` for every cell
    /// it covers, with heights relative to the heightfield's base (already clamped).
    fn clip_cells(&self, v: [Vec3; 3], mut f: impl FnMut(i32, i32, f32, f32)) {
        let tmin = v[0].min(v[1]).min(v[2]);
        let tmax = v[0].max(v[1]).max(v[2]);
        if tmin.x > self.bmax.x
            || tmax.x < self.bmin.x
            || tmin.z > self.bmax.z
            || tmax.z < self.bmin.z
            || tmin.y > self.bmax.y
            || tmax.y < self.bmin.y
        {
            return;
        }
        let ics = 1.0 / self.cs;
        let by = self.bmax.y - self.bmin.y;
        let w = self.width;
        let h = self.height;
        let z0 = (((tmin.z - self.bmin.z) * ics).floor() as i32).clamp(-1, h - 1);
        let z1 = (((tmax.z - self.bmin.z) * ics).floor() as i32).clamp(0, h - 1);
        let mut poly = Poly::from(&v);
        for z in z0..=z1 {
            let cz = self.bmin.z + (z + 1) as f32 * self.cs;
            let (row, rest) = poly.divide(cz, 2);
            poly = rest;
            if row.n < 3 || z < 0 {
                continue;
            }
            let (mut minx, mut maxx) = (row.v[0].x, row.v[0].x);
            for p in &row.v[1..row.n] {
                minx = minx.min(p.x);
                maxx = maxx.max(p.x);
            }
            let x0 = (((minx - self.bmin.x) * ics).floor() as i32).clamp(-1, w - 1);
            let x1 = (((maxx - self.bmin.x) * ics).floor() as i32).clamp(0, w - 1);
            let mut rp = row;
            for x in x0..=x1 {
                let cx = self.bmin.x + (x + 1) as f32 * self.cs;
                let (cell, rest) = rp.divide(cx, 0);
                rp = rest;
                if cell.n < 3 || x < 0 {
                    continue;
                }
                let (mut smin, mut smax) = (cell.v[0].y, cell.v[0].y);
                for p in &cell.v[1..cell.n] {
                    smin = smin.min(p.y);
                    smax = smax.max(p.y);
                }
                smin -= self.bmin.y;
                smax -= self.bmin.y;
                if smax < 0.0 || smin > by {
                    continue;
                }
                f(x, z, smin.max(0.0), smax.min(by));
            }
        }
    }

    fn cell_span(&self, smin: f32, smax: f32) -> (u32, u32) {
        let ich = 1.0 / self.ch;
        let ismin = ((smin * ich).floor() as u32).min(MAX_SPAN_HEIGHT);
        let ismax = ((smax * ich).ceil() as u32).clamp(ismin + 1, MAX_SPAN_HEIGHT);
        (ismin, ismax)
    }

    /// Rasterises one triangle.
    pub(crate) fn rasterize_triangle(&mut self, v: [Vec3; 3], area: u8, merge_thr: i32) {
        let mut cells: Vec<(i32, i32, f32, f32)> = Vec::new();
        self.clip_cells(v, |x, z, a, b| cells.push((x, z, a, b)));
        for (x, z, a, b) in cells {
            let (smin, smax) = self.cell_span(a, b);
            self.add_span(x, z, smin, smax, area, merge_thr);
        }
    }

    /// Rasterises a closed convex solid: each covered column gets one span from the
    /// solid's bottom to its top, whose area is that of the top-most triangle.
    pub(crate) fn rasterize_solid(&mut self, tris: &[([Vec3; 3], u8)], merge_thr: i32) {
        // (ymin, ymax, area at ymax) per covered cell, in first-touched order.
        let mut cells: std::collections::BTreeMap<(i32, i32), (f32, f32, u8)> =
            std::collections::BTreeMap::new();
        for &(v, area) in tris {
            self.clip_cells(v, |x, z, a, b| {
                let e = cells.entry((z, x)).or_insert((a, b, area));
                e.0 = e.0.min(a);
                if b > e.1 + 1e-6 {
                    e.1 = b;
                    e.2 = area;
                } else if (b - e.1).abs() <= 1e-6 {
                    e.2 = e.2.max(area);
                }
            });
        }
        for ((z, x), (a, b, area)) in cells {
            let (smin, smax) = self.cell_span(a, b);
            self.add_span(x, z, smin, smax, area, merge_thr);
        }
    }

    /// Spans of a column, bottom to top.
    pub(crate) fn column(&self, x: i32, z: i32) -> ColumnIter<'_> {
        ColumnIter {
            hf: self,
            cur: self.columns[(x + z * self.width) as usize],
        }
    }

    /// Lets agents step onto low obstacles (curbs, stairs): an unwalkable span whose top
    /// is within `climb` of a walkable span right below it becomes walkable.
    pub(crate) fn filter_low_hanging_obstacles(&mut self, climb: i32) {
        for col in 0..self.columns.len() {
            let mut prev_walkable = false;
            let mut prev_area = AREA_NONE;
            let mut prev_smax = 0u32;
            let mut cur = self.columns[col];
            while cur != NONE {
                let s = self.spans[cur as usize];
                let walkable = s.area != AREA_NONE;
                if !walkable && prev_walkable && (s.smax as i32 - prev_smax as i32).abs() <= climb {
                    self.spans[cur as usize].area = prev_area;
                }
                prev_walkable = walkable;
                prev_area = s.area;
                prev_smax = s.smax;
                cur = s.next;
            }
        }
    }

    /// Removes ledges: walkable spans next to a drop deeper than `climb`, or whose
    /// reachable neighbours differ too much in height.
    pub(crate) fn filter_ledges(&mut self, walkable_height: i32, climb: i32) {
        const DX: [i32; 4] = [-1, 0, 1, 0];
        const DZ: [i32; 4] = [0, 1, 0, -1];
        let max_h = MAX_SPAN_HEIGHT as i32;
        let mut unwalkable = Vec::new();
        for z in 0..self.height {
            for x in 0..self.width {
                let mut cur = self.columns[(x + z * self.width) as usize];
                while cur != NONE {
                    let idx = cur;
                    let s = self.spans[idx as usize];
                    cur = s.next;
                    if s.area == AREA_NONE {
                        continue;
                    }
                    let bot = s.smax as i32;
                    let top = if s.next != NONE {
                        self.spans[s.next as usize].smin as i32
                    } else {
                        max_h
                    };
                    let mut minh = max_h;
                    let mut asmin = bot;
                    let mut asmax = bot;
                    for d in 0..4 {
                        let nx = x + DX[d];
                        let nz = z + DZ[d];
                        if nx < 0 || nz < 0 || nx >= self.width || nz >= self.height {
                            minh = minh.min(-climb - bot);
                            continue;
                        }
                        let mut ns = self.columns[(nx + nz * self.width) as usize];
                        // The space below the first span of the neighbour column.
                        let nbot = -climb;
                        let ntop = if ns != NONE {
                            self.spans[ns as usize].smin as i32
                        } else {
                            max_h
                        };
                        if top.min(ntop) - bot.max(nbot) > walkable_height {
                            minh = minh.min(nbot - bot);
                        }
                        while ns != NONE {
                            let n = self.spans[ns as usize];
                            let nbot = n.smax as i32;
                            let ntop = if n.next != NONE {
                                self.spans[n.next as usize].smin as i32
                            } else {
                                max_h
                            };
                            if top.min(ntop) - bot.max(nbot) > walkable_height {
                                minh = minh.min(nbot - bot);
                                if (nbot - bot).abs() <= climb {
                                    asmin = asmin.min(nbot);
                                    asmax = asmax.max(nbot);
                                }
                            }
                            ns = n.next;
                        }
                    }
                    if minh < -climb || asmax - asmin > climb {
                        unwalkable.push(idx);
                    }
                }
            }
        }
        for i in unwalkable {
            self.spans[i as usize].area = AREA_NONE;
        }
    }

    /// Removes walkable spans with less than `walkable_height` of head room.
    pub(crate) fn filter_low_height(&mut self, walkable_height: i32) {
        for col in 0..self.columns.len() {
            let mut cur = self.columns[col];
            while cur != NONE {
                let s = self.spans[cur as usize];
                let top = if s.next != NONE {
                    self.spans[s.next as usize].smin as i32
                } else {
                    MAX_SPAN_HEIGHT as i32
                };
                if top - (s.smax as i32) < walkable_height {
                    self.spans[cur as usize].area = AREA_NONE;
                }
                cur = s.next;
            }
        }
    }
}

/// Iterator over the spans of one column.
pub(crate) struct ColumnIter<'a> {
    hf: &'a Heightfield,
    cur: u32,
}

impl Iterator for ColumnIter<'_> {
    type Item = Span;

    fn next(&mut self) -> Option<Span> {
        if self.cur == NONE {
            return None;
        }
        let s = self.hf.spans[self.cur as usize];
        self.cur = s.next;
        Some(s)
    }
}

/// A small convex polygon used while clipping triangles to cells (a triangle clipped by
/// four axis-aligned lines has at most 7 vertices).
#[derive(Clone, Copy)]
struct Poly {
    v: [Vec3; 12],
    n: usize,
}

impl Poly {
    fn from(t: &[Vec3; 3]) -> Self {
        let mut v = [Vec3::ZERO; 12];
        v[..3].copy_from_slice(t);
        Poly { v, n: 3 }
    }

    /// Splits the polygon along `coord[axis] == at` into (below, above).
    fn divide(&self, at: f32, axis: usize) -> (Poly, Poly) {
        let mut below = Poly {
            v: [Vec3::ZERO; 12],
            n: 0,
        };
        let mut above = below;
        if self.n == 0 {
            return (below, above);
        }
        let mut d = [0.0f32; 12];
        for i in 0..self.n {
            d[i] = at - self.v[i][axis];
        }
        let mut j = self.n - 1;
        for i in 0..self.n {
            let ina = d[j] >= 0.0;
            let inb = d[i] >= 0.0;
            if ina != inb {
                let s = d[j] / (d[j] - d[i]);
                let p = self.v[j] + (self.v[i] - self.v[j]) * s;
                below.push(p);
                above.push(p);
                if d[i] > 0.0 {
                    below.push(self.v[i]);
                } else if d[i] < 0.0 {
                    above.push(self.v[i]);
                }
            } else {
                if d[i] >= 0.0 {
                    below.push(self.v[i]);
                    if d[i] != 0.0 {
                        j = i;
                        continue;
                    }
                }
                above.push(self.v[i]);
            }
            j = i;
        }
        (below, above)
    }

    fn push(&mut self, p: Vec3) {
        if self.n < self.v.len() {
            self.v[self.n] = p;
            self.n += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hf() -> Heightfield {
        Heightfield::new(
            10,
            10,
            Vec3::ZERO,
            Vec3::new(10.0, 10.0, 10.0),
            1.0,
            0.5,
            10_000,
        )
    }

    #[test]
    fn spans_merge_and_keep_order() {
        let mut h = hf();
        h.add_span(1, 1, 0, 2, 1, 1);
        h.add_span(1, 1, 6, 8, 1, 1);
        h.add_span(1, 1, 3, 4, 0, 1);
        let s: Vec<(u32, u32)> = h.column(1, 1).map(|s| (s.smin, s.smax)).collect();
        assert_eq!(s, vec![(0, 2), (3, 4), (6, 8)]);
        h.add_span(1, 1, 1, 7, 0, 1);
        let s: Vec<(u32, u32, u8)> = h.column(1, 1).map(|s| (s.smin, s.smax, s.area)).collect();
        assert_eq!(s, vec![(0, 8, 1)]);
    }

    #[test]
    fn floor_triangle_covers_its_cells() {
        let mut h = hf();
        let a = Vec3::new(0.0, 1.0, 0.0);
        let b = Vec3::new(0.0, 1.0, 10.0);
        let c = Vec3::new(10.0, 1.0, 10.0);
        h.rasterize_triangle([a, b, c], 1, 1);
        // Cells strictly above the diagonal x < z are covered.
        assert!(h.column(1, 8).next().is_some());
        assert!(h.column(8, 1).next().is_none());
        let s = h.column(1, 8).next().unwrap();
        // A surface exactly on a cell boundary occupies the cell above it.
        assert_eq!((s.smin, s.smax), (2, 3));
    }

    #[test]
    fn span_overflow_is_flagged() {
        let mut h = Heightfield::new(4, 4, Vec3::ZERO, Vec3::splat(4.0), 1.0, 1.0, 3);
        for x in 0..4 {
            h.add_span(x, 0, 0, 1, 1, 0);
        }
        assert!(h.overflow);
    }
}
