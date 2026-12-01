//! [`Joint`] components → rapier impulse joints.
//!
//! A joint is (re)built whenever its authored data changes or either
//! connected rapier body is rebuilt (rapier drops a body's joints with it).
//! The joint frames are computed from the bodies' poses at creation, so a
//! joint holds the bodies in the configuration they had when it appeared —
//! hinge angles and slider positions are measured from there.
//!
//! A missing body on either side (the target was destroyed, or the entity
//! lost its body) simply leaves the joint dormant; nothing panics and the
//! joint returns if both bodies exist again. Joints with a break force or
//! torque are checked after every step; a broken joint is removed from the
//! simulation and from the entity, and reported as a [`JointBreak`].

use ember_core::glam::{Quat, Vec3};
use ember_core::{EntityId, Joint, JointKind, JointMotor, World, world::Uid};
use rapier3d::prelude as rp;

use crate::convert::{from_rp, pose, pose_parts, quat_from_rp};
use crate::events::JointBreak;
use crate::{Physics, body_entity_for};

/// Simulation state of one [`Joint`] component.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct JointState {
    /// The rapier joint; its first body is the target (`rp_body2`) and its
    /// second the joint entity's body (`rp_body1`).
    pub(crate) handle: rp::ImpulseJointHandle,
    pub(crate) authored: Joint,
    pub(crate) body1: EntityId,
    /// `None` for a joint anchored to the world.
    pub(crate) body2: Option<EntityId>,
    pub(crate) rp_body1: rp::RigidBodyHandle,
    pub(crate) rp_body2: rp::RigidBodyHandle,
}

/// Checks a joint for values rapier cannot use.
fn validate(j: &Joint) -> Result<(), String> {
    let finite = j.anchor.is_finite()
        && j.target_anchor.is_finite()
        && j.break_force.is_finite()
        && j.break_torque.is_finite();
    if !finite {
        return Err("anchors and break limits must be finite".into());
    }
    if j.break_force < 0.0 || j.break_torque < 0.0 {
        return Err("break force and torque must not be negative".into());
    }
    let check_limits = |limits: Option<[f32; 2]>| match limits {
        Some([min, max]) if !(min.is_finite() && max.is_finite() && min <= max) => Err(format!(
            "invalid limits [{min}, {max}] (need finite min <= max)"
        )),
        _ => Ok(()),
    };
    let check_motor = |m: &JointMotor| {
        let ok = m.target_position.is_finite()
            && m.target_velocity.is_finite()
            && m.stiffness.is_finite()
            && m.damping.is_finite()
            && m.max_force.is_finite()
            && m.stiffness >= 0.0
            && m.damping >= 0.0
            && m.max_force >= 0.0;
        if ok {
            Ok(())
        } else {
            Err(
                "motor values must be finite and stiffness, damping and max force non-negative"
                    .to_string(),
            )
        }
    };
    match j.kind {
        JointKind::Fixed | JointKind::Ball => Ok(()),
        JointKind::Hinge {
            axis,
            limits,
            motor,
        }
        | JointKind::Slider {
            axis,
            limits,
            motor,
        } => {
            if !axis.is_finite() || axis.length_squared() < 1e-12 {
                return Err(format!(
                    "the joint axis must be a finite non-zero vector, got {axis}"
                ));
            }
            check_limits(limits)?;
            check_motor(&motor)
        }
        JointKind::Distance { min, max } => {
            if min.is_finite() && max.is_finite() && 0.0 <= min && min <= max && max > 0.0 {
                Ok(())
            } else {
                Err(format!(
                    "distance limits must satisfy 0 <= min <= max and max > 0, got [{min}, {max}]"
                ))
            }
        }
        JointKind::Spring {
            rest_length,
            stiffness,
            damping,
        } => {
            let ok = [rest_length, stiffness, damping]
                .iter()
                .all(|v| v.is_finite() && *v >= 0.0);
            if ok {
                Ok(())
            } else {
                Err("spring rest length, stiffness and damping must be finite and >= 0".into())
            }
        }
    }
}

fn apply_motor(joint: &mut rp::GenericJoint, axis: rp::JointAxis, motor: &JointMotor) {
    if !motor.enabled {
        return;
    }
    joint.set_motor_model(axis, rp::MotorModel::ForceBased);
    joint.set_motor(
        axis,
        motor.target_position,
        motor.target_velocity,
        motor.stiffness,
        motor.damping,
    );
    let max = if motor.max_force > 0.0 {
        motor.max_force
    } else {
        f32::MAX
    };
    joint.set_motor_max_force(axis, max);
}

impl Physics {
    /// The shared fixed body that world-anchored joints attach to.
    fn world_anchor(&mut self) -> rp::RigidBodyHandle {
        if let Some(h) = self.world_anchor
            && self.world.bodies.get(h).is_some()
        {
            return h;
        }
        let h = self.world.insert_body(rp::RigidBodyBuilder::fixed());
        self.world_anchor = Some(h);
        h
    }

