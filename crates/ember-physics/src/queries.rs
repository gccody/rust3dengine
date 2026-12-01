//! Scene queries: ray casts, shape casts and overlap tests, all filtered by
//! collision-layer masks.
//!
//! A query `mask` selects colliders whose [`Collider::layers`] intersect it,
//! independent of the collider's own `mask` (which only governs which
//! colliders *it* touches). That matches how games use masks: "what is under
//! the crosshair on the enemy or world layers".
//!
//! Invalid input (NaN, zero direction, non-positive distance or size)
//! returns no result rather than an error, so a query computed from a
//! degenerate game state degrades to "nothing hit".
//!
//! [`Collider::layers`]: ember_core::Collider::layers

use ember_core::EntityId;
use ember_core::glam::{Quat, Vec3};
use ember_core::physics::ALL_LAYERS;
use rapier3d::parry::query::ShapeCastOptions;
use rapier3d::prelude as rp;

use crate::Physics;
use crate::convert::{from_rp, pose, to_rp};

/// Result of a ray or shape cast.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    /// Entity owning the hit collider.
    pub entity: EntityId,
    /// Body entity of the hit collider (or the collider entity if static).
    pub body: EntityId,
    /// World-space hit point (on the hit collider's surface).
    pub point: Vec3,
    /// Surface normal of the hit collider at the hit point.
    pub normal: Vec3,
    /// Distance travelled along the (normalized) direction.
    pub distance: f32,
}

/// A shape swept or tested by a query.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum QueryShape {
    /// A sphere.
    Sphere {
        /// Radius.
        radius: f32,
    },
    /// A box.
    Box {
        /// Half extents.
        half_extents: Vec3,
    },
    /// A capsule along its local Y axis.
    Capsule {
        /// Half height of the cylindrical part.
        half_height: f32,
        /// Radius.
        radius: f32,
    },
}

impl QueryShape {
    /// The rapier shape, or `None` for non-finite or non-positive sizes.
    fn build(self) -> Option<rp::SharedShape> {
        let positive = |v: f32| v.is_finite() && v > 0.0;
        match self {
            QueryShape::Sphere { radius } if positive(radius) => {
                Some(rp::SharedShape::ball(radius))
            }
            QueryShape::Box { half_extents }
                if half_extents.is_finite() && half_extents.min_element() > 0.0 =>
            {
                Some(rp::SharedShape::cuboid(
                    half_extents.x,
                    half_extents.y,
                    half_extents.z,
                ))
            }
            QueryShape::Capsule {
                half_height,
                radius,
            } if positive(radius) && half_height.is_finite() && half_height >= 0.0 => {
                Some(rp::SharedShape::capsule_y(half_height, radius))
            }
            _ => None,
        }
    }
}

/// Which colliders a query considers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryOptions {
    /// Only colliders whose layers intersect this mask.
    pub mask: u32,
    /// Ignore this entity: its own collider and every collider of the body
    /// it belongs to (its own body, or the body a child collider is attached
    /// to).
    pub exclude: Option<EntityId>,
    /// Also report sensors.
    pub include_sensors: bool,
}

impl Default for QueryOptions {
    fn default() -> Self {
        Self {
            mask: ALL_LAYERS,
            exclude: None,
            include_sensors: false,
        }
    }
}

impl QueryOptions {
    /// Options selecting the layers in `mask`.
    pub fn masked(mask: u32) -> Self {
        Self {
            mask,
            ..Self::default()
        }
    }
}

/// Normalized direction and validated distance of a cast.
fn cast_params(origin: Vec3, direction: Vec3, max_distance: f32) -> Option<Vec3> {
    let dir = direction.normalize_or_zero();
    (dir != Vec3::ZERO && origin.is_finite() && max_distance.is_finite() && max_distance > 0.0)
        .then_some(dir)
}

impl Physics {
    /// Runs `f` with a rapier filter built from `options`.
    fn with_filter<T>(
        &self,
        options: &QueryOptions,
        f: impl FnOnce(rp::QueryFilter<'_>) -> T,
    ) -> T {
        let mask = options.mask;
        let layer_test = move |_: rp::ColliderHandle, c: &rp::Collider| {
            c.collision_groups().memberships.bits() & mask != 0
        };
        let mut filter = rp::QueryFilter::default().predicate(&layer_test);
        if !options.include_sensors {
            filter = filter.exclude_sensors();
        }
        if let Some(ex) = options.exclude {
            // The entity's own body, or the body its collider is attached
            // to: excluding a child collider skips all of its siblings too.
            let body = self.colliders.get(&ex).and_then(|c| c.body).unwrap_or(ex);
            if let Some(b) = self.bodies.get(&body) {
                filter = filter.exclude_rigid_body(b.handle);
            }
            if let Some(h) = self.colliders.get(&ex).and_then(|c| c.handle) {
                filter = filter.exclude_collider(h);
            }
        }
        f(filter)
    }

    fn hit_from(
        &self,
        handle: rp::ColliderHandle,
        point: Vec3,
        normal: Vec3,
        distance: f32,
    ) -> Option<RayHit> {
        let entity = *self.collider_entities.get(&handle)?;
        let body = self
            .colliders
            .get(&entity)
            .and_then(|c| c.body)
            .unwrap_or(entity);
        Some(RayHit {
            entity,
            body,
            point,
            normal,
            distance,
        })
    }

    /// Casts a ray and returns the closest hit. `exclude` ignores one entity's
    /// body (e.g. the caster itself). Sensors are ignored.
    pub fn raycast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        exclude: Option<EntityId>,
    ) -> Option<RayHit> {
        self.raycast_with(
            origin,
            direction,
            max_distance,
            &QueryOptions {
                exclude,
                ..QueryOptions::default()
            },
        )
    }

