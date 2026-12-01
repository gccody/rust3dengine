//! Region outlines: each region of the compact heightfield is traced along its voxel
//! boundary and simplified to a polygon.
//!
//! Vertices where the neighbouring region changes are always kept, so two regions share
//! exactly the same vertices along their common border and the polygons built from them
//! fit together without T-junctions. Only walls (and borders between area types) are
//! simplified, with the Douglas–Peucker-style maximum error and maximum edge length of the
//! bake settings; edges are always processed in the same (lexicographic) direction so both
//! sides of an area border simplify identically. Regions with holes (a region around a
//! pillar) are bridged into a single simple polygon.

use crate::compact::{BORDER_REG, CompactHeightfield};

/// Mask of the neighbour region id stored on contour vertices.
pub(crate) const REG_MASK: i32 = 0xffff;
/// The vertex lies on the tile border between two border regions.
pub(crate) const BORDER_VERTEX: i32 = 0x10000;
/// The edge starting at the vertex separates two area types.
pub(crate) const AREA_BORDER: i32 = 0x20000;

/// A simplified region outline in cell coordinates relative to the tile (border removed).
#[derive(Clone, Debug)]
pub(crate) struct Contour {
    /// `[x, y, z, flags]` per vertex; the flags hold the neighbour region of the edge that
    /// starts at the vertex.
    pub(crate) verts: Vec<[i32; 4]>,
    pub(crate) region: u16,
    pub(crate) area: u8,
}

/// Signed doubled area of a polygon in the xz plane; positive for "counter-clockwise seen
/// from above" (the winding of upward-facing triangles), the winding of outlines. Holes
/// are negative.
pub(crate) fn signed_area2(verts: &[[i32; 4]]) -> i64 {
    let n = verts.len();
    let mut a = 0i64;
    for i in 0..n {
        let p = verts[i];
        let q = verts[(i + 1) % n];
        a += i64::from(p[2]) * i64::from(q[0]) - i64::from(p[0]) * i64::from(q[2]);
    }
    a
}

/// Traces and simplifies every region outline of `chf`.
pub(crate) fn build_contours(
    chf: &CompactHeightfield,
    max_error: f32,
    max_edge_len: i32,
) -> Vec<Contour> {
    let w = chf.width;
    let h = chf.height;
    let n = chf.spans.len();
    // Bit d set: the edge in direction d borders another region.
    let mut flags = vec![0u8; n];
    for z in 0..h {
        for x in 0..w {
            let (start, count) = chf.cells[(x + z * w) as usize];
            for i in start as usize..(start + count) as usize {
                let r = chf.regs[i];
                if r == 0 || r & BORDER_REG != 0 {
                    continue;
                }
                let mut same = 0u8;
                for dir in 0..4 {
                    if let Some((_, _, ai)) = chf.neighbor(x, z, i, dir)
                        && chf.regs[ai] == r
                    {
                        same |= 1 << dir;
                    }
                }
                let f = same ^ 0xf;
                // A lone span becomes a degenerate outline: skip it.
                flags[i] = if f == 0xf { 0 } else { f };
            }
        }
    }
    let mut contours: Vec<Contour> = Vec::new();
    let mut raw: Vec<[i32; 4]> = Vec::new();
    for z in 0..h {
        for x in 0..w {
            let (start, count) = chf.cells[(x + z * w) as usize];
            for i in start as usize..(start + count) as usize {
                if flags[i] == 0 || flags[i] == 0xf {
                    flags[i] = 0;
                    continue;
                }
                let reg = chf.regs[i];
                if reg == 0 || reg & BORDER_REG != 0 {
                    continue;
                }
                let area = chf.areas[i];
                raw.clear();
                walk_contour(chf, x, z, i, &mut flags, &mut raw);
                let mut simplified = simplify_contour(&raw, max_error, max_edge_len);
                remove_degenerate_segments(&mut simplified);
                if simplified.len() >= 3 {
                    let b = chf.border;
                    for v in &mut simplified {
                        v[0] -= b;
                        v[2] -= b;
                    }
                    contours.push(Contour {
                        verts: simplified,
                        region: reg,
                        area,
                    });
                }
            }
        }
    }
    merge_holes(&mut contours);
    contours
}