    /// Creates, rebuilds and removes rapier joints to match the ECS. Runs
    /// after bodies and colliders are synced.
    pub(crate) fn sync_joints(&mut self, world: &World) {
        let mut joints: Vec<(EntityId, Joint)> = world
            .ecs()
            .query::<(&Uid, &Joint)>()
            .iter()
            .map(|(u, j)| (u.0, *j))
            .collect();
        joints.sort_unstable_by_key(|(id, _)| *id);
        let live: std::collections::BTreeSet<EntityId> = joints.iter().map(|(id, _)| *id).collect();
        let stale: Vec<EntityId> = self
            .joints
            .keys()
            .filter(|id| !live.contains(id))
            .copied()
            .collect();
        for id in stale {
            self.drop_joint(id);
            self.diagnostics.clear(id, "joint");
        }

        for (id, authored) in joints {
            if let Err(msg) = validate(&authored) {
                self.drop_joint(id);
                self.diagnostics
                    .report(id, "joint", format!("entity {id}: joint ignored: {msg}"));
                continue;
            }
            let Some(body1) = body_entity_for(world, id).filter(|b| self.bodies.contains_key(b))
            else {
                self.drop_joint(id);
                self.diagnostics.report(
                    id,
                    "joint",
                    format!("entity {id}: joint ignored: the entity has no rigid body"),
                );
                continue;
            };
            let body2 = if authored.target.is_valid() {
                if !world.contains(authored.target) {
                    // The target was destroyed: the joint goes dormant.
                    self.drop_joint(id);
                    self.diagnostics.clear(id, "joint");
                    continue;
                }
                match body_entity_for(world, authored.target)
                    .filter(|b| self.bodies.contains_key(b))
                {
                    Some(b) => Some(b),
                    None => {
                        self.drop_joint(id);
                        self.diagnostics.report(
                            id,
                            "joint",
                            format!(
                                "entity {id}: joint ignored: target {} has no rigid body",
                                authored.target
                            ),
                        );
                        continue;
                    }
                }
            } else {
                None
            };
            if body2 == Some(body1) {
                self.drop_joint(id);
                self.diagnostics.report(
                    id,
                    "joint",
                    format!("entity {id}: joint ignored: it connects body {body1} to itself"),
                );
                continue;
            }
            self.diagnostics.clear(id, "joint");
            let Some(rp_body1) = self.bodies.get(&body1).map(|s| s.handle) else {
                continue;
            };
            let rp_body2 = match body2.and_then(|b| self.bodies.get(&b)) {
                Some(s) => s.handle,
                None => self.world_anchor(),
            };
            let unchanged = self.joints.get(&id).is_some_and(|s| {
                s.authored == authored
                    && s.body1 == body1
                    && s.body2 == body2
                    && s.rp_body1 == rp_body1
                    && s.rp_body2 == rp_body2
                    && self.world.impulse_joints.get(s.handle).is_some()
            });
            if unchanged {
                continue;
            }
            self.drop_joint(id);
            let Some(data) = self.build_joint(world, id, &authored, rp_body1, rp_body2) else {
                continue;
            };
            let handle = self
                .world
                .impulse_joints
                .insert(rp_body2, rp_body1, data, true);
            self.joints.insert(
                id,
                JointState {
                    handle,
                    authored,
                    body1,
                    body2,
                    rp_body1,
                    rp_body2,
                },
            );
        }
    }

    /// Removes the rapier joint of an entity (if any).
    pub(crate) fn drop_joint(&mut self, id: EntityId) {
        if let Some(state) = self.joints.remove(&id) {
            self.world.impulse_joints.remove(state.handle, true);
        }
    }

