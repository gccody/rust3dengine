//! Triangle meshes generated at run time by code.
//!
//! Some games build their geometry while they run: block worlds mesh each
//! chunk from its voxels, a terrain tool rebuilds the tiles a brush touched,
//! a rope or a trail rebuilds its strip every frame. Godot gives scripts
//! `ArrayMesh`/`SurfaceTool` and Unity `Mesh.SetVertices` for this. A
//! [`GeneratedMesh`] is Ember's equivalent: plain triangle arrays (positions
//! and indices, with optional normals, texture coordinates and vertex
//! colours) that a script hands over in one call (`entity.set_mesh_data`).
//!
//! It differs from [`crate::editable_mesh::EditableMesh`], the editor's
//! polygon mesh, in what it carries: per-vertex texture coordinates and
//! colours chosen by the code that made it (a texture atlas tile per block
//! face, baked ambient occlusion in the colours), not box-projected faces.
//!
//! The mesh lives in [`crate::MeshSource::Generated`], so every system that
//! follows a mesh renderer's source (drawing, mesh colliders, lightmap
//! bakes, navmesh baking, picking) follows it too, and a scene saved while
//! one exists keeps it. It is shared (`Arc`) and immutable: a script that
//! changes its geometry makes a new one, and caches keyed by the version
//! (GPU meshes, collider shapes) see the change. Equality and hashing
//! compare the exact bits, like editable meshes.
//!
//! Data from a scene file is untrusted: [`GeneratedMesh::validate`] reports
//! what is wrong and the readers never panic on a broken mesh (attribute
//! arrays of the wrong length are ignored, triangles with an index out of
//! range or a non-finite corner are skipped).

use std::hash::{Hash, Hasher};

use glam::{Vec2, Vec3, Vec4};
use serde::{Deserialize, Serialize};

/// Most vertices one generated mesh may have.
pub const MAX_GENERATED_VERTICES: usize = 1 << 20;
/// Most triangles one generated mesh may have.
pub const MAX_GENERATED_TRIANGLES: usize = 1 << 20;

/// Why a [`GeneratedMesh`] cannot be used as it is.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GeneratedMeshError {
    /// More vertices or triangles than the limits allow.
    #[error("the mesh has {count} {what} (at most {max} are supported)")]
    TooMany {
        /// `"vertices"` or `"triangles"`.
        what: &'static str,
        /// How many there are.
        count: usize,
        /// The limit.
        max: usize,
    },
    /// The index count is not a multiple of three.
    #[error("{0} indices is not a multiple of 3 (three per triangle)")]
    NotTriangles(usize),
    /// An index refers to a vertex that does not exist.
    #[error("index {position} is {index}, but the mesh has {count} vertices")]
    IndexOutOfRange {
        /// Where in the index list.
        position: usize,
        /// The index.
        index: u32,
        /// The vertex count.
        count: usize,
    },
    /// An optional attribute array has neither zero nor one entry per vertex.
    #[error("{what} has {len} entries; it must be empty or have one per vertex ({count})")]
    AttributeLength {
        /// `"normals"`, `"uvs"` or `"colors"`.
        what: &'static str,
        /// Its length.
        len: usize,
        /// The vertex count.
        count: usize,
    },
    /// A value is NaN or infinite.
    #[error("{what} {index} is NaN or infinite")]
    NonFinite {
        /// `"position"`, `"normal"`, `"uv"` or `"color"`.
        what: &'static str,
        /// Which vertex.
        index: usize,
    },
}

/// A triangle mesh made by code (see the module docs).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneratedMesh {
    /// Vertex positions in the entity's space (metres).
    pub positions: Vec<Vec3>,
    /// Unit vertex normals, one per vertex; empty to have them computed
    /// from the triangles (area-weighted over the triangles sharing a
    /// vertex, so a vertex used by one flat face gets that face's normal).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub normals: Vec<Vec3>,
    /// Texture coordinates, one per vertex; empty for all zero.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub uvs: Vec<Vec2>,
    /// Linear RGBA vertex colours multiplied with the material's base
    /// colour, one per vertex; empty for white.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub colors: Vec<Vec4>,
    /// Three vertex indices per triangle, counter-clockwise seen from the
    /// front.
    pub indices: Vec<u32>,
}

