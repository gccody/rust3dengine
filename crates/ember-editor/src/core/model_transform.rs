//! Keeping placed instances in step with a model's import transform (scale and up axis).
//!
//! The import scale and up-axis fix are part of the asset: the runtime bakes them into the
//! model's root nodes when it loads ([`ModelImportSettings::baked_transform`]). Placed
//! instances, however, store a copy of each node's transform in their entities (the scene
//! owns them, so users can move parts around). When the import transform changes, the
//! entities of the model's root nodes must therefore be re-based from the old transform to
//! the new one, in the open scene (one undo step) and in the scenes and prefabs on disk, or
//! they would keep the old size until placed again. A part the user moved keeps its offset:
//! the change is applied relative to what is there (`new × old⁻¹ × current`).
//!
//! Older settings files applied the transform to each instance's root entity instead
//! ([`ModelImportSettings::placement_transform`]); moving such a model to baked settings takes
//! the transform off the instance roots and puts it on the root nodes, so nothing changes
//! size on the way.

use std::collections::{BTreeMap, BTreeSet};

use ember_runtime::core::glam::{Quat, Vec3};
use ember_runtime::core::world::EntityRecord;
use ember_runtime::core::{Animator, EntityId, MeshRenderer, MeshSource, Parent, Transform, World};

use super::import::ModelImportSettings;

/// A uniform scale and rotation about the origin (what an import transform is).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Similarity {
    rotation: Quat,
    scale: f32,
}

impl Similarity {
    const IDENTITY: Self = Self {
        rotation: Quat::IDENTITY,
        scale: 1.0,
    };

    fn of(t: Option<(Quat, f32)>) -> Self {
        t.map_or(Self::IDENTITY, |(rotation, scale)| Self { rotation, scale })
    }

    fn inverse(self) -> Self {
        Self {
            rotation: self.rotation.inverse(),
            scale: 1.0 / self.scale,
        }
    }

    /// `self × other`.
    fn then(self, other: Self) -> Self {
        Self {
            rotation: (self.rotation * other.rotation).normalize(),
            scale: self.scale * other.scale,
        }
    }

    fn is_identity(self) -> bool {
        (self.scale - 1.0).abs() < 1e-6 && self.rotation.abs_diff_eq(Quat::IDENTITY, 1e-6)
    }

    /// `self × t` (the transform moved into the similarity's frame).
    fn before(self, t: Transform) -> Transform {
        Transform {
            translation: self.rotation * t.translation * self.scale,
            rotation: (self.rotation * t.rotation).normalize(),
            scale: t.scale * self.scale,
        }
    }

    /// `t × self` (the similarity applied inside `t`).
    fn after(self, t: Transform) -> Transform {
        Transform {
            translation: t.translation,
            rotation: (t.rotation * self.rotation).normalize(),
            scale: t.scale * Vec3::splat(self.scale),
        }
    }
}

/// How the instances of a model change when its settings go from `old` to `new`: the
/// similarity applied in front of each root node's entity transform and the one applied
/// inside each instance root's transform. `None` when nothing changes.
pub(crate) fn rebase(
    old: &ModelImportSettings,
    new: &ModelImportSettings,
) -> Option<(Similarity, Similarity)> {
    let nodes =
        Similarity::of(new.baked_transform()).then(Similarity::of(old.baked_transform()).inverse());
    let roots = Similarity::of(old.placement_transform())
        .inverse()
        .then(Similarity::of(new.placement_transform()));
    (!nodes.is_identity() || !roots.is_identity()).then_some((nodes, roots))
}

/// One entity as far as finding a model's instances goes.
#[derive(Clone, Debug)]
pub(crate) struct InstanceEntity {
    pub(crate) id: EntityId,
    pub(crate) parent: Option<EntityId>,
    /// The node of the model this entity draws (its mesh renderer).
    pub(crate) mesh_node: Option<usize>,
    /// The node entities of the model's animator on this entity.
    pub(crate) animator_nodes: Option<Vec<EntityId>>,
}

impl InstanceEntity {
    /// The entity's part in an instance of `model` in a world.
    fn of_world(world: &World, id: EntityId, model: &str) -> Self {
        let mesh_node = world.get::<MeshRenderer>(id).and_then(|mr| match &mr.mesh {
            MeshSource::Gltf { path, node } if path == model => Some(*node),
            _ => None,
        });
        let animator_nodes = world
            .get::<Animator>(id)
            .filter(|a| a.source == model)
            .map(|a| a.nodes.clone());
        Self {
            id,
            parent: world.parent(id),
            mesh_node,
            animator_nodes,
        }
    }

