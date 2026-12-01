//! Wireframe edge lists for the wireframe debug view.
//!
//! WebGPU has no portable line polygon mode and no barycentric builtin, so the wireframe
//! overlay draws each mesh's unique triangle edges as a line list. The edge list is derived
//! from the index buffer the first time a mesh is shown in wireframe (read back once), so
//! meshes that are never inspected cost no memory.

use std::collections::HashSet;

/// Unique undirected edges of a triangle list as line-list indices (`[a, b, a, c, ...]`), in
/// first-seen order. Degenerate edges (`a == b`) and a trailing partial triangle are skipped.
pub(crate) fn edge_list(indices: &[u32]) -> Vec<u32> {
    let mut seen: HashSet<(u32, u32)> = HashSet::with_capacity(indices.len());
    let mut out = Vec::with_capacity(indices.len() * 2);
    for &[i0, i1, i2] in indices.as_chunks::<3>().0 {
        for (a, b) in [(i0, i1), (i1, i2), (i2, i0)] {
            if a == b {
                continue;
            }
            if seen.insert((a.min(b), a.max(b))) {
                out.push(a);
                out.push(b);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_edges_appear_once() {
        // A quad made of two triangles shares its diagonal: 5 unique edges.
        let quad = [0, 1, 2, 0, 2, 3];
        let edges = edge_list(&quad);
        assert_eq!(edges.len(), 10);
        let pairs: Vec<(u32, u32)> = edges
            .chunks(2)
            .map(|e| (e[0].min(e[1]), e[0].max(e[1])))
            .collect();
        assert_eq!(pairs.iter().filter(|p| **p == (0, 2)).count(), 1);
        // Degenerate triangles and partial trailing triangles add nothing.
        assert!(edge_list(&[4, 4, 4, 1, 2]).is_empty());
        assert_eq!(edge_list(&[0, 0, 1]), vec![0, 1]);
    }
}