impl GeneratedMesh {
    /// A mesh from its arrays, checked with [`GeneratedMesh::validate`].
    ///
    /// # Errors
    /// The arrays do not describe a usable mesh (see [`GeneratedMeshError`]).
    pub fn new(
        positions: Vec<Vec3>,
        normals: Vec<Vec3>,
        uvs: Vec<Vec2>,
        colors: Vec<Vec4>,
        indices: Vec<u32>,
    ) -> Result<Self, GeneratedMeshError> {
        let mesh = Self {
            positions,
            normals,
            uvs,
            colors,
            indices,
        };
        mesh.validate()?;
        Ok(mesh)
    }

    /// Checks the limits, the attribute lengths, the indices and that every
    /// value is finite.
    ///
    /// # Errors
    /// The first problem found.
    pub fn validate(&self) -> Result<(), GeneratedMeshError> {
        let count = self.positions.len();
        if count > MAX_GENERATED_VERTICES {
            return Err(GeneratedMeshError::TooMany {
                what: "vertices",
                count,
                max: MAX_GENERATED_VERTICES,
            });
        }
        if !self.indices.len().is_multiple_of(3) {
            return Err(GeneratedMeshError::NotTriangles(self.indices.len()));
        }
        if self.indices.len() / 3 > MAX_GENERATED_TRIANGLES {
            return Err(GeneratedMeshError::TooMany {
                what: "triangles",
                count: self.indices.len() / 3,
                max: MAX_GENERATED_TRIANGLES,
            });
        }
        for (what, len) in [
            ("normals", self.normals.len()),
            ("uvs", self.uvs.len()),
            ("colors", self.colors.len()),
        ] {
            if len != 0 && len != count {
                return Err(GeneratedMeshError::AttributeLength { what, len, count });
            }
        }
        let finite = |what, mut ok: Box<dyn Iterator<Item = bool> + '_>| {
            ok.position(|ok| !ok).map_or(Ok(()), |index| {
                Err(GeneratedMeshError::NonFinite { what, index })
            })
        };
        finite(
            "position",
            Box::new(self.positions.iter().map(|p| p.is_finite())),
        )?;
        finite(
            "normal",
            Box::new(self.normals.iter().map(|p| p.is_finite())),
        )?;
        finite("uv", Box::new(self.uvs.iter().map(|p| p.is_finite())))?;
        finite("color", Box::new(self.colors.iter().map(|p| p.is_finite())))?;
        if let Some((position, &index)) = self
            .indices
            .iter()
            .enumerate()
            .find(|(_, i)| **i as usize >= count)
        {
            return Err(GeneratedMeshError::IndexOutOfRange {
                position,
                index,
                count,
            });
        }
        Ok(())
    }

    /// Number of triangles (whole index triples).
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// The usable triangles: every whole index triple whose corners exist
    /// and are finite.
    pub fn triangles(&self) -> impl Iterator<Item = [u32; 3]> + '_ {
        let (triangles, _) = self.indices.as_chunks::<3>();
        triangles.iter().copied().filter(|t| {
            t.iter().all(|&i| {
                self.positions
                    .get(i as usize)
                    .is_some_and(|p| p.is_finite())
            })
        })
    }

    /// The vertex normals to draw with: the mesh's own when it has one per
    /// vertex (non-finite or zero ones replaced by the computed normal),
    /// else computed from the triangles. Never zero: a vertex no triangle
    /// uses points up.
    pub fn vertex_normals(&self) -> Vec<Vec3> {
        let count = self.positions.len();
        let mut computed = vec![Vec3::ZERO; count];
        let own = self.normals.len() == count;
        let needs_computed = !own
            || self
                .normals
                .iter()
                .any(|n| !n.is_finite() || n.length_squared() < 1e-12);
        if needs_computed {
            for t in self.triangles() {
                let [a, b, c] = t.map(|i| self.positions[i as usize]);
                // Twice the area times the unit normal: bigger faces weigh more.
                let n = (b - a).cross(c - a);
                for i in t {
                    computed[i as usize] += n;
                }
            }
        }
        (0..count)
            .map(|i| {
                let given = own
                    .then(|| self.normals[i])
                    .filter(|n| n.is_finite())
                    .map(Vec3::normalize_or_zero)
                    .filter(|n| *n != Vec3::ZERO);
                given
                    .or_else(|| Some(computed[i].normalize_or_zero()))
                    .filter(|n| *n != Vec3::ZERO)
                    .unwrap_or(Vec3::Y)
            })
            .collect()
    }

    /// The texture coordinate of vertex `i` (zero without coordinates).
    pub fn uv(&self, i: usize) -> Vec2 {
        self.uvs
            .get(i)
            .filter(|_| self.uvs.len() == self.positions.len())
            .copied()
            .filter(|v| v.is_finite())
            .unwrap_or(Vec2::ZERO)
    }

    /// The colour of vertex `i` (white without colours).
    pub fn color(&self, i: usize) -> Vec4 {
        self.colors
            .get(i)
            .filter(|_| self.colors.len() == self.positions.len())
            .copied()
            .filter(|v| v.is_finite())
            .unwrap_or(Vec4::ONE)
    }

    /// Bounds of the vertices the usable triangles use, `None` without any.
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        let mut any = false;
        for t in self.triangles() {
            for i in t {
                let p = self.positions[i as usize];
                lo = lo.min(p);
                hi = hi.max(p);
                any = true;
            }
        }
        any.then_some((lo, hi))
    }

    /// Collision triangles over the mesh's vertices (non-finite ones
    /// zeroed, unusable triangles left out): what a triangle-mesh collider,
    /// the navmesh bake and the editor's ray casts use.
    pub fn collision_triangles(&self) -> (Vec<Vec3>, Vec<[u32; 3]>) {
        let vertices = self
            .positions
            .iter()
            .map(|p| if p.is_finite() { *p } else { Vec3::ZERO })
            .collect();
        (vertices, self.triangles().collect())
    }
}

