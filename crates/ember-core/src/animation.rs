//! Animation components: [`Animator`], [`Skin`] and [`MorphWeights`].
//!
//! They are plain data like every other component, so scenes, prefabs, undo and the RPC
//! reflection handle them without special cases. They reference the entities of a model's
//! hierarchy by [`EntityId`] (remapped like `Parent` when a prefab is instantiated or a subtree
//! duplicated) and the animation data itself by asset path: clips and inverse bind matrices stay
//! in the glTF file, so updated keyframes reach every scene that uses it. The bindings are by
//! glTF node index; when a re-exported model adds, removes or reorders nodes, the runtime
//! detects the mismatch (node count and names), reports it in the engine log and rebinds by
//! node name where the names are unique, so re-import the model when its hierarchy changed.
//!
//! The runtime state of an animator (clip times, crossfades, layers) is deliberately *not* part
//! of the component: it lives in the running game, so saving a scene never captures a
//! half-played animation and hot reloading scripts never resets it.

use serde::{Deserialize, Serialize};

use crate::EntityId;

/// Plays the animation clips of a glTF asset on an entity hierarchy (usually the root of an
/// imported model, which receives one automatically).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Animator {
    /// Project-relative glTF/GLB asset whose animations are played.
    pub source: String,
    /// The entity animated by each node of `source`, indexed by glTF node index
    /// (`EntityId::INVALID` for nodes without an entity). Filled in by model instantiation.
    pub nodes: Vec<EntityId>,
    /// Animation graph (`.animgraph.ron` state machine) that decides what plays; empty:
    /// none (clips are started by `autoplay` and scripts).
    pub graph: String,
    /// Clip started on the base layer when the game starts (empty: none; ignored when a
    /// `graph` is set).
    pub autoplay: String,
    /// Whether clips started by `autoplay` and `play_animation` loop.
    pub looping: bool,
    /// Playback speed multiplier for every layer (negative plays in reverse).
    pub speed: f32,
    /// Extracts the root node's horizontal motion from the base layer (the node's X/Z stay
    /// at each clip's first frame) and moves this entity by it, unless
    /// `root_motion_manual` is set.
    pub root_motion: bool,
    /// Node index of the root-motion node; `None` picks the topmost node with a translation
    /// channel.
    pub root_node: Option<usize>,
    /// Also extract the root node's rotation about +Y (yaw) and turn this entity by it.
    pub root_motion_yaw: bool,
    /// Compute root motion but do not apply it: scripts read `root_motion_delta()` /
    /// `root_motion_yaw()` and feed their own movement (character controllers, physics).
    pub root_motion_manual: bool,
    /// Advance with real time instead of scaled game time (keeps playing while the game is
    /// paused with `time_scale` 0, e.g. pause menus).
    pub unscaled_time: bool,
    /// Named markers in clip time; crossing one calls the script hook
    /// `on_animation_event(name)` on this entity.
    pub events: Vec<AnimationEvent>,
    /// Graph parameters set every frame from how this entity moves (its speed, turn rate,
    /// whether it stands on the ground), so a locomotion graph runs without a script, like
    /// an Unreal animation blueprint reading the character's velocity. Not written when
    /// empty, so animators without drivers keep their files unchanged.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drivers: Vec<ParamDriver>,
}

/// What a [`ParamDriver`] measures, from the animated entity's world transform frame to
/// frame (so it works for anything that moves the entity: a character controller, a rigid
/// body, a navigation agent, a script or root motion).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DriverSource {
    /// Speed over the ground (metres per second, horizontal plane).
    #[default]
    HorizontalSpeed,
    /// Speed in any direction (metres per second).
    Speed,
    /// Vertical velocity (metres per second, positive up).
    VerticalSpeed,
    /// Velocity along the entity's forward axis (−Z; negative when walking backwards).
    ForwardSpeed,
    /// Velocity along the entity's right axis (+X), for strafing blend spaces.
    RightSpeed,
    /// How fast the entity turns about the vertical axis (degrees per second, positive
    /// to the left).
    TurnRate,
    /// 1 while the entity stands on the ground, else 0: a character controller's own
    /// ground test; other entities count as grounded while they are not moving up or
    /// down.
    Grounded,
}

impl DriverSource {
    /// Every source, in menu order.
    pub const ALL: [DriverSource; 7] = [
        DriverSource::HorizontalSpeed,
        DriverSource::Speed,
        DriverSource::VerticalSpeed,
        DriverSource::ForwardSpeed,
        DriverSource::RightSpeed,
        DriverSource::TurnRate,
        DriverSource::Grounded,
    ];

    /// Display label.
    pub fn label(self) -> &'static str {
        match self {
            DriverSource::HorizontalSpeed => "Horizontal speed",
            DriverSource::Speed => "Speed",
            DriverSource::VerticalSpeed => "Vertical speed",
            DriverSource::ForwardSpeed => "Forward speed",
            DriverSource::RightSpeed => "Sideways speed",
            DriverSource::TurnRate => "Turn rate",
            DriverSource::Grounded => "Grounded",
        }
    }

    /// The unit of the measured value.
    pub fn unit(self) -> &'static str {
        match self {
            DriverSource::TurnRate => "°/s",
            DriverSource::Grounded => "",
            _ => "m/s",
        }
    }

    /// The parameter name a new driver of this source suggests.
    pub fn suggested_parameter(self) -> &'static str {
        match self {
            DriverSource::HorizontalSpeed => "speed",
            DriverSource::Speed => "speed",
            DriverSource::VerticalSpeed => "vertical_speed",
            DriverSource::ForwardSpeed => "forward_speed",
            DriverSource::RightSpeed => "right_speed",
            DriverSource::TurnRate => "turn_rate",
            DriverSource::Grounded => "grounded",
        }
    }
}

