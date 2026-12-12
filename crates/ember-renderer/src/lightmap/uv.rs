//! Lightmap UVs: charts cut from a mesh's triangles, flattened, and packed into pages.
//!
//! A lightmap texel must belong to exactly one spot on one surface, so the second UV set
//! cannot reuse a model's texture coordinates (they tile, mirror and overlap). The charts
//! are made in world space, per object, at bake time:
//!
//! * **Charts.** Triangles are grown into a chart across shared edges (vertices welded by
//!   position, so UV and normal seams do not split it) while their normals stay within
//!   [`CHART_ANGLE_DEGREES`] of both the seed triangle's and the chart's area-weighted
//!   average normal. Hard edges (a box's corners) therefore always cut, and a smooth
//!   surface is cut into patches that flatten with little stretch.
//! * **Flattening.** A chart is projected onto the plane of its average normal. Every
//!   triangle faces the same side of that plane (the angle limit is below 90°), so no
//!   triangle folds over. The flat chart is turned to the orientation of the smallest
//!   bounding rectangle (rotating calipers over its convex hull): walls and floors become
//!   axis-aligned rectangles that pack without waste.
//! * **Vertices.** A vertex used by triangles of several charts is split, one copy per
//!   chart, so the result is a new index list over copies of the source vertices
//!   ([`Charts::source_vertex`]).
//! * **Packing.** [`pack_atlas`] places every object's charts, at the requested texels per
//!   metre and with padding around each chart, with a skyline packer into square pages. An
//!   object's charts all go to one page (a draw samples one page); an object too large for
//!   a page is scaled down until it fits.

use std::collections::{HashMap, VecDeque};

use glam::{Vec2, Vec3};

/// Largest angle (degrees) between a triangle's normal and its chart's seed and average
/// normals.
pub const CHART_ANGLE_DEGREES: f32 = 50.0;

/// Triangles with less area than this (square metres) have no reliable normal: they join a
/// neighbour's chart.
const DEGENERATE_AREA: f32 = 1e-12;

/// A mesh cut into flat charts (see the module docs).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Charts {
    /// For each output vertex, the source vertex it copies.
    pub source_vertex: Vec<u32>,
    /// Triangle list over the output vertices (same triangle order as the source).
    pub indices: Vec<u32>,
    /// For each output vertex, its position on its chart in metres (the chart's bounding
    /// rectangle starts at the origin).
    pub local: Vec<Vec2>,
    /// For each output vertex, its chart.
    pub chart: Vec<u32>,
    /// Size of each chart's bounding rectangle in metres.
    pub sizes: Vec<Vec2>,
}