fn bits<const N: usize>(v: [f32; N]) -> [u32; N] {
    v.map(f32::to_bits)
}

impl PartialEq for GeneratedMesh {
    fn eq(&self, other: &Self) -> bool {
        fn same<T: Copy, const N: usize>(a: &[T], b: &[T], arr: impl Fn(T) -> [f32; N]) -> bool {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| bits(arr(*x)) == bits(arr(*y)))
        }
        self.indices == other.indices
            && same(&self.positions, &other.positions, |v| v.to_array())
            && same(&self.normals, &other.normals, |v| v.to_array())
            && same(&self.uvs, &other.uvs, |v| v.to_array())
            && same(&self.colors, &other.colors, |v| v.to_array())
    }
}

impl Eq for GeneratedMesh {}

impl Hash for GeneratedMesh {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.positions.len().hash(state);
        for p in &self.positions {
            bits(p.to_array()).hash(state);
        }
        self.normals.len().hash(state);
        for n in &self.normals {
            bits(n.to_array()).hash(state);
        }
        self.uvs.len().hash(state);
        for u in &self.uvs {
            bits(u.to_array()).hash(state);
        }
        self.colors.len().hash(state);
        for c in &self.colors {
            bits(c.to_array()).hash(state);
        }
        self.indices.hash(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unit quad on the XZ plane facing up.
    fn quad() -> GeneratedMesh {
        GeneratedMesh::new(
            vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(0.0, 0.0, 1.0),
                Vec3::new(1.0, 0.0, 1.0),
                Vec3::new(1.0, 0.0, 0.0),
            ],
            Vec::new(),
            vec![Vec2::ZERO, Vec2::Y, Vec2::ONE, Vec2::X],
            Vec::new(),
            vec![0, 1, 2, 0, 2, 3],
        )
        .unwrap()
    }

    #[test]
    fn computed_normals_face_the_counter_clockwise_side() {
        let m = quad();
        assert_eq!(m.vertex_normals(), vec![Vec3::Y; 4]);
        assert_eq!(m.triangle_count(), 2);
        assert_eq!(m.bounds(), Some((Vec3::ZERO, Vec3::new(1.0, 0.0, 1.0))));
        assert_eq!(m.uv(2), Vec2::ONE);
        assert_eq!(m.color(2), Vec4::ONE, "white without colours");
    }

    #[test]
    fn own_normals_are_used_and_bad_ones_replaced() {
        let mut m = quad();
        m.normals = vec![Vec3::new(0.0, 2.0, 0.0), Vec3::ZERO, Vec3::X, Vec3::NAN];
        let n = m.vertex_normals();
        assert_eq!(n[0], Vec3::Y, "normalised");
        assert_eq!(n[1], Vec3::Y, "zero: computed");
        assert_eq!(n[2], Vec3::X, "kept");
        assert_eq!(n[3], Vec3::Y, "NaN: computed");
    }

