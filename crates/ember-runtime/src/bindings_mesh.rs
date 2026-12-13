//! Spark bindings for meshes scripts build at run time
//! ([`ember_core::generated_mesh`]).
//!
//! `entity.set_mesh_data(positions, normals, uvs, colors, indices)` turns
//! script arrays into a [`GeneratedMesh`] and makes it the entity's mesh: a
//! block world meshes its chunks with it, a terrain brush its tiles. The
//! arrays are copied and checked once per call (finite values, attribute
//! lengths, indices in range, the size limits), so a frame that does not
//! rebuild a mesh costs nothing here. Script arrays of `vec3`, `vec2` and
//! `int` keep their elements unboxed, so they are copied as whole slices
//! rather than value by value: a block-world chunk of a few thousand
//! vertices crosses in tens of microseconds.
//!
//! A mesh collider built from the entity's previous generated mesh
//! (`add_mesh_collider`) follows the new one, so gameplay code does not
//! have to rebuild the collider after each edit.

use std::sync::Arc;

use ember_core::generated_mesh::{GeneratedMesh, MAX_GENERATED_TRIANGLES, MAX_GENERATED_VERTICES};
use ember_core::glam::{Vec2, Vec3};
use ember_core::{MeshCollider, MeshColliderShape, MeshRenderer, MeshSource};
use spark::array::Array;
use spark::{HostRegistry, Type, Value};

use crate::bindings::{alive, entity, unit};
use crate::bindings_physics::vec3_list;
use crate::state::GameState;

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

/// Argument `i` as a list of at most `max` finite 2D vectors.
fn vec2_list(a: &[Value], i: usize, what: &str, max: usize) -> Result<Vec<Vec2>, String> {
    let list = a
        .get(i)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("argument {i} must be a [vec2]"))?;
    let list = list
        .try_borrow()
        .map_err(|_| format!("the {what} array is in use"))?;
    if list.len() > max {
        return Err(format!(
            "at most {max} {what} are supported, got {}",
            list.len()
        ));
    }
    // A script's `[vec2]` stores its elements unboxed: copy them at once.
    if let Array::Vec2(v) = &*list {
        return match v.iter().position(|p| !p.is_finite()) {
            Some(k) => Err(format!("{what} {k} is not a finite vec2")),
            None => Ok(v.clone()),
        };
    }
    list.iter()
        .enumerate()
        .map(|(k, v)| {
            v.as_vec2()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("{what} {k} is not a finite vec2"))
        })
        .collect()
}

/// Argument `i` as a list of at most `max` indices (non-negative ints that
/// fit 32 bits).
fn index_list(a: &[Value], i: usize, max: usize) -> Result<Vec<u32>, String> {
    let list = a
        .get(i)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("argument {i} must be an [int]"))?;
    let list = list
        .try_borrow()
        .map_err(|_| "the indices array is in use".to_string())?;
    if list.len() > max {
        return Err(format!(
            "at most {max} indices are supported, got {}",
            list.len()
        ));
    }
    let bad = |k: usize| format!("index {k} is not a non-negative int");
    // A script's `[int]` stores its elements unboxed.
    if let Array::Int(v) = &*list {
        return v
            .iter()
            .enumerate()
            .map(|(k, &x)| u32::try_from(x).map_err(|_| bad(k)))
            .collect();
    }
    list.iter()
        .enumerate()
        .map(|(k, v)| {
            v.as_int()
                .and_then(|x| u32::try_from(x).ok())
                .ok_or_else(|| bad(k))
        })
        .collect()
}

/// Makes `mesh` the mesh of entity `id` (adding a mesh renderer with the
/// default material when it has none), and points a mesh collider built
/// from its previous generated mesh at the new one.
fn set_generated_mesh(
    s: &mut GameState,
    id: ember_core::EntityId,
    mesh: GeneratedMesh,
) -> Result<(), String> {
    let mesh = MeshSource::Generated(Arc::new(mesh));
    let old = match s.world.get_mut::<MeshRenderer>(id) {
        Some(mut mr) => Some(std::mem::replace(&mut mr.mesh, mesh.clone())),
        None => None,
    };
    let Some(old) = old else {
        let mr = MeshRenderer {
            mesh,
            ..MeshRenderer::default()
        };
        return s.world.insert(id, mr).map_err(|e| e.to_string());
    };
    let MeshSource::Generated(old) = old else {
        return Ok(());
    };
    let follows = s.world.get::<MeshCollider>(id).is_some_and(|c| {
        matches!(&c.shape,
            MeshColliderShape::TriMesh { mesh: MeshSource::Generated(m) }
            | MeshColliderShape::ConvexHull { mesh: MeshSource::Generated(m) }
                if Arc::ptr_eq(m, &old))
    });
    if follows && let Some(mut c) = s.world.get_mut::<MeshCollider>(id) {
        match &mut c.shape {
            MeshColliderShape::TriMesh { mesh: m } | MeshColliderShape::ConvexHull { mesh: m } => {
                *m = mesh;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Registers every binding of this module.
pub(crate) fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.method(
        Type::Entity,
        "set_mesh_data",
        &[
            Type::array(Type::Vec3),
            Type::array(Type::Vec3),
            Type::array(Type::Vec2),
            Type::array(Type::Vec3),
            Type::array(Type::Int),
        ],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let id = entity(a, 0)?;
            alive(s, id)?;
            let max = MAX_GENERATED_VERTICES;
            let positions = vec3_list(a, 1, "positions", max)?;
            let normals = vec3_list(a, 2, "normals", max)?;
            let uvs = vec2_list(a, 3, "uvs", max)?;
            // Linear RGB, opaque; negative components are clamped to zero.
            let colors = vec3_list(a, 4, "colors", max)?
                .into_iter()
                .map(|c| c.max(Vec3::ZERO).extend(1.0))
                .collect();
            let indices = index_list(a, 5, MAX_GENERATED_TRIANGLES * 3)?;
            let mesh = GeneratedMesh::new(positions, normals, uvs, colors, indices)
                .map_err(|e| format!("set_mesh_data: {e}"))?;
            set_generated_mesh(s, id, mesh)?;
            unit()
        }
    ));
    Ok(())
}