/// Height of the corner of span `i` in direction `dir` (the highest floor of the spans
/// around the corner) and whether the corner is a border vertex.
fn corner_height(chf: &CompactHeightfield, x: i32, z: i32, i: usize, dir: usize) -> (i32, bool) {
    let dirp = (dir + 1) & 3;
    let mut ch = i32::from(chf.spans[i].y);
    let mut regs = [0u32; 4];
    let key = |k: usize| u32::from(chf.regs[k]) | (u32::from(chf.areas[k]) << 16);
    regs[0] = key(i);
    if let Some((ax, az, ai)) = chf.neighbor(x, z, i, dir) {
        ch = ch.max(i32::from(chf.spans[ai].y));
        regs[1] = key(ai);
        if let Some((_, _, a2)) = chf.neighbor(ax, az, ai, dirp) {
            ch = ch.max(i32::from(chf.spans[a2].y));
            regs[2] = key(a2);
        }
    }
    if let Some((ax, az, ai)) = chf.neighbor(x, z, i, dirp) {
        ch = ch.max(i32::from(chf.spans[ai].y));
        regs[3] = key(ai);
        if let Some((_, _, a2)) = chf.neighbor(ax, az, ai, dir) {
            ch = ch.max(i32::from(chf.spans[a2].y));
            regs[2] = key(a2);
        }
    }
    let border = u32::from(BORDER_REG);
    let mut is_border = false;
    for j in 0..4 {
        let a = j;
        let b = (j + 1) & 3;
        let c = (j + 2) & 3;
        let d = (j + 3) & 3;
        let two_same_exts = (regs[a] & regs[b] & border) != 0 && regs[a] == regs[b];
        let two_ints = ((regs[c] | regs[d]) & border) == 0;
        let ints_same_area = (regs[c] >> 16) == (regs[d] >> 16);
        let no_zeros = regs.iter().all(|&r| r != 0);
        if two_same_exts && two_ints && ints_same_area && no_zeros {
            is_border = true;
            break;
        }
    }
    (ch, is_border)
}

fn walk_contour(
    chf: &CompactHeightfield,
    mut x: i32,
    mut z: i32,
    mut i: usize,
    flags: &mut [u8],
    out: &mut Vec<[i32; 4]>,
) {
    let mut dir = 0usize;
    while flags[i] & (1 << dir) == 0 {
        dir += 1;
    }
    let start_dir = dir;
    let start_i = i;
    let area = chf.areas[i];
    for _ in 0..40_000 {
        if flags[i] & (1 << dir) != 0 {
            let (py, is_border) = corner_height(chf, x, z, i, dir);
            let mut px = x;
            let mut pz = z;
            match dir {
                0 => pz += 1,
                1 => {
                    px += 1;
                    pz += 1;
                }
                2 => px += 1,
                _ => {}
            }
            let mut r = 0i32;
            let mut area_border = false;
            if let Some((_, _, ai)) = chf.neighbor(x, z, i, dir) {
                r = i32::from(chf.regs[ai]);
                if area != chf.areas[ai] {
                    area_border = true;
                }
            }
            if is_border {
                r |= BORDER_VERTEX;
            }
            if area_border {
                r |= AREA_BORDER;
            }
            out.push([px, py, pz, r]);
            flags[i] &= !(1 << dir);
            dir = (dir + 1) & 3;
        } else {
            let Some((nx, nz, ni)) = chf.neighbor(x, z, i, dir) else {
                // Cannot happen for a consistent region map; stop rather than loop.
                return;
            };
            x = nx;
            z = nz;
            i = ni;
            dir = (dir + 3) & 3;
        }
        if start_i == i && start_dir == dir {
            break;
        }
    }
}

fn dist_pt_seg_sq(x: i32, z: i32, px: i32, pz: i32, qx: i32, qz: i32) -> f32 {
    let pqx = (qx - px) as f32;
    let pqz = (qz - pz) as f32;
    let mut dx = (x - px) as f32;
    let mut dz = (z - pz) as f32;
    let d = pqx * pqx + pqz * pqz;
    let mut t = pqx * dx + pqz * dz;
    if d > 0.0 {
        t /= d;
    }
    t = t.clamp(0.0, 1.0);
    dx = px as f32 + t * pqx - x as f32;
    dz = pz as f32 + t * pqz - z as f32;
    dx * dx + dz * dz
}