/// Cuts the triangles `indices` over `positions` (world space) into charts. Triangles with
/// an index out of range are dropped.
#[must_use]
pub fn build_charts(positions: &[Vec3], indices: &[u32]) -> Charts {
    let tris: Vec<[u32; 3]> = indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|t| [t[0], t[1], t[2]])
        .filter(|t| t.iter().all(|&i| (i as usize) < positions.len()))
        .collect();
    if tris.is_empty() {
        return Charts::default();
    }
    let p = |i: u32| positions[i as usize];
    let normals: Vec<(Vec3, f32)> = tris
        .iter()
        .map(|t| {
            let c = (p(t[1]) - p(t[0])).cross(p(t[2]) - p(t[0]));
            let area = 0.5 * c.length();
            if area > DEGENERATE_AREA && c.is_finite() {
                (c.normalize(), area)
            } else {
                (Vec3::ZERO, 0.0)
            }
        })
        .collect();
    let neighbours = triangle_neighbours(positions, &tris);
    let cos_max = CHART_ANGLE_DEGREES.to_radians().cos();
    let mut chart_of = vec![u32::MAX; tris.len()];
    let mut chart_normals: Vec<Vec3> = Vec::new();
    let mut queue = VecDeque::new();
    for seed in 0..tris.len() {
        if chart_of[seed] != u32::MAX || normals[seed].1 == 0.0 {
            continue;
        }
        let chart = chart_normals.len() as u32;
        let seed_normal = normals[seed].0;
        let mut sum = seed_normal * normals[seed].1;
        chart_of[seed] = chart;
        queue.push_back(seed);
        while let Some(t) = queue.pop_front() {
            for &n in &neighbours[t] {
                let n = n as usize;
                let (normal, area) = normals[n];
                if chart_of[n] != u32::MAX || area == 0.0 {
                    continue;
                }
                let average = sum.normalize_or_zero();
                if normal.dot(seed_normal) >= cos_max && normal.dot(average) >= cos_max {
                    chart_of[n] = chart;
                    sum += normal * area;
                    queue.push_back(n);
                }
            }
        }
        chart_normals.push(sum.normalize_or(seed_normal));
    }
    // Degenerate triangles join a neighbour's chart (repeatedly, for strips of them), or
    // make one of their own when isolated.
    loop {
        let mut changed = false;
        for t in 0..tris.len() {
            if chart_of[t] == u32::MAX
                && let Some(&n) = neighbours[t]
                    .iter()
                    .find(|&&n| chart_of[n as usize] != u32::MAX)
            {
                chart_of[t] = chart_of[n as usize];
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for c in &mut chart_of {
        if *c == u32::MAX {
            *c = chart_normals.len() as u32;
            chart_normals.push(Vec3::Y);
        }
    }
    // Split vertices per chart.
    let mut out = Charts::default();
    let mut copies: HashMap<(u32, u32), u32> = HashMap::new();
    for (t, tri) in tris.iter().enumerate() {
        let chart = chart_of[t];
        for &v in tri {
            let index = *copies.entry((v, chart)).or_insert_with(|| {
                out.source_vertex.push(v);
                out.chart.push(chart);
                (out.source_vertex.len() - 1) as u32
            });
            out.indices.push(index);
        }
    }
    // Flatten each chart and turn it to its smallest bounding rectangle.
    let mut members: Vec<Vec<u32>> = vec![Vec::new(); chart_normals.len()];
    for (v, &c) in out.chart.iter().enumerate() {
        members[c as usize].push(v as u32);
    }
    out.local = vec![Vec2::ZERO; out.source_vertex.len()];
    out.sizes = vec![Vec2::ZERO; chart_normals.len()];
    for (c, verts) in members.iter().enumerate() {
        let (u, v) = chart_normals[c].any_orthonormal_pair();
        let flat: Vec<Vec2> = verts
            .iter()
            .map(|&i| {
                let q = p(out.source_vertex[i as usize]);
                Vec2::new(q.dot(u), q.dot(v))
            })
            .collect();
        let axis = best_axis(&flat);
        let turned: Vec<Vec2> = flat
            .iter()
            .map(|q| Vec2::new(q.dot(axis), q.perp_dot(axis)))
            .collect();
        let (lo, hi) = bounds(&turned);
        for (&i, q) in verts.iter().zip(&turned) {
            out.local[i as usize] = *q - lo;
        }
        out.sizes[c] = hi - lo;
    }
    out
}

/// For each triangle, the triangles sharing an edge with it (vertices welded by position).
fn triangle_neighbours(positions: &[Vec3], tris: &[[u32; 3]]) -> Vec<Vec<u32>> {
    // Weld by quantized position (0.01 mm).
    let mut welded: HashMap<[i64; 3], u32> = HashMap::new();
    let weld: Vec<u32> = positions
        .iter()
        .map(|q| {
            let key = (*q * 1e5).round().as_i64vec3().to_array();
            let next = welded.len() as u32;
            *welded.entry(key).or_insert(next)
        })
        .collect();
    let mut edges: Vec<(u32, u32, u32)> = Vec::with_capacity(tris.len() * 3);
    for (t, tri) in tris.iter().enumerate() {
        for k in 0..3 {
            let a = weld[tri[k] as usize];
            let b = weld[tri[(k + 1) % 3] as usize];
            if a != b {
                edges.push((a.min(b), a.max(b), t as u32));
            }
        }
    }
    edges.sort_unstable();
    let mut neighbours = vec![Vec::new(); tris.len()];
    let mut start = 0;
    while start < edges.len() {
        let mut end = start + 1;
        while end < edges.len() && edges[end].0 == edges[start].0 && edges[end].1 == edges[start].1
        {
            end += 1;
        }
        for i in start..end {
            for j in start..end {
                let (a, b) = (edges[i].2, edges[j].2);
                if a != b && !neighbours[a as usize].contains(&b) {
                    neighbours[a as usize].push(b);
                }
            }
        }
        start = end;
    }
    neighbours
}

/// The unit direction that, used as the first axis, gives `points` their smallest bounding
/// rectangle (rotating calipers over the convex hull).
fn best_axis(points: &[Vec2]) -> Vec2 {
    let hull = convex_hull(points);
    let mut best = (f32::INFINITY, Vec2::X);
    let n = hull.len();
    for i in 0..n {
        let edge = hull[(i + 1) % n] - hull[i];
        let Some(axis) = edge.try_normalize() else {
            continue;
        };
        let turned: Vec<Vec2> = hull
            .iter()
            .map(|q| Vec2::new(q.dot(axis), q.perp_dot(axis)))
            .collect();
        let (lo, hi) = bounds(&turned);
        let size = hi - lo;
        // Prefer the wider-than-tall orientation on ties: deterministic, packs in rows.
        let area = size.x * size.y;
        if area < best.0 * (1.0 - 1e-5) {
            best = (area, if size.x >= size.y { axis } else { axis.perp() });
        }
    }
    best.1
}

/// Convex hull (Andrew's monotone chain), counter-clockwise, without collinear points.
fn convex_hull(points: &[Vec2]) -> Vec<Vec2> {
    let mut pts: Vec<Vec2> = points.iter().copied().filter(|p| p.is_finite()).collect();
    pts.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    pts.dedup();
    if pts.len() < 3 {
        return pts;
    }
    let cross = |o: Vec2, a: Vec2, b: Vec2| (a - o).perp_dot(b - o);
    let mut hull: Vec<Vec2> = Vec::with_capacity(pts.len() * 2);
    for &p in pts.iter().chain(pts.iter().rev().skip(1)) {
        while hull.len() >= 2 && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
            hull.pop();
        }
        hull.push(p);
    }
    hull.pop();
    hull
}

fn bounds(points: &[Vec2]) -> (Vec2, Vec2) {
    points.iter().fold(
        (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
        |(lo, hi), q| (lo.min(*q), hi.max(*q)),
    )
}

/// One object's charts for [`pack_atlas`].
#[derive(Clone, Debug, PartialEq)]
pub struct PackObject {
    /// Chart sizes in metres ([`Charts::sizes`]).
    pub sizes: Vec<Vec2>,
    /// Texels per metre wanted for this object.
    pub density: f32,
}

/// Where [`pack_atlas`] put one object.
#[derive(Clone, Debug, PartialEq)]
pub struct PackedObject {
    /// The page holding all its charts.
    pub page: u32,
    /// Texels per metre it got (less than asked when it had to shrink to fit a page).
    pub density: f32,
    /// Texel position of each chart's interior (padding excluded) on the page.
    pub origins: Vec<[u32; 2]>,
}

/// The result of [`pack_atlas`].
#[derive(Clone, Debug, PartialEq)]
pub struct Atlas {
    /// Number of pages used.
    pub pages: u32,
    /// Per object, in input order.
    pub objects: Vec<PackedObject>,
}

/// Interior size in texels of a chart of `size` metres at `density`: at least one texel.
#[must_use]
pub fn chart_texels(size: Vec2, density: f32) -> [u32; 2] {
    let t = |v: f32| {
        let v = (v * density).ceil();
        if v.is_finite() {
            v.clamp(1.0, 65_536.0) as u32
        } else {
            1
        }
    };
    [t(size.x), t(size.y)]
}

/// Packs every object's charts into pages of `page_size`² texels with `padding` texels on
/// each side of every chart (see the module docs). Objects are placed largest first;
/// each goes to the first page with room for all of its charts.
#[must_use]
pub fn pack_atlas(objects: &[PackObject], page_size: u32, padding: u32) -> Atlas {
    let page_size = page_size.max(8);
    let pad = padding.min(page_size / 8);
    let mut order: Vec<usize> = (0..objects.len()).collect();
    let area = |o: &PackObject| -> f64 {
        o.sizes
            .iter()
            .map(|s| f64::from(s.x * s.y) * f64::from(o.density).powi(2))
            .sum()
    };
    order.sort_by(|&a, &b| {
        area(&objects[b])
            .total_cmp(&area(&objects[a]))
            .then(a.cmp(&b))
    });
    let mut pages: Vec<Skyline> = Vec::new();
    let mut placed: Vec<Option<PackedObject>> = vec![None; objects.len()];
    for index in order {
        let object = &objects[index];
        let mut density = if object.density.is_finite() && object.density > 0.0 {
            object.density
        } else {
            1.0
        };
        loop {
            let rects: Vec<[u32; 2]> = object
                .sizes
                .iter()
                .map(|s| {
                    let [w, h] = chart_texels(*s, density);
                    [w + 2 * pad, h + 2 * pad]
                })
                .collect();
            let fits_page = rects.iter().all(|r| r[0] <= page_size && r[1] <= page_size);
            let mut done = None;
            if fits_page {
                for (page, sky) in pages.iter_mut().enumerate() {
                    if let Some(origins) = place_all(sky, &rects) {
                        done = Some((page as u32, origins));
                        break;
                    }
                }
                if done.is_none() {
                    let mut sky = Skyline::new(page_size);
                    if let Some(origins) = place_all(&mut sky, &rects) {
                        pages.push(sky);
                        done = Some((pages.len() as u32 - 1, origins));
                    }
                }
            }
            if let Some((page, origins)) = done {
                placed[index] = Some(PackedObject {
                    page,
                    density,
                    origins: origins.iter().map(|o| [o[0] + pad, o[1] + pad]).collect(),
                });
                break;
            }
            // Too large for one page: shrink. One-texel charts always fit eventually.
            density *= 0.8;
        }
    }
    Atlas {
        pages: pages.len() as u32,
        objects: placed
            .into_iter()
            .map(|p| {
                p.unwrap_or(PackedObject {
                    page: 0,
                    density: 0.0,
                    origins: Vec::new(),
                })
            })
            .collect(),
    }
}

/// Places every rectangle on `sky` (tallest first), or leaves it unchanged and returns
/// `None` when they do not all fit.
fn place_all(sky: &mut Skyline, rects: &[[u32; 2]]) -> Option<Vec<[u32; 2]>> {
    let mut order: Vec<usize> = (0..rects.len()).collect();
    order.sort_by(|&a, &b| {
        rects[b][1]
            .cmp(&rects[a][1])
            .then(rects[b][0].cmp(&rects[a][0]))
            .then(a.cmp(&b))
    });
    let mut trial = sky.clone();
    let mut origins = vec![[0, 0]; rects.len()];
    for i in order {
        origins[i] = trial.insert(rects[i][0], rects[i][1])?;
    }
    *sky = trial;
    Some(origins)
}

/// Bottom-left skyline packer over a square page.
#[derive(Clone, Debug)]
struct Skyline {
    size: u32,
    /// Segments (x, height, width), left to right, covering the page's width.
    segments: Vec<(u32, u32, u32)>,
}

impl Skyline {
    fn new(size: u32) -> Self {
        Self {
            size,
            segments: vec![(0, 0, size)],
        }
    }

    /// Places a `w` × `h` rectangle at the lowest, then leftmost, spot.
    fn insert(&mut self, w: u32, h: u32) -> Option<[u32; 2]> {
        if w == 0 || h == 0 || w > self.size || h > self.size {
            return None;
        }
        let mut best: Option<(u32, u32, usize)> = None;
        for start in 0..self.segments.len() {
            let x = self.segments[start].0;
            if x + w > self.size {
                break;
            }
            let mut y = 0;
            let mut covered = 0;
            let mut i = start;
            while covered < w {
                let (_, sy, sw) = self.segments[i];
                y = y.max(sy);
                covered += sw;
                i += 1;
            }
            if y + h <= self.size && best.is_none_or(|(by, bx, _)| (y, x) < (by, bx)) {
                best = Some((y, x, start));
            }
        }
        let (y, x, start) = best?;
        // Replace the covered span with the new top.
        let end = x + w;
        let mut kept: Vec<(u32, u32, u32)> = self.segments[..start].to_vec();
        kept.push((x, y + h, w));
        for &(sx, sy, sw) in &self.segments[start..] {
            let s_end = sx + sw;
            if s_end <= end {
                continue;
            }
            let nx = sx.max(end);
            kept.push((nx, sy, s_end - nx));
        }
        // Merge neighbours of equal height.
        let mut merged: Vec<(u32, u32, u32)> = Vec::with_capacity(kept.len());
        for s in kept {
            match merged.last_mut() {
                Some(last) if last.1 == s.1 => last.2 += s.2,
                _ => merged.push(s),
            }
        }
        self.segments = merged;
        Some([x, y])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MeshData;

    fn world(mesh: &MeshData, scale: Vec3) -> Vec<Vec3> {
        mesh.vertices
            .iter()
            .map(|v| Vec3::from_array(v.position) * scale)
            .collect()
    }

    #[test]
    fn a_cube_becomes_six_square_charts() {
        let cube = MeshData::cube(1.0);
        let charts = build_charts(&world(&cube, Vec3::ONE), &cube.indices);
        assert_eq!(charts.sizes.len(), 6);
        for s in &charts.sizes {
            assert!((s.x - 1.0).abs() < 1e-4 && (s.y - 1.0).abs() < 1e-4, "{s}");
        }
        assert_eq!(charts.indices.len(), cube.indices.len());
    }

    #[test]
    fn a_stretched_wall_keeps_its_proportions_in_metres() {
        let cube = MeshData::cube(1.0);
        let charts = build_charts(&world(&cube, Vec3::new(8.0, 3.0, 0.25)), &cube.indices);
        let mut sizes: Vec<(i32, i32)> = charts
            .sizes
            .iter()
            .map(|s| ((s.x * 100.0).round() as i32, (s.y * 100.0).round() as i32))
            .collect();
        sizes.sort_unstable();
        assert_eq!(
            sizes,
            vec![
                (300, 25),
                (300, 25),
                (800, 25),
                (800, 25),
                (800, 300),
                (800, 300)
            ]
        );
    }

    #[test]
    fn a_smooth_sphere_is_cut_into_patches_that_do_not_fold() {
        let sphere = MeshData::uv_sphere(1.0, 32, 16);
        let pos = world(&sphere, Vec3::ONE);
        let charts = build_charts(&pos, &sphere.indices);
        assert!(charts.sizes.len() > 6, "{} charts", charts.sizes.len());
        // Within a chart every triangle keeps one winding (no fold-overs).
        let mut winding: HashMap<u32, f32> = HashMap::new();
        for t in charts.indices.as_chunks::<3>().0.iter() {
            let [a, b, c] = [t[0], t[1], t[2]].map(|i| charts.local[i as usize]);
            let area = (b - a).perp_dot(c - a);
            if area.abs() < 1e-9 {
                continue;
            }
            let chart = charts.chart[t[0] as usize];
            let sign = *winding.entry(chart).or_insert(area.signum());
            assert_eq!(sign, area.signum(), "chart {chart} folds");
        }
    }

    #[test]
    fn packing_never_overlaps_and_keeps_the_padding() {
        let objects: Vec<PackObject> = (0..40)
            .map(|i| PackObject {
                sizes: vec![
                    Vec2::new(1.0 + (i % 7) as f32, 0.5 + (i % 3) as f32),
                    Vec2::new(0.3, 0.3),
                ],
                density: 8.0,
            })
            .collect();
        let pad = 2;
        let atlas = pack_atlas(&objects, 128, pad);
        assert!(atlas.pages >= 1);
        let mut used: Vec<(u32, [u32; 4])> = Vec::new();
        for (o, placed) in objects.iter().zip(&atlas.objects) {
            for (s, origin) in o.sizes.iter().zip(&placed.origins) {
                let [w, h] = chart_texels(*s, placed.density);
                // The padded rectangle.
                let r = [origin[0] - pad, origin[1] - pad, w + 2 * pad, h + 2 * pad];
                assert!(r[0] + r[2] <= 128 && r[1] + r[3] <= 128);
                for (page, q) in &used {
                    if *page != placed.page {
                        continue;
                    }
                    let apart = r[0] + r[2] <= q[0]
                        || q[0] + q[2] <= r[0]
                        || r[1] + r[3] <= q[1]
                        || q[1] + q[3] <= r[1];
                    assert!(apart, "{r:?} overlaps {q:?}");
                }
                used.push((placed.page, r));
            }
        }
    }

    #[test]
    fn an_object_larger_than_a_page_shrinks_to_fit() {
        let objects = [PackObject {
            sizes: vec![Vec2::new(100.0, 50.0)],
            density: 8.0,
        }];
        let atlas = pack_atlas(&objects, 256, 2);
        assert_eq!(atlas.pages, 1);
        let placed = &atlas.objects[0];
        assert!(
            placed.density < 8.0 && placed.density > 1.0,
            "{}",
            placed.density
        );
        let [w, _] = chart_texels(objects[0].sizes[0], placed.density);
        assert!(w + 4 <= 256);
    }

    #[test]
    fn skyline_fills_a_page_with_equal_squares() {
        let mut sky = Skyline::new(64);
        for _ in 0..16 {
            assert!(sky.insert(16, 16).is_some());
        }
        assert!(sky.insert(1, 1).is_none());
    }
}