    /// The entity's part in an instance of `model` in a scene or prefab file.
    fn of_record(r: &EntityRecord, model: &str) -> Self {
        let mesh_node = r.mesh_renderer.as_ref().and_then(|mr| match &mr.mesh {
            MeshSource::Gltf { path, node } if path == model => Some(*node),
            _ => None,
        });
        let animator_nodes = r
            .animator
            .as_ref()
            .filter(|a| a.source == model)
            .map(|a| a.nodes.clone());
        Self {
            id: r.id,
            parent: r.parent.map(|Parent(p)| p),
            mesh_node,
            animator_nodes,
        }
    }
}

/// The entities of `model`'s root nodes and the instance roots above them, among
/// `entities` (`parents`: the model's node parents). A root node's entity is found from any
/// entity drawing one of its descendants (walking up the node and entity hierarchies
/// together) or from an animator of the model.
pub(crate) fn instance_parts(
    parents: &[Option<usize>],
    entities: &[InstanceEntity],
) -> (BTreeSet<EntityId>, BTreeSet<EntityId>) {
    let by_id: BTreeMap<EntityId, &InstanceEntity> = entities.iter().map(|e| (e.id, e)).collect();
    let mut node_roots = BTreeSet::new();
    let mut instance_roots = BTreeSet::new();
    let n = parents.len();
    for e in entities {
        if let Some(node) = e.mesh_node.filter(|&i| i < n) {
            let (mut node, mut id) = (node, e.id);
            let mut steps = 0;
            let found = loop {
                match parents[node].filter(|&p| p < n && p != node) {
                    None => break true,
                    Some(p) => {
                        let Some(up) = by_id
                            .get(&id)
                            .and_then(|x| x.parent)
                            .filter(|p| by_id.contains_key(p))
                        else {
                            break false;
                        };
                        node = p;
                        id = up;
                    }
                }
                steps += 1;
                if steps > n {
                    break false;
                }
            };
            if found {
                node_roots.insert(id);
                if let Some(root) = by_id.get(&id).and_then(|x| x.parent) {
                    instance_roots.insert(root);
                }
            }
        }
        if let Some(nodes) = &e.animator_nodes {
            for (i, &id) in nodes.iter().enumerate() {
                if i < n && parents[i].is_none() && id.is_valid() && by_id.contains_key(&id) {
                    node_roots.insert(id);
                }
            }
            instance_roots.insert(e.id);
        }
    }
    (node_roots, instance_roots)
}

/// The new transforms of the entities of `model`'s instances (root nodes and instance roots)
/// after the import transform change `(nodes, roots)` ([`rebase`]).
pub(crate) fn rebased_transforms(
    parents: &[Option<usize>],
    entities: &[InstanceEntity],
    transforms: &BTreeMap<EntityId, Transform>,
    (nodes, roots): (Similarity, Similarity),
) -> BTreeMap<EntityId, Transform> {
    let (node_roots, instance_roots) = instance_parts(parents, entities);
    let mut out = BTreeMap::new();
    if !nodes.is_identity() {
        for id in node_roots {
            let t = transforms.get(&id).copied().unwrap_or_default();
            out.insert(id, nodes.before(t));
        }
    }
    if !roots.is_identity() {
        for id in instance_roots {
            let t = transforms.get(&id).copied().unwrap_or_default();
            out.insert(id, roots.after(t));
        }
    }
    out
}

/// [`rebased_transforms`] for the instances of `model` in a world.
pub(crate) fn rebase_world(
    world: &World,
    model: &str,
    parents: &[Option<usize>],
    change: (Similarity, Similarity),
) -> BTreeMap<EntityId, Transform> {
    let entities: Vec<InstanceEntity> = world
        .entities()
        .into_iter()
        .map(|id| InstanceEntity::of_world(world, id, model))
        .collect();
    let transforms = entities
        .iter()
        .filter_map(|e| world.get::<Transform>(e.id).map(|t| (e.id, *t)))
        .collect();
    rebased_transforms(parents, &entities, &transforms, change)
}