/// Simplifies a raw outline. Output vertices carry, in `[3]`, the raw index while being
/// built and the neighbour flags at the end.
fn simplify_contour(pts: &[[i32; 4]], max_error: f32, max_edge_len: i32) -> Vec<[i32; 4]> {
    let pn = pts.len();
    if pn == 0 {
        return Vec::new();
    }
    // [x, y, z, raw index]
    let mut s: Vec<[i32; 4]> = Vec::new();
    let has_connections = pts.iter().any(|p| p[3] & REG_MASK != 0);
    if has_connections {
        for i in 0..pn {
            let ii = (i + 1) % pn;
            let different_regs = (pts[i][3] & REG_MASK) != (pts[ii][3] & REG_MASK);
            let area_borders = (pts[i][3] & AREA_BORDER) != (pts[ii][3] & AREA_BORDER);
            if different_regs || area_borders {
                s.push([pts[i][0], pts[i][1], pts[i][2], i as i32]);
            }
        }
    }
    if s.is_empty() {
        // No connections: start from the lower-left and upper-right vertices.
        let mut ll = 0;
        let mut ur = 0;
        for i in 0..pn {
            let (x, z) = (pts[i][0], pts[i][2]);
            if x < pts[ll][0] || (x == pts[ll][0] && z < pts[ll][2]) {
                ll = i;
            }
            if x > pts[ur][0] || (x == pts[ur][0] && z > pts[ur][2]) {
                ur = i;
            }
        }
        s.push([pts[ll][0], pts[ll][1], pts[ll][2], ll as i32]);
        if ur != ll {
            s.push([pts[ur][0], pts[ur][1], pts[ur][2], ur as i32]);
        }
    }
    // Add the raw points farthest from the simplified edges until all are within error.
    let max_err_sq = max_error * max_error;
    let mut i = 0;
    let mut guard = 0;
    while i < s.len() && guard < 100_000 {
        guard += 1;
        let ii = (i + 1) % s.len();
        let (mut ax, mut az, ai) = (s[i][0], s[i][2], s[i][3] as usize);
        let (mut bx, mut bz, bi) = (s[ii][0], s[ii][2], s[ii][3] as usize);
        let (cinc, mut ci, endi);
        if bx > ax || (bx == ax && bz > az) {
            cinc = 1;
            ci = (ai + cinc) % pn;
            endi = bi;
        } else {
            cinc = pn - 1;
            ci = (bi + cinc) % pn;
            endi = ai;
            std::mem::swap(&mut ax, &mut bx);
            std::mem::swap(&mut az, &mut bz);
        }
        let mut maxd = 0.0f32;
        let mut maxi: Option<usize> = None;
        if pts[ci][3] & REG_MASK == 0 || pts[ci][3] & AREA_BORDER != 0 {
            while ci != endi {
                let d = dist_pt_seg_sq(pts[ci][0], pts[ci][2], ax, az, bx, bz);
                if d > maxd {
                    maxd = d;
                    maxi = Some(ci);
                }
                ci = (ci + cinc) % pn;
            }
        }
        match maxi {
            Some(m) if maxd > max_err_sq => {
                s.insert(i + 1, [pts[m][0], pts[m][1], pts[m][2], m as i32]);
            }
            _ => i += 1,
        }
    }
    // Split long wall edges.
    if max_edge_len > 0 {
        let mut i = 0;
        let mut guard = 0;
        while i < s.len() && guard < 100_000 {
            guard += 1;
            let ii = (i + 1) % s.len();
            let (ax, az, ai) = (s[i][0], s[i][2], s[i][3] as usize);
            let (bx, bz, bi) = (s[ii][0], s[ii][2], s[ii][3] as usize);
            let ci = (ai + 1) % pn;
            let tess = pts[ci][3] & REG_MASK == 0 || pts[ci][3] & AREA_BORDER != 0;
            let mut maxi: Option<usize> = None;
            if tess {
                let dx = bx - ax;
                let dz = bz - az;
                if dx * dx + dz * dz > max_edge_len * max_edge_len {
                    let n = if bi < ai { bi + pn - ai } else { bi - ai };
                    if n > 1 {
                        maxi = Some(if bx > ax || (bx == ax && bz > az) {
                            (ai + n / 2) % pn
                        } else {
                            (ai + n.div_ceil(2)) % pn
                        });
                    }
                }
            }
            match maxi {
                Some(m) => s.insert(i + 1, [pts[m][0], pts[m][1], pts[m][2], m as i32]),
                None => i += 1,
            }
        }
    }
    // Store the neighbour flags of each simplified edge.
    for v in &mut s {
        let bi = v[3] as usize;
        let ai = (bi + 1) % pn;
        v[3] = (pts[ai][3] & (REG_MASK | AREA_BORDER)) | (pts[bi][3] & BORDER_VERTEX);
    }
    s
}

