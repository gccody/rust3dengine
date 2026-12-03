//! Script templates offered by **New Script** / **Attach new script…**.
//!
//! Beginners build their first games out of these, so each one is a small,
//! finished, commented behaviour that works the moment it is attached: a
//! character-controller player (steps, slopes, jumps, damage), a rolling
//! physics ball, a follow
//! camera that keeps walls out of the view, pickups, hazards, moving
//! platforms, health and a countdown. They talk to each other through
//! plain `float` damage messages, so a hazard hurts both the player and
//! anything with the Health template without shared code.
//!
//! The sources live in `templates/scripts/*.spk` (embedded at build time) so
//! they are edited as Spark with highlighting, compile-checked by the tests
//! and played headless by `tests/script_templates.rs`.

/// One template: what the dialog lists and what the new file contains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptTemplate {
    /// Name shown in the dialog.
    pub name: &'static str,
    /// One-line description shown under the name.
    pub description: &'static str,
    /// The script source.
    pub source: &'static str,
    /// Tags the template's entity needs (other templates find it by them): added when
    /// the script is attached (`EditorCore::attach_script`).
    pub tags: &'static [&'static str],
}

/// Every template, in the order the dialog lists them.
pub const SCRIPT_TEMPLATES: &[ScriptTemplate] = &[
    ScriptTemplate {
        name: "Empty",
        description: "Lifecycle hooks only.",
        source: include_str!("../templates/scripts/empty.spk"),
        tags: &[],
    },
    ScriptTemplate {
        name: "Player controller",
        description: "WASD / arrow keys walk, Space jumps; climbs steps and slopes, rides platforms, takes damage. Uses a Character Controller (Create > Physics > Player Character).",
        source: include_str!("../templates/scripts/player_controller.spk"),
        tags: &["player"],
    },
    ScriptTemplate {
        name: "Rolling ball",
        description: "WASD / arrow keys roll a physics ball, Space jumps; it rolls down slopes and bounces off walls, takes damage. For a sphere with a Dynamic rigid body (Create > Physics > Physics Sphere).",
        source: include_str!("../templates/scripts/rolling_ball.spk"),
        tags: &["player"],
    },
    ScriptTemplate {
        name: "Follow camera",
        description: "Follows a target from behind and above and moves in front of walls that would block the view. Put it on the camera.",
        source: include_str!("../templates/scripts/follow_camera.spk"),
        tags: &[],
    },
    ScriptTemplate {
        name: "Collectible",
        description: "Destroys itself when something tagged \"player\" touches it. Make its collider a trigger.",
        source: include_str!("../templates/scripts/collectible.spk"),
        tags: &[],
    },
    ScriptTemplate {
        name: "Hazard",
        description: "Hurts and knocks back the player when touched (lava, spikes). A trigger or a solid collider.",
        source: include_str!("../templates/scripts/hazard.spk"),
        tags: &[],
    },
    ScriptTemplate {
        name: "Moving platform",
        description: "Moves back and forth and carries characters. Needs a Kinematic Position rigid body and a collider.",
        source: include_str!("../templates/scripts/moving_platform.spk"),
        tags: &[],
    },
    ScriptTemplate {
        name: "Health",
        description: "Takes damage from hazards and scripts, flashes, and is destroyed at zero.",
        source: include_str!("../templates/scripts/health.spk"),
        tags: &[],
    },
    ScriptTemplate {
        name: "Timer",
        description: "Counts down and shows m:ss in a UI text (or at the top of the screen); sets time_up at zero.",
        source: include_str!("../templates/scripts/timer.spk"),
        tags: &[],
    },
    ScriptTemplate {
        name: "Character animation",
        description: "Plays a character model's idle, walk, run and jump clips from how its parent moves, and turns it to face the way it goes. Put it on the model under the player (dropping a model onto a Player Character does that).",
        source: include_str!("../templates/scripts/character_animation.spk"),
        tags: &[],
    },
    ScriptTemplate {
        name: "Rotator",
        description: "Spins the entity around its up axis.",
        source: include_str!("../templates/scripts/rotator.spk"),
        tags: &[],
    },
];