    #[test]
    fn unused_vertices_point_up() {
        let mut m = quad();
        m.positions.push(Vec3::splat(5.0));
        assert_eq!(m.vertex_normals()[4], Vec3::Y);
        assert_eq!(
            m.bounds(),
            Some((Vec3::ZERO, Vec3::new(1.0, 0.0, 1.0))),
            "only vertices triangles use"
        );
    }

    #[test]
    fn validation_reports_each_problem() {
        let q = quad();
        let p = q.positions.clone();
        let e = |n: Vec<Vec3>, uv: Vec<Vec2>, c: Vec<Vec4>, i: Vec<u32>| {
            GeneratedMesh::new(p.clone(), n, uv, c, i).unwrap_err()
        };
        assert_eq!(
            e(vec![], vec![], vec![], vec![0, 1]),
            GeneratedMeshError::NotTriangles(2)
        );
        assert_eq!(
            e(vec![], vec![], vec![], vec![0, 1, 4]),
            GeneratedMeshError::IndexOutOfRange {
                position: 2,
                index: 4,
                count: 4
            }
        );
        assert_eq!(
            e(vec![Vec3::Y], vec![], vec![], vec![0, 1, 2]),
            GeneratedMeshError::AttributeLength {
                what: "normals",
                len: 1,
                count: 4
            }
        );
        assert_eq!(
            e(
                vec![],
                vec![Vec2::ZERO; 4],
                vec![Vec4::splat(f32::NAN); 4],
                vec![]
            ),
            GeneratedMeshError::NonFinite {
                what: "color",
                index: 0
            }
        );
        let mut nan = p.clone();
        nan[3] = Vec3::INFINITY;
        assert_eq!(
            GeneratedMesh::new(nan, vec![], vec![], vec![], vec![]).unwrap_err(),
            GeneratedMeshError::NonFinite {
                what: "position",
                index: 3
            }
        );
        let too_many = vec![Vec3::ZERO; MAX_GENERATED_VERTICES + 1];
        assert!(matches!(
            GeneratedMesh::new(too_many, vec![], vec![], vec![], vec![]),
            Err(GeneratedMeshError::TooMany {
                what: "vertices",
                ..
            })
        ));
    }

    #[test]
    fn broken_data_from_a_file_never_panics() {
        // As a scene file could hold it: bypasses `new`.
        let m = GeneratedMesh {
            positions: vec![Vec3::ZERO, Vec3::X, Vec3::NAN, Vec3::Z],
            normals: vec![Vec3::Y],
            uvs: vec![Vec2::ONE],
            colors: vec![Vec4::ZERO; 9],
            indices: vec![0, 1, 3, 0, 1, 2, 0, 9, 1, 3],
        };
        assert!(m.validate().is_err());
        let (vertices, triangles) = m.collision_triangles();
        assert_eq!(
            triangles,
            vec![[0, 1, 3]],
            "NaN corner, out of range, partial: skipped"
        );
        assert_eq!(vertices[2], Vec3::ZERO);
        assert_eq!(m.vertex_normals().len(), 4);
        assert_eq!(m.uv(0), Vec2::ZERO, "uvs of the wrong length are ignored");
        assert_eq!(m.color(0), Vec4::ONE);
    }

    #[test]
    fn equality_and_hash_follow_the_bits() {
        use std::collections::hash_map::DefaultHasher;
        let h = |m: &GeneratedMesh| {
            let mut s = DefaultHasher::new();
            m.hash(&mut s);
            s.finish()
        };
        let a = quad();
        let mut b = quad();
        assert_eq!(a, b);
        assert_eq!(h(&a), h(&b));
        b.uvs[0] = Vec2::new(-0.0, 0.0);
        assert_ne!(a, b, "-0 and 0 differ bitwise");
        let mut c = quad();
        c.colors = vec![Vec4::ONE; 4];
        assert_ne!(a, c, "explicit white is a different mesh");
        assert_ne!(h(&a), h(&c));
    }

    #[test]
    fn serde_round_trip_skips_empty_attributes() {
        let m = quad();
        let text = ron::to_string(&m).unwrap();
        assert!(!text.contains("normals") && !text.contains("colors"));
        let back: GeneratedMesh = ron::from_str(&text).unwrap();
        assert_eq!(back, m);
    }
}