fn remove_degenerate_segments(s: &mut Vec<[i32; 4]>) {
    let mut i = 0;
    while i < s.len() && s.len() > 1 {
        let ni = (i + 1) % s.len();
        if s[i][0] == s[ni][0] && s[i][2] == s[ni][2] {
            s.remove(ni);
            if ni < i {
                // Wrapped around: the removed vertex was the first one.
                i = i.saturating_sub(1);
            }
        } else {
            i += 1;
        }
    }
}

// ---------------------------------------------------------------- holes

fn area2(a: [i32; 4], b: [i32; 4], c: [i32; 4]) -> i64 {
    (i64::from(b[2]) - i64::from(a[2])) * (i64::from(c[0]) - i64::from(a[0]))
        - (i64::from(b[0]) - i64::from(a[0])) * (i64::from(c[2]) - i64::from(a[2]))
}

fn left(a: [i32; 4], b: [i32; 4], c: [i32; 4]) -> bool {
    area2(a, b, c) > 0
}

fn left_on(a: [i32; 4], b: [i32; 4], c: [i32; 4]) -> bool {
    area2(a, b, c) >= 0
}

fn same_xz(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] == b[0] && a[2] == b[2]
}

/// Do segments `a b` and `c d` intersect properly (excluding shared endpoints)?
fn segments_cross(a: [i32; 4], b: [i32; 4], c: [i32; 4], d: [i32; 4]) -> bool {
    if same_xz(a, c) || same_xz(a, d) || same_xz(b, c) || same_xz(b, d) {
        return false;
    }
    let d1 = area2(a, b, c);
    let d2 = area2(a, b, d);
    let d3 = area2(c, d, a);
    let d4 = area2(c, d, b);
    if ((d1 > 0 && d2 < 0) || (d1 < 0 && d2 > 0)) && ((d3 > 0 && d4 < 0) || (d3 < 0 && d4 > 0)) {
        return true;
    }
    let on = |p: [i32; 4], q: [i32; 4], r: [i32; 4], d: i64| {
        d == 0
            && r[0] >= p[0].min(q[0])
            && r[0] <= p[0].max(q[0])
            && r[2] >= p[2].min(q[2])
            && r[2] <= p[2].max(q[2])
    };
    on(a, b, c, d1) || on(a, b, d, d2) || on(c, d, a, d3) || on(c, d, b, d4)
}

/// Is `p` inside the angle of the (counter-clockwise) polygon at vertex `i`?
fn in_cone(verts: &[[i32; 4]], i: usize, p: [i32; 4]) -> bool {
    let n = verts.len();
    let pi = verts[i];
    let pnext = verts[(i + 1) % n];
    let pprev = verts[(i + n - 1) % n];
    if left_on(pprev, pi, pnext) {
        left(pi, p, pprev) && left(p, pi, pnext)
    } else {
        !(left_on(pi, p, pnext) && left_on(p, pi, pprev))
    }
}

fn crosses_contour(a: [i32; 4], b: [i32; 4], verts: &[[i32; 4]]) -> bool {
    let n = verts.len();
    (0..n).any(|k| segments_cross(a, b, verts[k], verts[(k + 1) % n]))
}