/// [`rebased_transforms`] applied to the records of a scene or prefab file. Returns how
/// many records changed.
pub(crate) fn rebase_records(
    records: &mut [EntityRecord],
    model: &str,
    parents: &[Option<usize>],
    change: (Similarity, Similarity),
) -> usize {
    let entities: Vec<InstanceEntity> = records
        .iter()
        .map(|r| InstanceEntity::of_record(r, model))
        .collect();
    let transforms = records
        .iter()
        .filter_map(|r| r.transform.map(|t| (r.id, t)))
        .collect();
    let new = rebased_transforms(parents, &entities, &transforms, change);
    let mut changed = 0;
    for r in records {
        if let Some(t) = new.get(&r.id) {
            r.transform = Some(*t);
            changed += 1;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::UpAxis;

    fn settings(scale: f32, baked: bool) -> ModelImportSettings {
        ModelImportSettings {
            scale,
            baked,
            ..ModelImportSettings::default()
        }
    }

    #[test]
    fn rebase_moves_between_scales_and_from_older_settings() {
        assert!(rebase(&settings(1.0, true), &settings(1.0, true)).is_none());
        assert!(rebase(&settings(0.5, true), &settings(0.5, true)).is_none());
        let (nodes, roots) = rebase(&settings(0.5, true), &settings(0.25, true)).unwrap();
        assert!((nodes.scale - 0.5).abs() < 1e-6 && roots.is_identity());
        // Older settings: off the instance roots, onto the root nodes.
        let (nodes, roots) = rebase(&settings(0.1, false), &settings(0.1, true)).unwrap();
        assert!((nodes.scale - 0.1).abs() < 1e-6);
        assert!((roots.scale - 10.0).abs() < 1e-4);
        let z = ModelImportSettings {
            up_axis: UpAxis::Z,
            ..settings(1.0, true)
        };
        let (nodes, _) = rebase(&settings(1.0, true), &z).unwrap();
        assert!(((nodes.rotation * Vec3::Z) - Vec3::Y).length() < 1e-5);
    }

    fn e(id: u64, parent: Option<u64>, mesh_node: Option<usize>) -> InstanceEntity {
        InstanceEntity {
            id: EntityId(id),
            parent: parent.map(EntityId),
            mesh_node,
            animator_nodes: None,
        }
    }

    #[test]
    fn root_nodes_are_found_through_their_descendants_and_animators() {
        // Model: 0 root -> 1 child (mesh); 2 root (mesh).
        let parents = [None, Some(0), None];
        let entities = vec![
            e(10, None, None),        // instance root
            e(11, Some(10), None),    // node 0
            e(12, Some(11), Some(1)), // node 1
            e(13, Some(10), Some(2)), // node 2
            e(20, None, Some(2)),     // a lone part copied elsewhere
            e(30, Some(99), Some(1)), // a broken hierarchy
        ];
        let (roots, instances) = instance_parts(&parents, &entities);
        assert_eq!(
            roots,
            [EntityId(11), EntityId(13), EntityId(20)]
                .into_iter()
                .collect()
        );
        assert_eq!(instances, [EntityId(10)].into_iter().collect());
        let mut animated = vec![e(40, None, None), e(41, Some(40), None)];
        animated[0].animator_nodes = Some(vec![EntityId(41), EntityId::INVALID, EntityId(77)]);
        let (roots, instances) = instance_parts(&parents, &animated);
        assert_eq!(roots, [EntityId(41)].into_iter().collect());
        assert_eq!(instances, [EntityId(40)].into_iter().collect());
    }

    #[test]
    fn rebased_transforms_keep_user_offsets() {
        let parents = [None];
        let entities = vec![e(1, None, None), e(2, Some(1), Some(0))];
        let mut transforms = BTreeMap::new();
        let root = Transform {
            scale: Vec3::splat(0.1),
            ..Transform::from_translation(Vec3::new(5.0, 0.0, 0.0))
        };
        transforms.insert(EntityId(1), root);
        transforms.insert(
            EntityId(2),
            Transform::from_translation(Vec3::new(10.0, 0.0, 0.0)),
        );
        let change = rebase(&settings(0.1, false), &settings(0.1, true)).unwrap();
        let new = rebased_transforms(&parents, &entities, &transforms, change);
        let r = new[&EntityId(1)];
        assert_eq!(r.translation, root.translation);
        assert!((r.scale - Vec3::ONE).length() < 1e-5, "{}", r.scale);
        let n = new[&EntityId(2)];
        assert!((n.translation - Vec3::new(1.0, 0.0, 0.0)).length() < 1e-5);
        assert!((n.scale - Vec3::splat(0.1)).length() < 1e-6);
    }
}