    /// Casts a ray and returns the closest hit among the colliders selected
    /// by `options`.
    pub fn raycast_with(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        options: &QueryOptions,
    ) -> Option<RayHit> {
        let dir = cast_params(origin, direction, max_distance)?;
        let ray = rp::Ray::new(to_rp(origin), to_rp(dir));
        let (handle, hit) = self.with_filter(options, |filter| {
            self.world
                .cast_ray_and_get_normal(&ray, max_distance, true, filter)
        })?;
        self.hit_from(
            handle,
            origin + dir * hit.time_of_impact,
            from_rp(hit.normal),
            hit.time_of_impact,
        )
    }

    /// Casts a ray and returns every hit sorted by distance (sensors ignored).
    pub fn raycast_all(&self, origin: Vec3, direction: Vec3, max_distance: f32) -> Vec<RayHit> {
        self.raycast_all_with(origin, direction, max_distance, &QueryOptions::default())
    }

    /// Casts a ray and returns every hit among the colliders selected by
    /// `options`, sorted by distance (ties by entity id).
    pub fn raycast_all_with(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        options: &QueryOptions,
    ) -> Vec<RayHit> {
        let Some(dir) = cast_params(origin, direction, max_distance) else {
            return Vec::new();
        };
        let ray = rp::Ray::new(to_rp(origin), to_rp(dir));
        let mut hits: Vec<RayHit> = self.with_filter(options, |filter| {
            self.world
                .intersect_ray(ray, max_distance, true, filter)
                .filter_map(|(h, _, i)| {
                    self.hit_from(
                        h,
                        origin + dir * i.time_of_impact,
                        from_rp(i.normal),
                        i.time_of_impact,
                    )
                })
                .collect()
        });
        hits.sort_by(|a, b| {
            a.distance
                .total_cmp(&b.distance)
                .then(a.entity.cmp(&b.entity))
        });
        hits
    }

    /// Sweeps `shape` (posed at `origin` with `rotation`) along `direction`
    /// and returns the first collider it touches within `max_distance`.
    /// A shape that starts overlapping a collider hits it at distance 0.
    pub fn shape_cast(
        &self,
        shape: QueryShape,
        origin: Vec3,
        rotation: Quat,
        direction: Vec3,
        max_distance: f32,
        options: &QueryOptions,
    ) -> Option<RayHit> {
        let dir = cast_params(origin, direction, max_distance)?;
        if !rotation.is_finite() || rotation.length_squared() < 1e-12 {
            return None;
        }
        let shape = shape.build()?;
        let shape_pose = pose(origin, rotation.normalize());
        self.with_filter(options, |filter| {
            self.cast_shared_shape(&shape, &shape_pose, dir, max_distance, filter)
        })
    }

    /// Sweeps a built shape with an already assembled filter. A shape that
    /// starts overlapping a collider hits it at distance 0.
    pub(crate) fn cast_shared_shape(
        &self,
        shape: &rp::SharedShape,
        shape_pose: &rp::Pose,
        direction: Vec3,
        max_distance: f32,
        filter: rp::QueryFilter<'_>,
    ) -> Option<RayHit> {
        let cast_options = ShapeCastOptions {
            max_time_of_impact: max_distance,
            target_distance: 0.0,
            stop_at_penetration: true,
            compute_impact_geometry_on_penetration: true,
        };
        let (handle, hit) =
            self.world
                .cast_shape(shape_pose, to_rp(direction), &**shape, cast_options, filter)?;
        self.hit_from(
            handle,
            from_rp(hit.witness1),
            from_rp(hit.normal1),
            hit.time_of_impact,
        )
    }

    /// Entities whose colliders overlap a sphere (sensors included).
    pub fn overlap_sphere(&self, center: Vec3, radius: f32) -> Vec<EntityId> {
        self.overlap(
            QueryShape::Sphere { radius },
            center,
            Quat::IDENTITY,
            &QueryOptions {
                include_sensors: true,
                ..QueryOptions::default()
            },
        )
    }

    /// Entities owning colliders that overlap `shape` posed at `center` with
    /// `rotation`, in ascending id order.
    ///
    /// Overlaps report *collider* entities (a compound body with several
    /// child colliders appears once per overlapping child), while casts
    /// report both: [`RayHit::entity`] is the collider and [`RayHit::body`]
    /// its body. Use the collider's body (its nearest ancestor with a rigid
    /// body) when a gameplay object is needed.
    pub fn overlap(
        &self,
        shape: QueryShape,
        center: Vec3,
        rotation: Quat,
        options: &QueryOptions,
    ) -> Vec<EntityId> {
        if !center.is_finite() || !rotation.is_finite() || rotation.length_squared() < 1e-12 {
            return Vec::new();
        }
        let Some(shape) = shape.build() else {
            return Vec::new();
        };
        let shape_pose = pose(center, rotation.normalize());
        let mut out: Vec<EntityId> = self.with_filter(options, |filter| {
            self.world
                .intersect_shape(shape_pose, &*shape, filter)
                .filter_map(|(h, _)| self.collider_entities.get(&h).copied())
                .collect()
        });
        out.sort_unstable();
        out.dedup();
        out
    }
}
