//! Script templates offered by **New Script** / **Attach new script…**.
//!
//! Beginners build their first games out of these, so each one is a small,
//! finished, commented behaviour that works the moment it is attached: a
//! character-controller player (steps, slopes, jumps, damage), a rolling
//! physics ball, a follow camera that keeps walls out of the view, pickups,
//! hazards, moving platforms, spinners, health and a countdown; and the parts
//! of every beginner game: a spawn point with checkpoints and kill zones, a
//! goal, game rules (score, timer, lives, win/lose, restart), chasing and
//! patrolling enemies, a timed attack (wind-up, strike, cooldown: the
//! coroutine-with-`wait` example), doors and switches. Their comments teach Spark to
//! someone who knows Roblox Lua or Scratch.
//!
//! They cooperate without shared code. Damage is a plain `float` message, so a
//! hazard or an enemy hurts both the player and anything with the Health
//! template. Templates find each other by the tags their attach adds
//! ([`ScriptTemplate::tags`]: `player`, `coin`, `spawn_point`, `game_rules`,
//! `goal`) and talk through exported fields (`set_vec3("respawn_position")`,
//! `set_bool("respawn_now")`, `set_bool("won")`, `get_bool("pressed")`), which
//! beginners can read in the inspector while the game runs. A template never
//! fails when the entity it works with is missing: it falls back (a kill zone
//! without a spawn point restarts the level) and says once in the console what
//! to add.
//!
//! The sources live in `templates/scripts/*.spk` (embedded at build time) so
//! they are edited as Spark with highlighting, compile-checked by the tests
//! and played headless by `tests/script_templates.rs`.

use ember_runtime::core::BodyType;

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
    /// The rigid body type the template needs when its entity is physical (has a rigid
    /// body or a collider): a script that moves its entity needs a kinematic body, since
    /// a Static one is meant to stay put. Set when the script is attached
    /// (`EditorCore::attach_script`); `None` leaves the body alone.
    pub body: Option<BodyType>,
}

