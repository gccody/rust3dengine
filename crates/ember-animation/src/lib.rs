//! # ember-animation
//!
//! Engine-agnostic animation for the Ember engine: keyframed [`Clip`]s (translation,
//! rotation, scale and morph-target weight channels with step, linear and cubic-spline
//! interpolation), an [`AnimationPlayer`] with layers, speed, looping, crossfades and 1D/2D
//! [`BlendSpace`]s, pose
//! [`evaluate`]-ion with override and additive blending, exactly-once animation
//! [`events`], root motion, skinning palettes, easing curves for tweening and inverse
//! kinematics solvers ([`ik`]: two-bone chains, aiming, ground alignment), and
//! [`retarget`]-ing clips between differently built skeletons.
//!
//! The crate depends only on `glam`: it knows nothing about entities, files or GPUs. The
//! runtime imports clips from glTF, binds node indices to entities, applies [`Pose`]s to the
//! ECS and hands joint palettes to the renderer. Keeping the math here makes it testable in
//! isolation and deterministic (no hidden state, no randomness, no iteration over hash maps).

pub mod blend;
pub mod clip;
pub mod easing;
pub mod events;
pub mod ik;
pub mod player;
pub mod pose;
pub mod retarget;
pub mod skin;

pub use blend::{BlendPoint, BlendSpace, BlendSpaceError, MAX_BLEND_POINTS};
pub use clip::{
    Channel, Clip, ClipError, Interpolation, KeyPos, Property, slerp_shortest, wrap_time,
};
pub use easing::Easing;
pub use events::{EventMarker, MAX_EVENTS_PER_STEP, crossed_events, crossed_ordered, marker_order};
pub use ik::{TwoBoneSolution, aim_rotation, ground_alignment, limit_direction, solve_two_bone};
pub use player::{
    AnimationPlayer, BLEND_SPACE_BASE, BlendMode, EVENT_WEIGHT_THRESHOLD, Layer, MAX_BLEND_SPACES,
    MAX_LAYERS, MAX_SLOT_LAYERS, MemberSample, Playback, SLOT_LAYER_BASE, is_slot_layer,
};
pub use pose::{
    EvalOptions, NodePose, NodeSlot, Pose, PoseBuffer, PoseScratch, RestPose, displacement,
    evaluate, evaluate_into, evaluate_with, root_motion_delta, root_motion_delta_up,
    root_motion_yaw_delta, yaw_displacement, yaw_of,
};
pub use retarget::{BoneMap, Skeleton, canonical_bone_name, match_bones, retarget_clip};
pub use skin::{
    SkinError, joint_palette, joint_palette_into, validate_inverse_binds, validate_joint_indices,
};

/// Re-export of the math library used in the public API.
pub use glam;