/// Bridges the holes of each region into its outline so every region is one simple
/// polygon (with the bridge edges doubled).
fn merge_holes(contours: &mut Vec<Contour>) {
    let has_holes = contours.iter().any(|c| signed_area2(&c.verts) < 0);
    if !has_holes {
        return;
    }
    let mut holes: Vec<Contour> = Vec::new();
    let mut outlines: Vec<Contour> = Vec::new();
    for c in contours.drain(..) {
        if signed_area2(&c.verts) < 0 {
            holes.push(c);
        } else {
            outlines.push(c);
        }
    }
    // Leftmost hole first (deterministic).
    let leftmost = |c: &Contour| {
        let mut best = 0;
        for (i, v) in c.verts.iter().enumerate() {
            let b = c.verts[best];
            if v[0] < b[0] || (v[0] == b[0] && v[2] < b[2]) {
                best = i;
            }
        }
        best
    };
    holes.sort_by_key(|h| {
        let v = h.verts[leftmost(h)];
        (v[0], v[2], h.region)
    });
    for hi in 0..holes.len() {
        let hole = holes[hi].clone();
        let hv_index = leftmost(&hole);
        let hv = hole.verts[hv_index];
        // Candidate outlines of the same region, then any outline that contains the hole.
        let mut best: Option<(usize, usize, i64)> = None;
        for (oi, o) in outlines.iter().enumerate() {
            if o.region != hole.region {
                continue;
            }
            for (vi, &ov) in o.verts.iter().enumerate() {
                if !in_cone(&o.verts, vi, hv) {
                    continue;
                }
                if crosses_contour(ov, hv, &o.verts)
                    || crosses_contour(ov, hv, &hole.verts)
                    || holes[hi + 1..]
                        .iter()
                        .any(|h| crosses_contour(ov, hv, &h.verts))
                {
                    continue;
                }
                let dx = i64::from(ov[0] - hv[0]);
                let dz = i64::from(ov[2] - hv[2]);
                let d = dx * dx + dz * dz;
                if best.is_none_or(|(_, _, bd)| d < bd) {
                    best = Some((oi, vi, d));
                }
            }
        }
        let Some((oi, vi, _)) = best else {
            // No valid bridge: drop the hole (the polygons will cover it, which only
            // happens for degenerate voxel shapes).
            continue;
        };
        let o = &outlines[oi];
        let na = o.verts.len();
        let nb = hole.verts.len();
        let mut merged = Vec::with_capacity(na + nb + 2);
        for k in 0..=na {
            merged.push(o.verts[(vi + k) % na]);
        }
        for k in 0..=nb {
            merged.push(hole.verts[(hv_index + k) % nb]);
        }
        outlines[oi].verts = merged;
    }
    *contours = outlines;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: i32, z: i32) -> [i32; 4] {
        [x, 0, z, 0]
    }

    #[test]
    fn outline_winding_is_positive() {
        // The order walk_contour produces for one cell.
        let cell = [v(0, 1), v(1, 1), v(1, 0), v(0, 0)];
        assert!(signed_area2(&cell) > 0);
    }

    #[test]
    fn simplify_square_outline_without_neighbours() {
        let mut raw = Vec::new();
        for x in 0..4 {
            raw.push([x, 0, 4, 0]);
        }
        for z in (1..=4).rev() {
            raw.push([4, 0, z, 0]);
        }
        for x in (1..=4).rev() {
            raw.push([x, 0, 0, 0]);
        }
        for z in 0..4 {
            raw.push([0, 0, z, 0]);
        }
        let s = simplify_contour(&raw, 0.5, 0);
        assert_eq!(s.len(), 4, "{s:?}");
    }

    #[test]
    fn segment_crossing() {
        assert!(segments_cross(v(0, 0), v(2, 2), v(0, 2), v(2, 0)));
        assert!(!segments_cross(v(0, 0), v(1, 1), v(1, 1), v(2, 0)));
        assert!(!segments_cross(v(0, 0), v(1, 0), v(0, 1), v(1, 1)));
    }

    #[test]
    fn degenerate_segments_are_removed() {
        let mut s = vec![v(0, 0), v(0, 0), v(1, 0), v(1, 1), v(0, 0)];
        remove_degenerate_segments(&mut s);
        assert_eq!(s, vec![v(1, 0), v(1, 1), v(0, 0)]);
    }
}