/// Longest smoothing time of a [`ParamDriver`] (seconds).
pub const MAX_DRIVER_SMOOTHING: f32 = 5.0;
/// Most drivers an animator has.
pub const MAX_DRIVERS: usize = 16;

/// Sets an animation graph parameter every frame from the entity's motion (see
/// [`Animator::drivers`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParamDriver {
    /// The graph parameter set (float, int or bool; for a bool, non-zero is true).
    pub parameter: String,
    /// What is measured.
    pub source: DriverSource,
    /// Multiplies the measured value (e.g. −1 for a model facing +Z, 3.6 for km/h).
    pub scale: f32,
    /// Time constant of the exponential smoothing in seconds (0: none): hides the jitter
    /// of physics-driven movement so blend spaces do not flicker.
    pub smoothing: f32,
}

impl Default for ParamDriver {
    fn default() -> Self {
        Self {
            parameter: String::new(),
            source: DriverSource::HorizontalSpeed,
            scale: 1.0,
            smoothing: 0.1,
        }
    }
}

impl ParamDriver {
    /// A driver of `parameter` from `source` with the default scale and smoothing.
    pub fn new(parameter: impl Into<String>, source: DriverSource) -> Self {
        Self {
            parameter: parameter.into(),
            source,
            smoothing: if source == DriverSource::Grounded {
                0.0
            } else {
                0.1
            },
            ..Self::default()
        }
    }
}

impl Default for Animator {
    fn default() -> Self {
        Self {
            source: String::new(),
            nodes: Vec::new(),
            graph: String::new(),
            autoplay: String::new(),
            looping: true,
            speed: 1.0,
            root_motion: false,
            root_node: None,
            root_motion_yaw: false,
            root_motion_manual: false,
            unscaled_time: false,
            events: Vec::new(),
            drivers: Vec::new(),
        }
    }
}

impl Animator {
    /// An animator for the clips of `source` bound to `nodes`.
    pub fn new(source: impl Into<String>, nodes: Vec<EntityId>) -> Self {
        Self {
            source: source.into(),
            nodes,
            ..Self::default()
        }
    }
}

/// A named marker in the timeline of one clip.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnimationEvent {
    /// Clip name.
    pub clip: String,
    /// Event name passed to `on_animation_event`.
    pub name: String,
    /// Time in seconds from the start of the clip.
    pub time: f32,
}

/// Binds a skinned glTF mesh (the entity's `MeshRenderer`) to the entities acting as its
/// joints. The joint order is the glTF skin's; the inverse bind matrices are read from the same
/// asset as the mesh. Joints that no longer exist leave their vertices in the bind pose.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Skin {
    /// Joint entities, in skin order.
    pub joints: Vec<EntityId>,
}

/// Morph-target (blend shape) weights of the entity's glTF mesh. Animated by weight channels
/// and settable from scripts; without this component the asset's default weights are used.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MorphWeights(pub Vec<f32>);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_serde_round_trip() {
        let a = Animator::default();
        assert!(a.looping);
        assert_eq!(a.speed, 1.0);
        let full = Animator {
            source: "models/arm.glb".into(),
            nodes: vec![EntityId(3), EntityId::INVALID],
            graph: "anim/fox.animgraph.ron".into(),
            autoplay: "wave".into(),
            looping: false,
            speed: 0.5,
            root_motion: true,
            root_node: Some(2),
            root_motion_yaw: true,
            root_motion_manual: true,
            unscaled_time: true,
            events: vec![AnimationEvent {
                clip: "wave".into(),
                name: "peak".into(),
                time: 1.0,
            }],
            drivers: vec![
                ParamDriver::new("speed", DriverSource::HorizontalSpeed),
                ParamDriver {
                    parameter: "turn".into(),
                    source: DriverSource::TurnRate,
                    scale: -1.0,
                    smoothing: 0.3,
                },
            ],
        };
        let ron = ron::to_string(&full).unwrap();
        assert_eq!(ron::from_str::<Animator>(&ron).unwrap(), full);
        let json = serde_json::to_value(&full).unwrap();
        assert_eq!(serde_json::from_value::<Animator>(json).unwrap(), full);
        // Missing fields take their defaults.
        let partial: Animator = serde_json::from_str(r#"{"source": "a.glb"}"#).unwrap();
        assert_eq!(partial, Animator::new("a.glb", vec![]));
        let skin = Skin {
            joints: vec![EntityId(1), EntityId(2)],
        };
        assert_eq!(
            serde_json::from_value::<Skin>(serde_json::to_value(&skin).unwrap()).unwrap(),
            skin
        );
        // Animators without drivers keep their files as they were.
        let plain = ron::to_string(&Animator::new("a.glb", vec![])).unwrap();
        assert!(!plain.contains("drivers"), "{plain}");
        assert_eq!(
            ParamDriver::new("grounded", DriverSource::Grounded).smoothing,
            0.0,
            "a bool is not smoothed"
        );
        for s in DriverSource::ALL {
            assert!(!s.label().is_empty() && !s.suggested_parameter().is_empty());
        }
        let w = MorphWeights(vec![0.5, 1.0]);
        assert_eq!(serde_json::to_string(&w).unwrap(), "[0.5,1.0]");
    }
}