/// The template a script was made from, recognised by its first line (each template
/// starts with its own comment, which edits below it keep). `None` for other scripts.
pub fn template_of(source: &str) -> Option<&'static ScriptTemplate> {
    let first = |s: &str| {
        s.lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_string)
    };
    let line = first(source)?;
    SCRIPT_TEMPLATES
        .iter()
        .find(|t| first(t.source).as_deref() == Some(line.as_str()))
}

/// The source of the template called `name` (empty when there is none).
pub fn source(name: &str) -> &'static str {
    SCRIPT_TEMPLATES
        .iter()
        .find(|t| t.name == name)
        .map_or("", |t| t.source)
}

/// The index of the template called `name` (0, "Empty", when unknown).
pub fn index(name: &str) -> usize {
    SCRIPT_TEMPLATES
        .iter()
        .position(|t| t.name == name)
        .unwrap_or(0)
}

/// Words in an entity's name that mark it as a hazard.
const HAZARD_WORDS: &[&str] = &["hazard", "lava", "spike", "trap", "laser", "acid", "fire"];

/// The index of the template that fits the entity a new script is attached
/// to. Newcomers keep the suggestion, so it must never be wrong in a way
/// that breaks the game (a player controller on a coin): a character is a
/// player; a trigger is a hazard when its name says so and a pickup
/// otherwise; a camera follows something; a kinematic body is a moving
/// platform; a dynamic ball is a rolling player and any other dynamic body a
/// player; an animated model under another entity is a character's model;
/// anything else starts empty.
pub fn suggested(world: &ember_runtime::core::World, id: ember_runtime::core::EntityId) -> usize {
    use ember_runtime::core::{
        Animator, BodyType, Camera, CharacterController, Collider, ColliderShape, RigidBody,
    };
    let name = world.name(id).to_lowercase();
    let hazard = HAZARD_WORDS.iter().any(|w| name.contains(w));
    let body = world.get::<RigidBody>(id).map(|b| b.body_type);
    if world.has::<CharacterController>(id) {
        index("Player controller")
    } else if hazard && world.has::<Collider>(id) {
        index("Hazard")
    } else if world.get::<Collider>(id).is_some_and(|c| c.is_sensor) {
        index("Collectible")
    } else if world.has::<Camera>(id) {
        index("Follow camera")
    } else if matches!(
        body,
        Some(BodyType::KinematicPosition | BodyType::KinematicVelocity)
    ) {
        index("Moving platform")
    } else if body == Some(BodyType::Dynamic)
        && world
            .get::<Collider>(id)
            .is_some_and(|c| matches!(c.shape, ColliderShape::Sphere { .. }))
    {
        index("Rolling ball")
    } else if body == Some(BodyType::Dynamic) {
        index("Player controller")
    } else if world.has::<Animator>(id) && world.parent(id).is_some() {
        index("Character animation")
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_are_recognised_by_their_first_line_and_players_need_the_tag() {
        for t in SCRIPT_TEMPLATES {
            assert_eq!(template_of(t.source).map(|f| f.name), Some(t.name));
        }
        let edited = source("Rolling ball").replace(
            "export var speed: float = 7.0",
            "export var speed: float = 9.0",
        );
        assert_eq!(template_of(&edited).map(|t| t.tags), Some(&["player"][..]));
        assert_eq!(
            template_of(source("Player controller")).map(|t| t.tags),
            Some(&["player"][..])
        );
        assert_eq!(template_of(source("Hazard")).map(|t| t.tags), Some(&[][..]));
        assert_eq!(template_of("fn on_start() {}\n"), None);
        assert_eq!(template_of(""), None);
    }
    use crate::core::EditorCore;
    use ember_runtime::core::{
        BodyType, Camera, CharacterController, Collider, ColliderShape, RigidBody, World,
    };

    #[test]
    fn every_template_compiles_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        // Before there is a player, the checker says the templates waiting for one find
        // nobody tagged `player` (and nothing else).
        for t in SCRIPT_TEMPLATES {
            let d = core.lint_script_source("scripts/t.spk", t.source);
            assert!(
                d.iter()
                    .all(|d| d.message.contains("no entity is tagged \"player\"")),
                "template {} has problems: {:?}",
                t.name,
                d.iter().map(|d| d.to_string()).collect::<Vec<_>>()
            );
        }
        core.edit("Player", |w, _| {
            let p = w.spawn_named("Player");
            w.insert(p, ember_runtime::core::Tags(vec!["player".into()]))
                .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))
        })
        .unwrap();
        for t in SCRIPT_TEMPLATES {
            let d = core.lint_script_source("scripts/t.spk", t.source);
            assert!(
                d.is_empty(),
                "template {} has problems: {:?}",
                t.name,
                d.iter().map(|d| d.to_string()).collect::<Vec<_>>()
            );
            assert!(!t.description.is_empty() && t.source.starts_with("//"));
        }
        let mut names: Vec<_> = SCRIPT_TEMPLATES.iter().map(|t| t.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), SCRIPT_TEMPLATES.len(), "unique names");
    }

    #[test]
    fn lookup_by_name() {
        assert!(source("Hazard").contains("fn hurt"));
        assert_eq!(source("No such template"), "");
        assert_eq!(SCRIPT_TEMPLATES[index("Timer")].name, "Timer");
        assert_eq!(index("No such template"), 0);
    }

    #[test]
    fn suggestions_fit_the_entity() {
        let name = |w: &World, id| SCRIPT_TEMPLATES[suggested(w, id)].name;
        let mut w = World::new();
        let plain = w.spawn_named("Empty");
        assert_eq!(name(&w, plain), "Empty");
        let trigger = Collider {
            is_sensor: true,
            ..Collider::default()
        };
        let coin = w.spawn_named("Coin");
        w.insert(coin, trigger).unwrap();
        assert_eq!(name(&w, coin), "Collectible");
        let lava = w.spawn_named("Lava Pool");
        w.insert(lava, trigger).unwrap();
        assert_eq!(name(&w, lava), "Hazard");
        let spikes = w.spawn_named("Spikes");
        w.insert(spikes, Collider::default()).unwrap();
        assert_eq!(name(&w, spikes), "Hazard", "solid hazards too");
        let wall = w.spawn_named("Wall");
        w.insert(wall, Collider::default()).unwrap();
        assert_eq!(name(&w, wall), "Empty");
        let cam = w.spawn_named("Camera");
        w.insert(cam, Camera::default()).unwrap();
        assert_eq!(name(&w, cam), "Follow camera");
        let ball = w.spawn_named("Ball");
        w.insert(ball, RigidBody::default()).unwrap();
        assert_eq!(name(&w, ball), "Player controller");
        // A physics sphere rolls.
        w.insert(
            ball,
            Collider {
                shape: ColliderShape::Sphere { radius: 0.5 },
                ..Collider::default()
            },
        )
        .unwrap();
        assert_eq!(name(&w, ball), "Rolling ball");
        // A model with animations under a player plays them.
        let model = w.spawn_named("Knight.glb");
        w.insert(model, ember_runtime::core::Animator::default())
            .unwrap();
        assert_eq!(name(&w, model), "Empty", "not on its own");
        w.set_parent(model, Some(ball)).unwrap();
        assert_eq!(name(&w, model), "Character animation");
        let hero = w.spawn_named("Player");
        w.insert(
            hero,
            RigidBody {
                body_type: BodyType::KinematicPosition,
                ..RigidBody::default()
            },
        )
        .unwrap();
        w.insert(hero, CharacterController::default()).unwrap();
        assert_eq!(name(&w, hero), "Player controller");
        let lift = w.spawn_named("Lift");
        w.insert(
            lift,
            RigidBody {
                body_type: BodyType::KinematicPosition,
                ..RigidBody::default()
            },
        )
        .unwrap();
        assert_eq!(name(&w, lift), "Moving platform");
        let floor = w.spawn_named("Floor");
        w.insert(
            floor,
            RigidBody {
                body_type: BodyType::Fixed,
                ..RigidBody::default()
            },
        )
        .unwrap();
        assert_eq!(name(&w, floor), "Empty");
    }

    #[test]
    fn rotating_templates_convert_degrees() {
        // `quat.from_euler` takes radians; the templates expose degrees.
        for t in SCRIPT_TEMPLATES {
            if t.source.contains("from_euler") {
                assert!(t.source.contains("math.radians("), "template {}", t.name);
            }
        }
    }
}