    /// Builds the rapier joint with frames matching the current poses.
    fn build_joint(
        &self,
        world: &World,
        id: EntityId,
        authored: &Joint,
        h1: rp::RigidBodyHandle,
        h2: rp::RigidBodyHandle,
    ) -> Option<rp::GenericJoint> {
        let b1 = self.world.bodies.get(h1)?;
        let b2 = self.world.bodies.get(h2)?;
        let (t1, r1) = (from_rp(b1.translation()), quat_from_rp(b1.rotation()));
        let (t2, r2) = (from_rp(b2.translation()), quat_from_rp(b2.rotation()));
        let entity = world.global_transform(id).0;
        let anchor = entity.transform_point3(authored.anchor);
        let (_, entity_rot, _) = entity.to_scale_rotation_translation();
        let entity_rot = entity_rot.normalize();
        let second_anchor = match authored.kind {
            JointKind::Distance { .. } | JointKind::Spring { .. } => {
                if authored.target.is_valid() {
                    world
                        .global_transform(authored.target)
                        .0
                        .transform_point3(authored.target_anchor)
                } else {
                    authored.target_anchor
                }
            }
            _ => anchor,
        };
        // World orientation of the joint frame: its X axis is the free axis
        // of hinges and sliders.
        let frame = match authored.kind {
            JointKind::Hinge { axis, .. } | JointKind::Slider { axis, .. } => {
                let axis = (entity_rot * axis).normalize();
                Quat::from_rotation_arc(Vec3::X, axis)
            }
            _ => Quat::IDENTITY,
        };
        let local1 = pose(
            r1.inverse() * (anchor - t1),
            (r1.inverse() * frame).normalize(),
        );
        let local2 = pose(
            r2.inverse() * (second_anchor - t2),
            (r2.inverse() * frame).normalize(),
        );
        let mut joint = match authored.kind {
            JointKind::Fixed => rp::GenericJoint::new(rp::JointAxesMask::LOCKED_FIXED_AXES),
            JointKind::Ball => rp::GenericJoint::new(rp::JointAxesMask::LOCKED_SPHERICAL_AXES),
            JointKind::Hinge { limits, motor, .. } => {
                let mut j = rp::GenericJoint::new(rp::JointAxesMask::LOCKED_REVOLUTE_AXES);
                if let Some(l) = limits {
                    j.set_limits(rp::JointAxis::AngX, l);
                }
                apply_motor(&mut j, rp::JointAxis::AngX, &motor);
                j
            }
            JointKind::Slider { limits, motor, .. } => {
                let mut j = rp::GenericJoint::new(rp::JointAxesMask::LOCKED_PRISMATIC_AXES);
                if let Some(l) = limits {
                    j.set_limits(rp::JointAxis::LinX, l);
                }
                apply_motor(&mut j, rp::JointAxis::LinX, &motor);
                j
            }
            JointKind::Distance { min, max } => {
                let mut j = rp::GenericJoint::new(rp::JointAxesMask::empty());
                j.coupled_axes = rp::JointAxesMask::LIN_AXES;
                j.set_limits(rp::JointAxis::LinX, [min, max]);
                j
            }
            JointKind::Spring {
                rest_length,
                stiffness,
                damping,
            } => rp::SpringJoint::new(rest_length, stiffness, damping).into(),
        };
        // Rapier measures limits, motors and positions of its second body
        // relative to its first: the target is the first body so that they
        // describe how this entity moves relative to what it hangs on.
        joint.local_frame1 = local2;
        joint.local_frame2 = local1;
        joint.contacts_enabled = authored.collide_connected;
        joint.user_data = u128::from(id.0);
        Some(joint)
    }

    /// Breaks the joints whose force or torque exceeded their limits during
    /// the last step of length `dt`.
    pub(crate) fn check_joint_breaks(&mut self, dt: f32) {
        let mut broken = Vec::new();
        for (id, state) in &self.joints {
            let (max_force, max_torque) = (state.authored.break_force, state.authored.break_torque);
            if max_force <= 0.0 && max_torque <= 0.0 {
                continue;
            }
            let Some(joint) = self.world.impulse_joints.get(state.handle) else {
                continue;
            };
            let i = joint.impulses;
            let force = Vec3::new(i[0], i[1], i[2]).length() / dt;
            let torque = Vec3::new(i[3], i[4], i[5]).length() / dt;
            if (max_force > 0.0 && force > max_force) || (max_torque > 0.0 && torque > max_torque) {
                broken.push(*id);
            }
        }
        for id in broken {
            if let Some(state) = self.joints.get(&id).copied() {
                self.drop_joint(id);
                self.broken_joints.push(id);
                self.joint_breaks.push(JointBreak {
                    joint: id,
                    body: state.body1,
                    other: state.body2.unwrap_or(EntityId::INVALID),
                });
            }
        }
    }

    /// Current position of a joint along its free axis: the hinge angle in
    /// radians, the slider offset in metres, or the anchor distance of
    /// distance and spring joints (0 for fixed and ball joints). `None` if
    /// the entity has no active joint.
    pub fn joint_position(&self, id: EntityId) -> Option<f32> {
        let state = self.joints.get(&id)?;
        let joint = self.world.impulse_joints.get(state.handle)?;
        let b1 = self.world.bodies.get(state.rp_body1)?;
        let b2 = self.world.bodies.get(state.rp_body2)?;
        // Frame 1 belongs to the target (see `build_joint`).
        let f1 = *b2.position() * joint.data.local_frame1;
        let f2 = *b1.position() * joint.data.local_frame2;
        let (p1, q1) = pose_parts(&f1);
        let (p2, q2) = pose_parts(&f2);
        Some(match state.authored.kind {
            JointKind::Hinge { .. } => {
                let rel = q1.inverse() * q2;
                // Twist about the frame's X axis, wrapped to (-pi, pi].
                let angle = 2.0 * rel.x.atan2(rel.w);
                if angle > std::f32::consts::PI {
                    angle - std::f32::consts::TAU
                } else if angle <= -std::f32::consts::PI {
                    angle + std::f32::consts::TAU
                } else {
                    angle
                }
            }
            JointKind::Slider { .. } => (p2 - p1).dot(q1 * Vec3::X),
            JointKind::Distance { .. } | JointKind::Spring { .. } => p1.distance(p2),
            JointKind::Fixed | JointKind::Ball => 0.0,
        })
    }

    /// Returns `true` if the entity's joint currently exists in the
    /// simulation (both bodies present, not broken).
    pub fn has_active_joint(&self, id: EntityId) -> bool {
        self.joints
            .get(&id)
            .is_some_and(|s| self.world.impulse_joints.get(s.handle).is_some())
    }
}