/// Every template, in the order the dialog lists them.
pub const SCRIPT_TEMPLATES: &[ScriptTemplate] = &[
    ScriptTemplate {
        name: "Empty",
        description: "Lifecycle hooks only.",
        source: include_str!("../templates/scripts/empty.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Player controller",
        description: "WASD / arrow keys walk, Space jumps; climbs steps and slopes, rides platforms, takes damage. Uses a Character Controller (Create > Physics > Player Character).",
        source: include_str!("../templates/scripts/player_controller.spk"),
        tags: &["player"],
        body: None,
    },
    ScriptTemplate {
        name: "Rolling ball",
        description: "WASD / arrow keys roll a physics ball, Space jumps; it rolls down slopes and bounces off walls, takes damage. For a sphere with a Dynamic rigid body (Create > Physics > Physics Sphere).",
        source: include_str!("../templates/scripts/rolling_ball.spk"),
        tags: &["player"],
        body: None,
    },
    ScriptTemplate {
        name: "Follow camera",
        description: "Follows a target from behind and above and moves in front of walls that would block the view. Put it on the camera.",
        source: include_str!("../templates/scripts/follow_camera.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Collectible",
        description: "A coin or pickup: destroys itself when something tagged \"player\" touches it. Make its collider a trigger. Tags its entity \"coin\" (Game rules and Goal count coins).",
        source: include_str!("../templates/scripts/collectible.spk"),
        tags: &["coin"],
        body: None,
    },
    ScriptTemplate {
        name: "Hazard",
        description: "Hurts and knocks back the player when touched (lava, spikes). A trigger or a solid collider.",
        source: include_str!("../templates/scripts/hazard.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Moving platform",
        description: "Moves back and forth and carries characters. Needs a Kinematic Position rigid body and a collider.",
        source: include_str!("../templates/scripts/moving_platform.spk"),
        tags: &[],
        body: Some(BodyType::KinematicPosition),
    },
    ScriptTemplate {
        name: "Health",
        description: "Takes damage from hazards and scripts, flashes, and is destroyed at zero.",
        source: include_str!("../templates/scripts/health.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Timer",
        description: "Counts down and shows m:ss in a UI text (or at the top of the screen); sets time_up at zero.",
        source: include_str!("../templates/scripts/timer.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Character animation",
        description: "Plays a character model's idle, walk, run and jump clips from how its parent moves, and turns it to face the way it goes. Put it on the model under the player (dropping a model onto a Player Character does that).",
        source: include_str!("../templates/scripts/character_animation.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Rotator",
        description: "Spinner: spins the entity around any of its axes (spinning obstacles, fans, windmills, coins). Pushes the player with a Kinematic body.",
        source: include_str!("../templates/scripts/rotator.spk"),
        tags: &[],
        body: Some(BodyType::KinematicPosition),
    },
    ScriptTemplate {
        name: "Disappearing platform",
        description: "Flashes when the player steps on it, vanishes (the player falls through) and comes back after a few seconds. On a platform with a collider or a blockout piece.",
        source: include_str!("../templates/scripts/disappearing_platform.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Spinner",
        description: "A bar or platform turning around one axis (degrees per second): kills on touch like a kill zone, or with Kills off just pushes and carries. Turns with a Kinematic body.",
        source: include_str!("../templates/scripts/spinner.spk"),
        tags: &[],
        body: Some(BodyType::KinematicPosition),
    },
    ScriptTemplate {
        name: "Spawn point",
        description: "Where the player starts; brings it back (without reloading) when it falls, loses all its health or touches a kill zone. Counts respawns. Put it on a flat pad.",
        source: include_str!("../templates/scripts/spawn_point.spk"),
        tags: &["spawn_point"],
        body: None,
    },
    ScriptTemplate {
        name: "Checkpoint",
        description: "A trigger: once the player touches it, the player respawns here. Lights up. Needs a Spawn point in the level.",
        source: include_str!("../templates/scripts/checkpoint.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Kill zone",
        description: "Sends the player back to the last checkpoint on touch (a kill brick, the void under the level); restarts the level when there is no Spawn point. A trigger or a solid collider.",
        source: include_str!("../templates/scripts/kill_zone.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Jump pad",
        description: "Launches the player up (and forward) when it steps on it: a trampoline or launch pad. Works on walking players and rolling balls.",
        source: include_str!("../templates/scripts/jump_pad.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Goal",
        description: "The finish line (a trigger): touching it wins, optionally only once every coin is collected. Tells the Game rules, or shows \"You win!\" itself.",
        source: include_str!("../templates/scripts/goal.spk"),
        tags: &["goal"],
        body: None,
    },
    ScriptTemplate {
        name: "Game rules",
        description: "Score (coins), a timer or time limit, lives, win and lose messages in the HUD texts, and R to restart. Put it on one empty entity.",
        source: include_str!("../templates/scripts/game_rules.spk"),
        tags: &["game_rules"],
        body: None,
    },
    ScriptTemplate {
        name: "Title screen",
        description: "The start menu: Play, Options (a volume slider kept for the next run) and Quit, keyboard and gamepad included. The game waits behind it. Put it on a screen canvas (Create > Gameplay > Title Screen builds one).",
        source: include_str!("../templates/scripts/title_screen.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Multiplayer",
        description: "Host or join an online game (an address field, Host, Join, Leave and a status line) and a character for every player, spawned by the host and owned by its player. Put it on a screen canvas (Create > Gameplay > Multiplayer builds the menu and the character prefab).",
        source: include_str!("../templates/scripts/multiplayer.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Network player",
        description: "A character in an online game: only its owner's keyboard moves it, everyone else sees it move (with a Network Sync component). The local player's character gets the player tag. Spawned by the Multiplayer script.",
        source: include_str!("../templates/scripts/network_player.spk"),
        tags: &["network_player"],
        body: None,
    },
    ScriptTemplate {
        name: "Enemy chaser",
        description: "Chases the player when it comes near (around walls with a navmesh) and hurts it on touch. Walks with a Character Controller.",
        source: include_str!("../templates/scripts/enemy_chaser.spk"),
        tags: &["enemy"],
        body: Some(BodyType::KinematicPosition),
    },
    ScriptTemplate {
        name: "Enemy patrol",
        description: "A guard that walks a route, chases the player who comes close and goes back when it gets away (a state machine with enum and match). Hurts on touch.",
        source: include_str!("../templates/scripts/enemy_patrol.spk"),
        tags: &["enemy"],
        body: Some(BodyType::KinematicPosition),
    },
    ScriptTemplate {
        name: "Timed attack",
        description: "Winds up (a glowing warning), strikes the player in reach, then rests for a cooldown: a crusher, a slam trap or an enemy's swing. The attack is one coroutine written with wait, the way to script timed gameplay.",
        source: include_str!("../templates/scripts/timed_attack.spk"),
        tags: &[],
        body: None,
    },
    ScriptTemplate {
        name: "Door",
        description: "Opens (slides up or swings) when the player walks into it after collecting the key, or while a Switch is pressed. Needs a Kinematic body.",
        source: include_str!("../templates/scripts/door.spk"),
        tags: &[],
        body: Some(BodyType::KinematicPosition),
    },
    ScriptTemplate {
        name: "Switch",
        description: "A button or pressure plate: pressed while the player stands on it, or toggled on each step. Sinks and changes colour. Doors open with it.",
        source: include_str!("../templates/scripts/switch.spk"),
        tags: &[],
        body: Some(BodyType::KinematicPosition),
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

/// What names and tags say an entity is, in priority order: the first rule with a word
/// in the entity's name or tags wins. A word matches whole (case-insensitive, plurals
/// too: "Spikes", "Enemies"); a word ending in `*` matches as a prefix ("rotat*":
/// Rotator, Rotating). Specific roles come before general ones: a "Lava Kill Zone"
/// respawns, a "Patrol Robot" patrols, a "Moving Spike" hurts.
const WORD_RULES: &[(&str, &[&str])] = &[
    (
        "Spawn point",
        &["spawn", "spawnpoint", "spawnpad", "respawn", "startpoint"],
    ),
    ("Checkpoint", &["checkpoint"]),
    (
        "Kill zone",
        &[
            "kill",
            "killzone",
            "killbox",
            "killbrick",
            "killplane",
            "killfloor",
            "void",
            "death",
            "deathzone",
            "deadly",
        ],
    ),
    (
        "Jump pad",
        &[
            "jump",
            "jumppad",
            "bounce",
            "bouncer",
            "bouncy",
            "trampoline",
            "launcher",
            "launchpad",
            "booster",
            "spring",
        ],
    ),
    (
        "Goal",
        &["goal", "finish", "finishline", "exit", "flag", "trophy"],
    ),
    (
        "Enemy patrol",
        &[
            "patrol",
            "patroller",
            "patrolling",
            "guard",
            "sentry",
            "sentinel",
        ],
    ),
    (
        "Enemy chaser",
        &[
            "enemy", "monster", "zombie", "ghost", "chaser", "robot", "mob", "goblin", "slime",
            "orc", "creature",
        ],
    ),
    (
        "Timed attack",
        &[
            "crusher", "smasher", "slammer", "stomper", "thwomp", "attacker", "turret",
        ],
    ),
    (
        "Hazard",
        &[
            "hazard", "lava", "spike", "trap", "laser", "acid", "fire", "saw", "thorn",
        ],
    ),
    ("Door", &["door", "gate", "doorway"]),
    (
        "Switch",
        &["switch", "button", "lever", "plate", "pressureplate"],
    ),
    (
        "Title screen",
        &[
            "title",
            "titlescreen",
            "menu",
            "mainmenu",
            "startmenu",
            "startscreen",
        ],
    ),
    (
        "Game rules",
        &[
            "game",
            "rules",
            "gamerules",
            "manager",
            "gamemanager",
            "hud",
            "director",
        ],
    ),
    (
        "Rotator",
        &[
            "spinner",
            "spin",
            "spinning",
            "rotat*",
            "fan",
            "windmill",
            "propeller",
            "turbine",
        ],
    ),
    (
        "Moving platform",
        &[
            "platform",
            "elevator",
            "lift",
            "mover",
            "moving",
            "movingplatform",
        ],
    ),
    (
        "Collectible",
        &[
            "coin",
            "gem",
            "pickup",
            "key",
            "star",
            "collectible",
            "collectable",
            "diamond",
            "jewel",
        ],
    ),
    ("Player controller", &["player", "hero"]),
];

/// The words of a name or tag, lower case: split at anything that is not a letter or a
/// digit and between a lower-case letter and an upper-case one ("KillZone_2" → kill,
/// zone, 2).
pub(crate) fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut prev_lower = false;
    for c in text.chars() {
        let starts = c.is_uppercase() && prev_lower;
        if (!c.is_alphanumeric() || starts) && !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

/// Whether `word` is `rule` (a whole word, or its plural), or starts with it when the
/// rule ends in `*`.
fn word_matches(word: &str, rule: &str) -> bool {
    if let Some(prefix) = rule.strip_suffix('*') {
        return word.starts_with(prefix);
    }
    if word == rule {
        return true;
    }
    let Some(rest) = word.strip_prefix(rule) else {
        // "enemies", "bodies".
        return rule
            .strip_suffix('y')
            .and_then(|stem| word.strip_prefix(stem))
            == Some("ies");
    };
    rest == "s" || rest == "es"
}

/// The template the entity's name and tags ask for (see [`WORD_RULES`]).
fn template_named_by(name: &str, tags: &[String]) -> Option<&'static str> {
    let words: Vec<String> = std::iter::once(name)
        .chain(tags.iter().map(String::as_str))
        .flat_map(words)
        .collect();
    WORD_RULES
        .iter()
        .find(|(_, rule)| {
            words
                .iter()
                .any(|w| rule.iter().any(|r| word_matches(w, r)))
        })
        .map(|(template, _)| *template)
}

/// The index of the template that fits the entity a new script is attached to.
/// Newcomers keep the suggestion, so it must never be wrong in a way that breaks the
/// game (a player controller on a coin, a moving platform on an enemy).
///
/// A camera follows something, and an animated model under another entity is a
/// character's model, whatever their names. Otherwise the name and tags decide first,
/// since they say what the user means ([`WORD_RULES`]: "Enemy" chases, "Checkpoint",
/// "Kill Zone", "Spike Trap"...; a name that says player picks the Rolling ball for a
/// dynamic sphere). A hazard needs a collider (a "Fire" particle effect is no hazard),
/// and of UI only a canvas takes a script: Game rules. Then the components: a character is a player;
/// a trigger is a pickup; a kinematic body is a moving platform; a dynamic ball is a
/// rolling player and any other dynamic body a player; anything else starts empty.
pub fn suggested(world: &ember_runtime::core::World, id: ember_runtime::core::EntityId) -> usize {
    use ember_runtime::core::{
        Animator, BodyType, Camera, CharacterController, Collider, ColliderShape, RigidBody, Tags,
        UiCanvas, UiRect,
    };
    let body = world.get::<RigidBody>(id).map(|b| b.body_type);
    let rolling_ball = body == Some(BodyType::Dynamic)
        && world
            .get::<Collider>(id)
            .is_some_and(|c| matches!(c.shape, ColliderShape::Sphere { .. }));
    if world.has::<Camera>(id) {
        return index("Follow camera");
    }
    if world.has::<Animator>(id) && world.parent(id).is_some() {
        return index("Character animation");
    }
    let tags = world
        .get::<Tags>(id)
        .map(|t| t.0.clone())
        .unwrap_or_default();
    let named = template_named_by(&world.name(id), &tags);
    if world.has::<UiRect>(id) || world.has::<UiCanvas>(id) {
        // A "Start Button" is no Switch, a "Game Over" text no Game rules; a "HUD"
        // canvas may hold the rules, a "Main Menu" canvas is a title screen.
        return match named {
            Some(t @ ("Game rules" | "Title screen")) if world.has::<UiCanvas>(id) => index(t),
            _ => 0,
        };
    }
    match named {
        Some("Hazard") if !world.has::<Collider>(id) => {}
        // The menu needs a canvas to draw on.
        Some("Title screen") => {}
        Some("Player controller") if rolling_ball => return index("Rolling ball"),
        Some(template) => return index(template),
        None => {}
    }
    if world.has::<CharacterController>(id) {
        index("Player controller")
    } else if world.get::<Collider>(id).is_some_and(|c| c.is_sensor) {
        index("Collectible")
    } else if matches!(
        body,
        Some(BodyType::KinematicPosition | BodyType::KinematicVelocity)
    ) {
        index("Moving platform")
    } else if rolling_ball {
        index("Rolling ball")
    } else if body == Some(BodyType::Dynamic) {
        index("Player controller")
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
        // Before there is a player and a coin, the checker says the templates waiting
        // for them find nobody tagged `player` or `coin` (and nothing else). The tags
        // the templates add themselves (`spawn_point`, `game_rules`, `goal`) are
        // constants: nothing to warn about when a level has no spawn point.
        for t in SCRIPT_TEMPLATES {
            let d = core.lint_script_source("scripts/t.spk", t.source);
            assert!(
                d.iter().all(|d| {
                    d.message.contains("no entity is tagged \"player\"")
                        || d.message.contains("no entity is tagged \"coin\"")
                }),
                "template {} has problems: {:?}",
                t.name,
                d.iter().map(|d| d.to_string()).collect::<Vec<_>>()
            );
        }
        core.edit("Player and coin", |w, _| {
            for (name, tag) in [("Player", "player"), ("Coin", "coin")] {
                let e = w.spawn_named(name);
                w.insert(e, ember_runtime::core::Tags(vec![tag.into()]))
                    .map_err(|e| crate::core::EditorError::Invalid(e.to_string()))?;
            }
            Ok(())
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
    fn no_template_takes_escape_from_the_built_in_pause_menu() {
        // A script handling Escape turns the exported game's pause menu
        // off for the whole game (`ember_runtime::pause_menu`): a menu
        // template doing it would leave fullscreen players without a way
        // out once the game runs.
        for t in SCRIPT_TEMPLATES {
            assert_eq!(
                ember_runtime::pause_menu::script_escape_use(t.source),
                None,
                "{}",
                t.name
            );
        }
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
        let menu = w.spawn_named("Main Menu");
        assert_eq!(name(&w, menu), "Empty", "a menu needs a canvas");
        w.insert(menu, ember_runtime::core::UiCanvas::default())
            .unwrap();
        assert_eq!(name(&w, menu), "Title screen");
        let title = w.spawn_named("Title Screen");
        w.insert(title, ember_runtime::core::UiCanvas::default())
            .unwrap();
        assert_eq!(name(&w, title), "Title screen");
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
    fn names_and_tags_say_what_an_entity_is() {
        use ember_runtime::core::{Animator, Tags, UiButton, UiCanvas, UiRect, UiText};
        let name = |w: &World, id| SCRIPT_TEMPLATES[suggested(w, id)].name;
        let kinematic = RigidBody {
            body_type: BodyType::KinematicPosition,
            ..RigidBody::default()
        };
        let trigger = Collider {
            is_sensor: true,
            ..Collider::default()
        };
        let mut w = World::new();
        // The tester's enemy: a Player Character renamed and tagged. Not a player
        // (character controller), not a moving platform (kinematic body).
        let enemy = w.spawn_named("Enemy");
        w.insert(enemy, kinematic).unwrap();
        w.insert(enemy, Collider::default()).unwrap();
        w.insert(enemy, CharacterController::default()).unwrap();
        w.insert(enemy, Tags(vec!["enemy".into()])).unwrap();
        assert_eq!(name(&w, enemy), "Enemy chaser");
        // The same with the original name, tagged only.
        let tagged = w.spawn_named("Capsule");
        w.insert(tagged, kinematic).unwrap();
        w.insert(tagged, CharacterController::default()).unwrap();
        w.insert(tagged, Tags(vec!["enemy".into()])).unwrap();
        assert_eq!(name(&w, tagged), "Enemy chaser", "tags count like names");
        // …while the player stays a player.
        let hero = w.spawn_named("Player");
        w.insert(hero, kinematic).unwrap();
        w.insert(hero, CharacterController::default()).unwrap();
        w.insert(hero, Tags(vec!["player".into()])).unwrap();
        assert_eq!(name(&w, hero), "Player controller");
        let ball = w.spawn_named("Player Ball");
        w.insert(ball, RigidBody::default()).unwrap();
        w.insert(
            ball,
            Collider {
                shape: ColliderShape::Sphere { radius: 0.5 },
                ..Collider::default()
            },
        )
        .unwrap();
        assert_eq!(name(&w, ball), "Rolling ball", "a player ball rolls");

        // Plain entities named by what they are, with or without components.
        for (entity, expected) in [
            ("Zombie", "Enemy chaser"),
            ("Ghost 2", "Enemy chaser"),
            ("Enemies", "Enemy chaser"),
            ("BigMonster", "Enemy chaser"),
            ("Guard", "Enemy patrol"),
            ("Patrol Robot", "Enemy patrol"),
            ("Robot Guard", "Enemy patrol"),
            ("Goal", "Goal"),
            ("Finish Line", "Goal"),
            ("ExitFlag", "Goal"),
            ("Checkpoint 2", "Checkpoint"),
            ("Checkpoint Flag", "Checkpoint"),
            ("KillZone", "Kill zone"),
            ("Death Zone", "Kill zone"),
            ("void", "Kill zone"),
            ("Lava Kill Zone", "Kill zone"),
            ("Spawn Point", "Spawn point"),
            ("PlayerSpawn", "Spawn point"),
            ("Door", "Door"),
            ("Castle Gate", "Door"),
            ("Button", "Switch"),
            ("Pressure Plate", "Switch"),
            ("Lever", "Switch"),
            ("Game Manager", "Game rules"),
            ("GameRules", "Game rules"),
            ("Rules", "Game rules"),
            ("Windmill", "Rotator"),
            ("Rotating Log", "Rotator"),
            ("Spinner", "Rotator"),
            ("Fan", "Rotator"),
            ("Elevator", "Moving platform"),
            ("Moving Platform", "Moving platform"),
            ("Platforms", "Moving platform"),
            ("Key", "Collectible"),
            ("Red Gem", "Collectible"),
            ("Stars", "Collectible"),
            ("Hero", "Player controller"),
            // Whole words only.
            ("Platformer Level", "Empty"),
            ("Keyboard", "Empty"),
            ("Gameplay", "Empty"),
            ("Starfield", "Empty"),
            ("Spine", "Empty"),
            ("Doorknob", "Empty"),
            ("Firework", "Empty"),
        ] {
            let e = w.spawn_named(entity);
            assert_eq!(name(&w, e), expected, "{entity}");
        }
        // Tags say it as well as names.
        for (tag, expected) in [
            ("spawn_point", "Spawn point"),
            ("game_rules", "Game rules"),
            ("coin", "Collectible"),
            ("checkpoint", "Checkpoint"),
        ] {
            let e = w.spawn_named("Thing");
            w.insert(e, Tags(vec![tag.into()])).unwrap();
            assert_eq!(name(&w, e), expected, "tagged {tag}");
        }

        // Hazards need something to touch: "Fire" particles are no hazard.
        let fire = w.spawn_named("Fire");
        assert_eq!(name(&w, fire), "Empty");
        w.insert(fire, trigger).unwrap();
        assert_eq!(name(&w, fire), "Hazard");
        let spikes = w.spawn_named("Moving Spikes");
        w.insert(spikes, kinematic).unwrap();
        w.insert(spikes, Collider::default()).unwrap();
        assert_eq!(name(&w, spikes), "Hazard", "not a moving platform");
        let trap = w.spawn_named("Spike Trap");
        w.insert(trap, Collider::default()).unwrap();
        assert_eq!(name(&w, trap), "Hazard");
        // A trigger named like a checkpoint or a goal is one, not a pickup.
        let goal = w.spawn_named("Finish");
        w.insert(goal, trigger).unwrap();
        assert_eq!(name(&w, goal), "Goal");
        let gate = w.spawn_named("Gate");
        w.insert(gate, kinematic).unwrap();
        w.insert(gate, Collider::default()).unwrap();
        assert_eq!(name(&w, gate), "Door", "not a moving platform");

        // Cameras follow and models under a character animate, whatever their names.
        let cam = w.spawn_named("Enemy Cam");
        w.insert(cam, Camera::default()).unwrap();
        assert_eq!(name(&w, cam), "Follow camera");
        let model = w.spawn_named("Zombie.glb");
        w.insert(model, Animator::default()).unwrap();
        w.set_parent(model, Some(enemy)).unwrap();
        assert_eq!(name(&w, model), "Character animation");

        // UI: a "Start Button" is no switch and a "Game Over" text no game rules; a
        // HUD canvas may hold the rules.
        let button = w.spawn_named("Start Button");
        w.insert(button, UiRect::default()).unwrap();
        w.insert(button, UiButton::default()).unwrap();
        assert_eq!(name(&w, button), "Empty");
        let text = w.spawn_named("Game Over Text");
        w.insert(text, UiRect::default()).unwrap();
        w.insert(text, UiText::default()).unwrap();
        assert_eq!(name(&w, text), "Empty");
        let hud = w.spawn_named("HUD");
        w.insert(hud, UiCanvas::default()).unwrap();
        assert_eq!(name(&w, hud), "Game rules");
    }

    #[test]
    fn words_split_names_like_people_write_them() {
        assert_eq!(words("KillZone_2"), ["kill", "zone", "2"]);
        assert_eq!(words("spawn-point (1)"), ["spawn", "point", "1"]);
        assert_eq!(words("HUD"), ["hud"]);
        assert_eq!(words("Zombie.glb"), ["zombie", "glb"]);
        assert!(words("").is_empty());
        assert!(word_matches("enemies", "enemy"));
        assert!(word_matches("coins", "coin"));
        assert!(word_matches("rotating", "rotat*"));
        assert!(!word_matches("keyboard", "key"));
        assert!(!word_matches("start", "star"));
    }

    #[test]
    fn templates_that_move_their_entity_make_it_kinematic() {
        use crate::core::static_movers::moves_self;
        for t in SCRIPT_TEMPLATES {
            if t.body.is_some() {
                assert!(moves_self(t.source), "{} does not move its entity", t.name);
            }
        }
        for name in [
            "Door",
            "Switch",
            "Enemy chaser",
            "Enemy patrol",
            "Rotator",
            "Moving platform",
        ] {
            assert_eq!(
                SCRIPT_TEMPLATES[index(name)].body,
                Some(BodyType::KinematicPosition),
                "{name}"
            );
        }
        // The templates other templates find by tag carry the tag.
        for (name, tag) in [
            ("Spawn point", "spawn_point"),
            ("Game rules", "game_rules"),
            ("Goal", "goal"),
            ("Collectible", "coin"),
        ] {
            assert!(SCRIPT_TEMPLATES[index(name)].tags.contains(&tag), "{name}");
            assert!(
                SCRIPT_TEMPLATES
                    .iter()
                    .filter(|t| t.name != name)
                    .any(|t| t.source.contains(&format!("\"{tag}\""))),
                "something looks for {tag}"
            );
        }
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
