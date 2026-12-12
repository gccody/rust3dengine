//! **Create → Gameplay**: the pieces every first game is made of, ready to play.
//!
//! A beginner building an obby or a coin hunt needs a spawn point, checkpoints, kill
//! bricks, a finish line, coins, a moving platform, an enemy and the rules that tie them
//! together (score, timer, win and lose, restart), and the title screen a finished game
//! opens on (a UI canvas, see [`super::ui`]). Each 3D piece is a primitive shape with the
//! right physics (a solid pad, a trigger that reaches up so a walking character touches
//! it, a kinematic platform) and the script template that plays it already attached —
//! the template is written to `scripts/<name>.spk` the first time (an existing file of
//! that name is kept, edited or not), so the user opens and changes it like any script.
//! Each object is created as one undo step; the templates find each other through the
//! tags they add (`spawn_point`, `game_rules`, `coin`, see [`crate::script_templates`]).

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::{Quat, Vec3, Vec4};
use ember_runtime::core::ui::{UiCanvas, UiHAlign, UiRect, UiText};
use ember_runtime::core::{
    BodyType, CharacterController, Collider, ColliderShape, EntityId, Material, MeshRenderer,
    Primitive, RigidBody, Script, Tags, Transform, World,
};

use super::{EditorCore, EditorResult, invalid};
use crate::script_templates;

/// The objects of Create → Gameplay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameplayPreset {
    /// Where the player starts and respawns: a solid pad with the Spawn point template.
    SpawnPoint,
    /// A pad that becomes the respawn point when the player walks over it.
    Checkpoint,
    /// A red slab that sends the player back to the last checkpoint.
    KillZone,
    /// A springy pad that launches the player into the air.
    JumpPad,
    /// The finish line: a trigger pad that wins the game.
    Goal,
    /// A spinning coin the player collects.
    Coin,
    /// A kinematic platform moving back and forth.
    MovingPlatform,
    /// A platform that flashes, vanishes after the player touches it and
    /// comes back.
    DisappearingPlatform,
    /// A bar spinning around a hub that sends the player back on touch.
    Spinner,
    /// A round platform turning slowly that carries the player.
    SpinningPlatform,
    /// A red capsule that chases the player and hurts on touch.
    Enemy,
    /// The rules (score, timer, win, lose, restart) and the HUD texts they fill.
    GameRules,
    /// The start menu (Play, Options with a volume slider, Quit) on its own canvas.
    TitleScreen,
    /// Host / join an online game on its own canvas, and a networked character for
    /// every player (written to [`NETWORK_PLAYER_PREFAB`]).
    Multiplayer,
}

impl GameplayPreset {
    /// Every preset, in menu order.
    pub const ALL: [GameplayPreset; 14] = [
        GameplayPreset::SpawnPoint,
        GameplayPreset::Checkpoint,
        GameplayPreset::KillZone,
        GameplayPreset::JumpPad,
        GameplayPreset::Goal,
        GameplayPreset::Coin,
        GameplayPreset::MovingPlatform,
        GameplayPreset::DisappearingPlatform,
        GameplayPreset::Spinner,
        GameplayPreset::SpinningPlatform,
        GameplayPreset::Enemy,
        GameplayPreset::GameRules,
        GameplayPreset::TitleScreen,
        GameplayPreset::Multiplayer,
    ];

    /// Menu label (also the new entity's name, except for the rules).
    pub fn label(self) -> &'static str {
        match self {
            GameplayPreset::SpawnPoint => "Spawn Point",
            GameplayPreset::Checkpoint => "Checkpoint",
            GameplayPreset::KillZone => "Kill Zone",
            GameplayPreset::JumpPad => "Jump Pad",
            GameplayPreset::Goal => "Goal",
            GameplayPreset::Coin => "Coin",
            GameplayPreset::MovingPlatform => "Moving Platform",
            GameplayPreset::DisappearingPlatform => "Disappearing Platform",
            GameplayPreset::Spinner => "Spinner",
            GameplayPreset::SpinningPlatform => "Spinning Platform",
            GameplayPreset::Enemy => "Enemy",
            GameplayPreset::GameRules => "Game Rules + HUD",
            GameplayPreset::TitleScreen => "Title Screen",
            GameplayPreset::Multiplayer => "Multiplayer",
        }
    }

    /// snake_case name used over RPC.
    pub fn name(self) -> &'static str {
        match self {
            GameplayPreset::SpawnPoint => "spawn_point",
            GameplayPreset::Checkpoint => "checkpoint",
            GameplayPreset::KillZone => "kill_zone",
            GameplayPreset::JumpPad => "jump_pad",
            GameplayPreset::Goal => "goal",
            GameplayPreset::Coin => "coin",
            GameplayPreset::MovingPlatform => "moving_platform",
            GameplayPreset::DisappearingPlatform => "disappearing_platform",
            GameplayPreset::Spinner => "spinner",
            GameplayPreset::SpinningPlatform => "spinning_platform",
            GameplayPreset::Enemy => "enemy",
            GameplayPreset::GameRules => "game_rules",
            GameplayPreset::TitleScreen => "title_screen",
            GameplayPreset::Multiplayer => "multiplayer",
        }
    }

    /// Parses [`GameplayPreset::name`] or the label (case-insensitive).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|p| p.name() == name || p.label().eq_ignore_ascii_case(name))
    }

    /// One line for the menu's tooltip.
    pub fn description(self) -> &'static str {
        match self {
            GameplayPreset::SpawnPoint => {
                "Where the player starts, and comes back to after falling or touching a kill zone (until a checkpoint is reached)."
            }
            GameplayPreset::Checkpoint => "Touching it makes it the place the player respawns at.",
            GameplayPreset::KillZone => {
                "Touching it sends the player back to the last checkpoint (a kill brick)."
            }
            GameplayPreset::JumpPad => {
                "Stepping on it launches the player high into the air (Launch Speed in its script)."
            }
            GameplayPreset::Goal => "The finish line: touching it wins the game.",
            GameplayPreset::Coin => "A spinning coin the player collects.",
            GameplayPreset::MovingPlatform => {
                "Moves back and forth and carries the player (a Kinematic body)."
            }
            GameplayPreset::DisappearingPlatform => {
                "Flashes when the player steps on it, vanishes so the player falls through, and comes back a few seconds later."
            }
            GameplayPreset::Spinner => {
                "A spinning bar: touching it sends the player back to the last checkpoint. Set the spin speed and axis in the inspector; untick Kills to make it only push."
            }
            GameplayPreset::SpinningPlatform => {
                "A round platform turning slowly that carries the player. Set the spin speed in the inspector."
            }
            GameplayPreset::Enemy => {
                "Chases the player when it comes near and hurts on touch. Pick Easy, Normal or Hard (Difficulty) in the inspector."
            }
            GameplayPreset::GameRules => {
                "Score, timer, win and lose messages and R to restart, with the HUD texts they fill."
            }
            GameplayPreset::TitleScreen => {
                "The menu the game opens on: Play, Options (volume) and Quit. The game waits behind it."
            }
            GameplayPreset::Multiplayer => {
                "Online play: a menu to host or join a game by address, and a character for every player who joins (Play with N clients tries it in the editor)."
            }
        }
    }

    /// The script template it carries and the file it is written to.
    pub fn template(self) -> (&'static str, &'static str) {
        match self {
            GameplayPreset::SpawnPoint => ("Spawn point", "scripts/spawn_point.spk"),
            GameplayPreset::Checkpoint => ("Checkpoint", "scripts/checkpoint.spk"),
            GameplayPreset::KillZone => ("Kill zone", "scripts/kill_zone.spk"),
            GameplayPreset::JumpPad => ("Jump pad", "scripts/jump_pad.spk"),
            GameplayPreset::Goal => ("Goal", "scripts/goal.spk"),
            GameplayPreset::Coin => ("Collectible", "scripts/coin.spk"),
            GameplayPreset::MovingPlatform => ("Moving platform", "scripts/moving_platform.spk"),
            GameplayPreset::DisappearingPlatform => {
                ("Disappearing platform", "scripts/disappearing_platform.spk")
            }
            GameplayPreset::Spinner | GameplayPreset::SpinningPlatform => {
                ("Spinner", "scripts/spinning.spk")
            }
            GameplayPreset::Enemy => ("Enemy chaser", "scripts/enemy.spk"),
            GameplayPreset::GameRules => ("Game rules", "scripts/game_rules.spk"),
            GameplayPreset::TitleScreen => ("Title screen", "scripts/title_screen.spk"),
            GameplayPreset::Multiplayer => ("Multiplayer", "scripts/multiplayer.spk"),
        }
    }
}

fn err(e: impl ToString) -> super::EditorError {
    invalid(e.to_string())
}

fn mesh(p: Primitive, rgb: Vec3, emissive: Vec3) -> MeshRenderer {
    let mut m = Material::color(rgb);
    m.emissive = emissive;
    MeshRenderer::primitive(p, m)
}

fn fixed_body() -> RigidBody {
    RigidBody {
        body_type: BodyType::Fixed,
        ..RigidBody::default()
    }
}

/// A trigger box `size` wide and `height` tall standing on the entity's origin.
fn standing_trigger(size: f32, height: f32) -> Collider {
    Collider {
        shape: ColliderShape::Box {
            half_extents: Vec3::new(size * 0.5, height * 0.5, size * 0.5),
        },
        offset: Vec3::new(0.0, height * 0.5, 0.0),
        is_sensor: true,
        ..Collider::default()
    }
}

/// A child of `parent` drawing a primitive at `at`, scaled by `scale`.
fn visual(
    w: &mut World,
    parent: EntityId,
    name: &str,
    at: Transform,
    mesh: MeshRenderer,
) -> EditorResult<EntityId> {
    let e = w.spawn_named(name);
    w.insert(e, at).map_err(err)?;
    w.insert(e, mesh).map_err(err)?;
    w.set_parent(e, Some(parent)).map_err(err)?;
    Ok(e)
}

/// A HUD text on `canvas` (see `UiPreset::HudText`), anchored at `anchor` with `pivot`.
fn hud_text(
    w: &mut World,
    canvas: EntityId,
    name: &str,
    text: &str,
    anchor: [f32; 2],
    position: [f32; 2],
    size: [f32; 2],
    font: f32,
    align: UiHAlign,
) -> EditorResult<EntityId> {
    use ember_runtime::core::glam::Vec2;
    let e = w.spawn_named(name);
    w.set_parent(e, Some(canvas)).map_err(err)?;
    let anchor = Vec2::from(anchor);
    w.insert(
        e,
        UiRect {
            anchor_min: anchor,
            anchor_max: anchor,
            pivot: anchor,
            position: Vec2::from(position),
            size: Vec2::from(size),
            ..UiRect::default()
        },
    )
    .map_err(err)?;
    w.insert(
        e,
        UiText {
            text: text.into(),
            size: font,
            align,
            valign: ember_runtime::core::ui::UiVAlign::Middle,
            wrap: false,
            outline_width: 4.0,
            outline_color: Vec4::new(0.0, 0.0, 0.0, 0.9),
            shadow_offset: Vec2::splat(3.0),
            shadow_color: Vec4::new(0.0, 0.0, 0.0, 0.45),
            ..UiText::default()
        },
    )
    .map_err(err)?;
    Ok(e)
}

/// The title screen canvas's `sort_order`: drawn over the HUD (0) and other canvases.
pub const TITLE_SORT_ORDER: i32 = 10;

/// The canvas a title screen hides until the game starts: the one holding the texts of
/// the level's Game Rules (the first entity tagged `game_rules` whose script shows its
/// score in a UI text), or else a canvas named "HUD" (the starter game's).
fn rules_hud(w: &World) -> Option<EntityId> {
    let rules = w.entities().into_iter().find_map(|e| {
        let rules = w
            .get::<Tags>(e)
            .is_some_and(|t| t.0.iter().any(|x| x == "game_rules"));
        if !rules {
            return None;
        }
        let label = w
            .get::<Script>(e)
            .and_then(|s| match s.fields.get("score_label") {
                Some(ember_runtime::core::FieldValue::Entity(l)) => Some(*l),
                _ => None,
            })?;
        ember_runtime::bindings_ui::canvas_of(w, label)
    });
    rules.or_else(|| {
        w.entities()
            .into_iter()
            .find(|&e| w.has::<UiCanvas>(e) && w.name(e) == "HUD")
    })
}

/// Nearest an enemy made by Create → Gameplay stands to the player (m, horizontally).
pub const ENEMY_DISTANCE: f32 = 11.0;

/// `at`, moved out horizontally to [`ENEMY_DISTANCE`] from the player (the first entity
/// tagged `player`) when it is closer: along the line from the player through `at`, or
/// in front of the player (-Z) when `at` is right on it.
pub fn away_from_player(world: &World, at: Vec3) -> Vec3 {
    let Some(player) = world.entities().into_iter().find(|&e| {
        world
            .get::<Tags>(e)
            .is_some_and(|t| t.0.iter().any(|x| x == "player"))
    }) else {
        return at;
    };
    let p = world.live_global_transform(player).translation();
    let flat = Vec3::new(at.x - p.x, 0.0, at.z - p.z);
    if !p.is_finite() || flat.length() >= ENEMY_DISTANCE {
        return at;
    }
    let dir = flat.try_normalize().unwrap_or(Vec3::NEG_Z);
    let moved = p + dir * ENEMY_DISTANCE;
    Vec3::new(moved.x, at.y, moved.z)
}

/// The sight range of an enemy made on a floor `arena` metres across
/// (its narrower side): about a third of it, between 4 and the template's
/// 8 m. In a 20 m arena an enemy that sees 8 m sees most of it and never
/// stops chasing; at 6 m the player can get away. `None` keeps the default.
pub fn enemy_sight_for(arena: f32) -> Option<f32> {
    if !arena.is_finite() || arena <= 0.0 {
        return None;
    }
    let sight = (arena * 0.3).clamp(4.0, 8.0);
    (sight < 8.0).then(|| (sight * 2.0).round() / 2.0)
}

/// What the HUD calls a level's collectibles, from their names: "Gem", "Gem (2)" and
/// "Gem 3" are "Gems"; "Coin" or names that differ are "Coins".
pub fn collectible_noun<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> String {
    let base = |name: &str| -> String {
        let name = name.trim();
        // "Gem (2)" and "Gem 3" are copies of "Gem".
        let name = match name.rfind(" (") {
            Some(i) if name.ends_with(')') => &name[..i],
            _ => name,
        };
        name.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ' || c == '_')
            .to_string()
    };
    let mut common: Option<String> = None;
    for name in names {
        let b = base(name.as_ref());
        match &common {
            None => common = Some(b),
            Some(c) if c.eq_ignore_ascii_case(&b) => {}
            Some(_) => return "Coins".into(),
        }
    }
    let Some(word) = common.filter(|w| !w.is_empty() && w.chars().count() <= 24) else {
        return "Coins".into();
    };
    let lower = word.to_lowercase();
    if lower.ends_with('s') {
        word
    } else if lower.ends_with('y')
        && !lower.ends_with("ay")
        && !lower.ends_with("ey")
        && !lower.ends_with("oy")
    {
        format!("{}ies", &word[..word.len() - 1])
    } else {
        format!("{word}s")
    }
}

/// The character the Multiplayer piece spawns for every player.
pub const NETWORK_PLAYER_PREFAB: &str = "prefabs/network_player.prefab.ron";
/// The script of [`NETWORK_PLAYER_PREFAB`].
pub const NETWORK_PLAYER_SCRIPT: &str = "scripts/network_player.spk";

/// The networked character prefab: the Player Character's kinematic capsule with a
/// character controller, the Network player script and a [`NetworkSync`] sending its
/// transform and health to the other players.
fn network_player_prefab() -> EditorResult<String> {
    use crate::gui::commands::{PLAYER_HEIGHT, PLAYER_RADIUS};
    use ember_runtime::core::NetworkSync;
    use ember_runtime::core::scene::Prefab;
    let mut w = World::new();
    let id = w.spawn_named("Network Player");
    w.insert(id, Transform::default()).map_err(err)?;
    w.insert(
        id,
        RigidBody {
            body_type: BodyType::KinematicPosition,
            ..RigidBody::default()
        },
    )
    .map_err(err)?;
    w.insert(
        id,
        Collider {
            shape: ColliderShape::Capsule {
                half_height: PLAYER_HEIGHT * 0.5 - PLAYER_RADIUS,
                radius: PLAYER_RADIUS,
            },
            ..Collider::default()
        },
    )
    .map_err(err)?;
    w.insert(id, CharacterController::default()).map_err(err)?;
    w.insert(id, Script::new(NETWORK_PLAYER_SCRIPT))
        .map_err(err)?;
    w.insert(id, Tags(vec!["network_player".into()]))
        .map_err(err)?;
    w.insert(
        id,
        NetworkSync {
            fields: vec!["health".into()],
            ..NetworkSync::default()
        },
    )
    .map_err(err)?;
    // The unit capsule (2 m x 1 m) scaled to the collider, on a child so the
    // body stays unscaled.
    visual(
        &mut w,
        id,
        "Body",
        Transform::default().with_scale(Vec3::new(
            PLAYER_RADIUS * 2.0,
            PLAYER_HEIGHT * 0.5,
            PLAYER_RADIUS * 2.0,
        )),
        mesh(Primitive::Capsule, Vec3::new(0.25, 0.6, 0.95), Vec3::ZERO),
    )?;
    // A nose shows which way it faces.
    visual(
        &mut w,
        id,
        "Visor",
        Transform::from_translation(Vec3::new(0.0, 0.55, -0.3))
            .with_scale(Vec3::new(0.4, 0.15, 0.12)),
        mesh(Primitive::Cube, Vec3::splat(0.08), Vec3::new(0.2, 0.6, 1.0)),
    )?;
    Prefab::from_world(&w, id)
        .and_then(|p| p.to_ron())
        .map_err(err)
}

/// Is `source` a copy of the template `template_source` (possibly edited
/// since)? Templates start with a comment naming the piece ("// Enemy
/// chaser: runs after the player…"); a project's own script of the same
/// file name (`scripts/enemy.spk` written by hand) does not.
pub fn is_template_copy(source: &str, template_source: &str) -> bool {
    let first = |s: &str| {
        s.lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_string)
    };
    match (first(source), first(template_source)) {
        (Some(a), Some(b)) => a == b && b.starts_with("//"),
        _ => false,
    }
}

impl EditorCore {
    /// The script file a new `preset` piece uses: its usual file
    /// (`scripts/enemy.spk`) when that is missing or a copy of the piece's
    /// template (see [`is_template_copy`]); otherwise, since the project
    /// has its own script of that name, a file named after the template
    /// (`scripts/enemy_chaser.spk`, then `scripts/enemy_chaser_2.spk`, …)
    /// under the same rule. A piece never binds a user's unrelated script.
    pub fn gameplay_script_path(&self, preset: GameplayPreset) -> String {
        let (template_name, usual) = preset.template();
        let source = script_templates::source(template_name);
        let usable = |path: &str| {
            !self.assets.exists(path)
                || self
                    .assets
                    .read_string(path)
                    .is_ok_and(|text| is_template_copy(&text, source))
        };
        if usable(usual) {
            return usual.to_string();
        }
        let stem = template_name.to_lowercase().replace([' ', '-'], "_");
        for n in 1..1000 {
            let candidate = if n == 1 {
                format!("scripts/{stem}.spk")
            } else {
                format!("scripts/{stem}_{n}.spk")
            };
            if candidate != usual && usable(&candidate) {
                return candidate;
            }
        }
        usual.to_string()
    }

    /// How wide (m, its narrower horizontal side) the floor under `at` is:
    /// the mesh a ray straight down from just above `at` hits first.
    pub fn arena_size(&mut self, at: Vec3) -> Option<f32> {
        let hit = self.raycast_surface(at + Vec3::Y * 0.5, Vec3::NEG_Y, &[], false)?;
        let floor = hit.entity?;
        let (lo, hi) = self.world_bounds(&[floor])?;
        let size = hi - lo;
        Some(size.x.min(size.z))
    }

    /// Creates a Create → Gameplay object standing at `at` (under `parent` when given,
    /// keeping its world placement), writing its script template to its file first when
    /// that file does not exist yet. The object is one undo step. Returns the new
    /// entity (for [`GameplayPreset::GameRules`], the entity holding the rules).
    ///
    /// # Errors
    /// An unknown parent, a non-finite position, or a script file that cannot be
    /// written.
    pub fn create_gameplay(
        &mut self,
        preset: GameplayPreset,
        at: Vec3,
        parent: Option<EntityId>,
    ) -> EditorResult<EntityId> {
        self.create_gameplay_in(
            preset,
            at,
            super::placement::Nest {
                parent,
                index: None,
            },
        )
    }

    /// [`EditorCore::create_gameplay`] nested at `nest` (the Create menu's
    /// target: the active folder). The piece is named uniquely ("Coin",
    /// "Coin (2)", ...) so pieces of a kind can be told apart in the
    /// Hierarchy and the command palette. One undo step.
    pub fn create_gameplay_in(
        &mut self,
        preset: GameplayPreset,
        at: Vec3,
        nest: super::placement::Nest,
    ) -> EditorResult<EntityId> {
        let parent = nest.parent;
        if !at.is_finite() {
            return Err(invalid("the position must be finite"));
        }
        if let Some(p) = parent
            && !self.active_world().contains(p)
        {
            return Err(invalid(format!("entity {p} does not exist")));
        }
        // An enemy made where the player stands would hit it before the game has
        // properly started.
        let at = if preset == GameplayPreset::Enemy {
            away_from_player(self.active_world(), at)
        } else {
            at
        };
        let (template_name, _) = preset.template();
        let template = script_templates::SCRIPT_TEMPLATES
            .iter()
            .find(|t| t.name == template_name)
            .ok_or_else(|| invalid(format!("no script template called {template_name}")))?;
        let path_buf = self.gameplay_script_path(preset);
        let path = path_buf.as_str();
        if !self.assets.exists(path) {
            self.write_script(path, template.source, true)?;
        }
        // The character every player gets, with its script.
        if preset == GameplayPreset::Multiplayer {
            if !self.assets.exists(NETWORK_PLAYER_SCRIPT) {
                self.write_script(
                    NETWORK_PLAYER_SCRIPT,
                    script_templates::source("Network player"),
                    true,
                )?;
            }
            if !self.assets.exists(NETWORK_PLAYER_PREFAB) {
                self.write_asset_text(NETWORK_PLAYER_PREFAB, &network_player_prefab()?)?;
            }
        }
        let tags: Vec<String> = template.tags.iter().map(|t| (*t).to_string()).collect();
        let script = Script {
            path: path.to_string(),
            ..Script::default()
        };
        // The fields the script file in the project has (an older copy of a template may
        // lack fields a newer piece fills in): `(name, is an entity field)`.
        let fields: Vec<(String, bool)> = self
            .script_exports(path)
            .into_iter()
            .map(|e| (e.name, e.ty == spark::Type::Entity))
            .collect();
        let has_entity_field = |fields: &[(String, bool)], name: &str| {
            fields.iter().any(|(n, entity)| n == name && *entity)
        };
        // A respawn is heard: the Spawn point plays the starter "hurt" sound,
        // copied into the project the first time.
        let respawn_sound = if preset == GameplayPreset::SpawnPoint
            && fields.iter().any(|(n, _)| n == "respawn_sound")
        {
            Some(self.add_starter_content("sounds/hurt.wav")?.path)
        } else {
            None
        };
        // The rules show the player's health when something in the level can
        // hurt it (an enemy, a hazard).
        let hurts = {
            let w = self.active_world();
            w.entities().into_iter().any(|e| {
                w.get::<Tags>(e)
                    .is_some_and(|t| t.0.iter().any(|x| x == "enemy"))
                    || w.get::<Script>(e)
                        .is_some_and(|s| s.slots().any(|slot| slot.path.ends_with("hazard.spk")))
            })
        };
        // A spinner kills and turns fast; a spinning platform carries and
        // turns slowly (the same script; `kills` is written out so the
        // collision view knows it is deadly).
        let spin = match preset {
            GameplayPreset::Spinner => Some((true, 90.0)),
            GameplayPreset::SpinningPlatform => Some((false, 30.0)),
            _ => None,
        }
        .filter(|_| {
            fields.iter().any(|(n, _)| n == "kills")
                && fields.iter().any(|(n, _)| n == "degrees_per_second")
        });
        // An enemy in a small arena sees less far (see `enemy_sight_for`).
        let enemy_sight =
            if preset == GameplayPreset::Enemy && fields.iter().any(|(n, _)| n == "sight_range") {
                self.arena_size(at).and_then(enemy_sight_for)
            } else {
                None
            };
        let show_health = preset == GameplayPreset::GameRules
            && hurts
            && fields.iter().any(|(n, _)| n == "show_health");
        // The title screen shows the game's name.
        let game_title = match self.manifest.name.trim() {
            "" => "My Game".to_string(),
            name => name.to_string(),
        };
        let label = preset.label();
        self.edit(&format!("Create {label}"), move |w, _| {
            let mut script = script;
            let name = match preset {
                GameplayPreset::GameRules => "Game Rules",
                p => p.label(),
            };
            let id = w.spawn_named(super::unique_instance_name(w, name));
            if let Some(path) = respawn_sound {
                script.fields.insert(
                    "respawn_sound".into(),
                    ember_runtime::core::FieldValue::Str(path),
                );
            }
            if let Some(sight) = enemy_sight {
                script.fields.insert(
                    "sight_range".into(),
                    ember_runtime::core::FieldValue::Float(f64::from(sight)),
                );
            }
            if let Some((kills, speed)) = spin {
                script
                    .fields
                    .insert("kills".into(), ember_runtime::core::FieldValue::Bool(kills));
                script.fields.insert(
                    "degrees_per_second".into(),
                    ember_runtime::core::FieldValue::Float(speed),
                );
            }
            if show_health {
                script.fields.insert(
                    "show_health".into(),
                    ember_runtime::core::FieldValue::Bool(true),
                );
            }
            let mut t = Transform::from_translation(at);
            match preset {
                GameplayPreset::SpawnPoint => {
                    // A solid blue pad, 2 m across, to stand on.
                    t.translation.y += 0.05;
                    t.scale = Vec3::new(2.0, 0.1, 2.0);
                    w.insert(
                        id,
                        mesh(
                            Primitive::Cylinder,
                            Vec3::new(0.2, 0.55, 1.0),
                            Vec3::new(0.05, 0.15, 0.4),
                        ),
                    )
                    .map_err(err)?;
                    w.insert(id, fixed_body()).map_err(err)?;
                    w.insert(
                        id,
                        Collider {
                            shape: ColliderShape::Cylinder {
                                half_height: 0.5,
                                radius: 0.5,
                            },
                            ..Collider::default()
                        },
                    )
                    .map_err(err)?;
                }
                GameplayPreset::Checkpoint | GameplayPreset::Goal => {
                    // An invisible trigger 2 m tall over a thin pad (its child), so a
                    // character walking over the pad is inside it.
                    w.insert(id, standing_trigger(2.0, 2.0)).map_err(err)?;
                    let (rgb, glow) = if preset == GameplayPreset::Goal {
                        (Vec3::new(0.3, 0.9, 0.35), Vec3::new(0.1, 0.5, 0.15))
                    } else {
                        (Vec3::new(1.0, 0.8, 0.2), Vec3::ZERO)
                    };
                    visual(
                        w,
                        id,
                        "Pad",
                        Transform::from_translation(Vec3::new(0.0, 0.05, 0.0))
                            .with_scale(Vec3::new(2.0, 0.1, 2.0)),
                        mesh(Primitive::Cylinder, rgb, glow),
                    )?;
                    // A pole marks it from afar.
                    visual(
                        w,
                        id,
                        "Pole",
                        Transform::from_translation(Vec3::new(0.0, 1.0, -0.8))
                            .with_scale(Vec3::new(0.08, 2.0, 0.08)),
                        mesh(Primitive::Cylinder, Vec3::splat(0.85), Vec3::ZERO),
                    )?;
                    visual(
                        w,
                        id,
                        "Flag",
                        Transform::from_translation(Vec3::new(0.3, 1.75, -0.8))
                            .with_scale(Vec3::new(0.6, 0.4, 0.04)),
                        mesh(Primitive::Cube, rgb, glow),
                    )?;
                }
                GameplayPreset::JumpPad => {
                    // A trigger 0.6 m tall over a springy disc (its child), so a
                    // character walking onto the disc is inside it.
                    w.insert(id, standing_trigger(1.8, 0.6)).map_err(err)?;
                    visual(
                        w,
                        id,
                        "Pad",
                        Transform::from_translation(Vec3::new(0.0, 0.1, 0.0))
                            .with_scale(Vec3::new(1.8, 0.2, 1.8)),
                        mesh(
                            Primitive::Cylinder,
                            Vec3::new(0.65, 0.25, 0.95),
                            Vec3::new(0.35, 0.1, 0.6),
                        ),
                    )?;
                    // An arrow-like cone on top says "up".
                    visual(
                        w,
                        id,
                        "Arrow",
                        Transform::from_translation(Vec3::new(0.0, 0.35, 0.0))
                            .with_scale(Vec3::new(0.6, 0.3, 0.6)),
                        mesh(
                            Primitive::Cone,
                            Vec3::new(1.0, 0.85, 0.3),
                            Vec3::new(0.5, 0.4, 0.05),
                        ),
                    )?;
                }
                GameplayPreset::KillZone => {
                    // A glowing red slab whose top stands 0.3 m off the ground, so a
                    // character walking onto it touches it.
                    t.translation.y += 0.15;
                    t.scale = Vec3::new(4.0, 0.3, 4.0);
                    w.insert(
                        id,
                        mesh(
                            Primitive::Cube,
                            Vec3::new(0.9, 0.12, 0.08),
                            Vec3::new(1.2, 0.15, 0.05),
                        ),
                    )
                    .map_err(err)?;
                    w.insert(
                        id,
                        Collider {
                            is_sensor: true,
                            ..Collider::default()
                        },
                    )
                    .map_err(err)?;
                }
                GameplayPreset::Coin => {
                    // The entity spins around its up axis; the disc standing upright is
                    // its child, so it turns like a coin.
                    t.translation.y += 1.0;
                    w.insert(
                        id,
                        Collider {
                            shape: ColliderShape::Sphere { radius: 0.45 },
                            is_sensor: true,
                            ..Collider::default()
                        },
                    )
                    .map_err(err)?;
                    let mut gold = Material::color(Vec3::new(1.0, 0.78, 0.25));
                    gold.metallic = 1.0;
                    gold.roughness = 0.3;
                    gold.emissive = Vec3::new(0.25, 0.17, 0.02);
                    visual(
                        w,
                        id,
                        "Disc",
                        Transform::default()
                            .with_rotation(Quat::from_rotation_x(std::f32::consts::FRAC_PI_2))
                            .with_scale(Vec3::new(0.6, 0.08, 0.6)),
                        MeshRenderer::primitive(Primitive::Cylinder, gold),
                    )?;
                }
                GameplayPreset::MovingPlatform => {
                    t.translation.y += 0.25;
                    t.scale = Vec3::new(3.0, 0.5, 3.0);
                    w.insert(
                        id,
                        mesh(Primitive::Cube, Vec3::new(0.95, 0.55, 0.2), Vec3::ZERO),
                    )
                    .map_err(err)?;
                    w.insert(
                        id,
                        RigidBody {
                            body_type: BodyType::KinematicPosition,
                            ..RigidBody::default()
                        },
                    )
                    .map_err(err)?;
                    w.insert(id, Collider::default()).map_err(err)?;
                }
                GameplayPreset::DisappearingPlatform => {
                    // A pale blue slab to stand on; the script makes it a
                    // trigger and see-through while it is gone.
                    t.translation.y += 0.25;
                    t.scale = Vec3::new(3.0, 0.5, 3.0);
                    w.insert(
                        id,
                        mesh(
                            Primitive::Cube,
                            Vec3::new(0.45, 0.8, 0.95),
                            Vec3::new(0.02, 0.06, 0.1),
                        ),
                    )
                    .map_err(err)?;
                    w.insert(id, fixed_body()).map_err(err)?;
                    w.insert(id, Collider::default()).map_err(err)?;
                }
                GameplayPreset::Spinner => {
                    // A kinematic body turning around its up axis: a hub with
                    // a glowing bar across it at waist height, both solid (the
                    // bar's collider is the part that sweeps the player off).
                    w.insert(
                        id,
                        RigidBody {
                            body_type: BodyType::KinematicPosition,
                            ..RigidBody::default()
                        },
                    )
                    .map_err(err)?;
                    let hub = visual(
                        w,
                        id,
                        "Hub",
                        Transform::from_translation(Vec3::new(0.0, 0.6, 0.0))
                            .with_scale(Vec3::new(0.7, 1.2, 0.7)),
                        mesh(Primitive::Cylinder, Vec3::splat(0.25), Vec3::ZERO),
                    )?;
                    w.insert(
                        hub,
                        Collider {
                            shape: ColliderShape::Cylinder {
                                half_height: 0.5,
                                radius: 0.5,
                            },
                            ..Collider::default()
                        },
                    )
                    .map_err(err)?;
                    let bar = visual(
                        w,
                        id,
                        "Bar",
                        Transform::from_translation(Vec3::new(0.0, 0.9, 0.0))
                            .with_scale(Vec3::new(8.0, 0.35, 0.35)),
                        mesh(
                            Primitive::Cube,
                            Vec3::new(0.95, 0.2, 0.1),
                            Vec3::new(0.9, 0.12, 0.04),
                        ),
                    )?;
                    w.insert(bar, Collider::default()).map_err(err)?;
                }
                GameplayPreset::SpinningPlatform => {
                    // A wide disc on a kinematic body, with a stripe across
                    // it so the turning shows.
                    t.translation.y += 0.2;
                    t.scale = Vec3::new(5.0, 0.4, 5.0);
                    w.insert(
                        id,
                        mesh(Primitive::Cylinder, Vec3::new(0.95, 0.75, 0.3), Vec3::ZERO),
                    )
                    .map_err(err)?;
                    w.insert(
                        id,
                        RigidBody {
                            body_type: BodyType::KinematicPosition,
                            ..RigidBody::default()
                        },
                    )
                    .map_err(err)?;
                    w.insert(
                        id,
                        Collider {
                            shape: ColliderShape::Cylinder {
                                half_height: 0.5,
                                radius: 0.5,
                            },
                            ..Collider::default()
                        },
                    )
                    .map_err(err)?;
                    visual(
                        w,
                        id,
                        "Stripe",
                        Transform::from_translation(Vec3::new(0.0, 0.03, 0.0))
                            .with_scale(Vec3::new(0.95, 1.0, 0.07)),
                        mesh(Primitive::Cube, Vec3::new(0.9, 0.35, 0.1), Vec3::ZERO),
                    )?;
                }
                GameplayPreset::Enemy => {
                    // A red capsule standing on its feet, moved by the character motor.
                    t.translation.y += 1.0;
                    w.insert(
                        id,
                        mesh(Primitive::Capsule, Vec3::new(0.9, 0.2, 0.2), Vec3::ZERO),
                    )
                    .map_err(err)?;
                    w.insert(
                        id,
                        RigidBody {
                            body_type: BodyType::KinematicPosition,
                            ..RigidBody::default()
                        },
                    )
                    .map_err(err)?;
                    w.insert(
                        id,
                        Collider {
                            shape: ColliderShape::Capsule {
                                half_height: 0.5,
                                radius: 0.5,
                            },
                            ..Collider::default()
                        },
                    )
                    .map_err(err)?;
                    w.insert(id, CharacterController::default()).map_err(err)?;
                }
                GameplayPreset::GameRules => {
                    // The rules live on an empty entity; the texts on a screen canvas.
                    let canvas = w.spawn_named(super::unique_instance_name(w, "HUD"));
                    w.insert(canvas, UiCanvas::default()).map_err(err)?;
                    // What the rules script shows at the start, so the
                    // scene view's preview matches the game: the collectibles
                    // the level has already, called what they are ("Gems").
                    let coins: Vec<EntityId> = w
                        .entities()
                        .into_iter()
                        .filter(|&e| {
                            w.get::<Tags>(e)
                                .is_some_and(|t| t.0.iter().any(|x| x == "coin"))
                        })
                        .collect();
                    let noun = collectible_noun(coins.iter().map(|&e| w.name(e)));
                    let score_line = if coins.is_empty() {
                        "Score 0".to_string()
                    } else {
                        format!("{noun} 0 / {}", coins.len())
                    };
                    if !coins.is_empty() && fields.iter().any(|(n, _)| n == "collectible_name") {
                        script.fields.insert(
                            "collectible_name".into(),
                            ember_runtime::core::FieldValue::Str(noun),
                        );
                    }
                    let score = hud_text(
                        w,
                        canvas,
                        "Score Text",
                        &score_line,
                        [0.0, 0.0],
                        [32.0, 24.0],
                        [560.0, 72.0],
                        56.0,
                        UiHAlign::Left,
                    )?;
                    let timer = hud_text(
                        w,
                        canvas,
                        "Timer Text",
                        "0:00",
                        [1.0, 0.0],
                        [-32.0, 24.0],
                        [360.0, 72.0],
                        56.0,
                        UiHAlign::Right,
                    )?;
                    let message = hud_text(
                        w,
                        canvas,
                        "Message Text",
                        "",
                        [0.5, 0.5],
                        [0.0, 0.0],
                        [1200.0, 240.0],
                        72.0,
                        UiHAlign::Center,
                    )?;
                    // The rules fill in their own texts, found by reference, not by
                    // name: a second Game Rules + HUD never writes into the first HUD.
                    for (field, text) in [
                        ("score_label", score),
                        ("timer_label", timer),
                        ("message_label", message),
                    ] {
                        if has_entity_field(&fields, field) {
                            script.fields.insert(
                                field.into(),
                                ember_runtime::core::FieldValue::Entity(text),
                            );
                        }
                    }
                }
                GameplayPreset::TitleScreen => {
                    // A screen canvas drawn over the HUD holds the menu and its script
                    // (UI events go to the nearest ancestor with the hook).
                    t = Transform::default();
                    w.insert(
                        id,
                        UiCanvas {
                            sort_order: TITLE_SORT_ORDER,
                            ..UiCanvas::default()
                        },
                    )
                    .map_err(err)?;
                    let menu = super::ui::build_title_menu(w, id, &game_title)?;
                    let hud = rules_hud(w).map(|h| ("hud", h));
                    for (field, e) in menu.fields.into_iter().chain(hud) {
                        if has_entity_field(&fields, field) {
                            script
                                .fields
                                .insert(field.into(), ember_runtime::core::FieldValue::Entity(e));
                        }
                    }
                }
                GameplayPreset::Multiplayer => {
                    // A screen canvas over the HUD holds the menu and its script.
                    t = Transform::default();
                    w.insert(
                        id,
                        UiCanvas {
                            sort_order: TITLE_SORT_ORDER + 1,
                            ..UiCanvas::default()
                        },
                    )
                    .map_err(err)?;
                    for (field, e) in super::ui::build_multiplayer_menu(w, id)? {
                        if has_entity_field(&fields, field) {
                            script
                                .fields
                                .insert(field.into(), ember_runtime::core::FieldValue::Entity(e));
                        }
                    }
                    // Characters appear on the level's spawn point when it has one.
                    let spawn = w.entities().into_iter().find(|&e| {
                        w.get::<Tags>(e)
                            .is_some_and(|t| t.0.iter().any(|x| x == "spawn_point"))
                    });
                    if let Some(spawn) = spawn
                        && has_entity_field(&fields, "spawn_point")
                    {
                        script.fields.insert(
                            "spawn_point".into(),
                            ember_runtime::core::FieldValue::Entity(spawn),
                        );
                    }
                }
            }
            w.insert(id, t).map_err(err)?;
            w.insert(id, script).map_err(err)?;
            if !tags.is_empty() {
                w.insert(id, Tags(tags)).map_err(err)?;
            }
            // A piece built of parts (a coin's disc, a checkpoint's pad,
            // pole and flag) is one object: picked whole in the scene view
            // and shown collapsed in the Hierarchy, like a prefab instance.
            // A menu is not: its buttons and texts are edited one by one.
            if !matches!(
                preset,
                GameplayPreset::TitleScreen | GameplayPreset::Multiplayer
            ) && !w.children_ordered(id).is_empty()
            {
                w.insert(
                    id,
                    ember_runtime::core::EditorFlags {
                        select_as_group: true,
                        ..Default::default()
                    },
                )
                .map_err(err)?;
            }
            super::placement::apply_nest(w, id, nest).map_err(err)?;
            Ok(id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enemies_are_made_away_from_the_player() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        // Without a player, where asked.
        let e = core
            .create_gameplay(GameplayPreset::Enemy, Vec3::new(1.0, 0.0, 0.0), None)
            .unwrap();
        let at = core.world.live_global_transform(e).translation();
        assert!((at.x - 1.0).abs() < 1e-4, "{at}");
        let player = core.create_entity("Player", None, None).unwrap();
        core.world
            .insert(player, Tags(vec!["player".into()]))
            .unwrap();
        // 1.5 m from the player: moved out of its sight, on the same side.
        let e = core
            .create_gameplay(GameplayPreset::Enemy, Vec3::new(1.5, 0.0, 0.0), None)
            .unwrap();
        let at = core.world.live_global_transform(e).translation();
        assert!(
            (at.x - ENEMY_DISTANCE).abs() < 1e-3 && at.z.abs() < 1e-3,
            "{at}"
        );
        // Right on it: in front of it.
        let at = away_from_player(&core.world, Vec3::ZERO);
        assert!((at.z + ENEMY_DISTANCE).abs() < 1e-3, "{at}");
        // Far enough already: kept.
        let far = Vec3::new(0.0, 2.0, 20.0);
        assert_eq!(away_from_player(&core.world, far), far);
    }

    #[test]
    fn enemies_in_a_small_arena_see_less_far() {
        use ember_runtime::core::{BlockoutShape, FieldValue};
        assert_eq!(enemy_sight_for(20.0), Some(6.0));
        assert_eq!(enemy_sight_for(10.0), Some(4.0));
        assert_eq!(enemy_sight_for(60.0), None, "big levels keep 8 m");
        assert_eq!(enemy_sight_for(f32::NAN), None);
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let sight = |core: &EditorCore, e: EntityId| {
            core.world
                .get::<Script>(e)
                .and_then(|s| s.fields.get("sight_range").cloned())
        };
        // A 20 m arena floor.
        core.create_blockout(
            BlockoutShape::Platform {
                width: 20.0,
                depth: 20.0,
                height: 0.5,
            },
            None,
            Transform::from_translation(Vec3::new(0.0, -0.5, 0.0)),
        )
        .unwrap();
        let e = core
            .create_gameplay(GameplayPreset::Enemy, Vec3::new(3.0, 0.0, 3.0), None)
            .unwrap();
        assert_eq!(sight(&core, e), Some(FieldValue::Float(6.0)));
        // Off the arena (nothing under it): the template's default.
        let e = core
            .create_gameplay(GameplayPreset::Enemy, Vec3::new(80.0, 0.0, 0.0), None)
            .unwrap();
        assert_eq!(sight(&core, e), None);
    }

    #[test]
    fn spawn_points_are_heard_and_rules_show_health_where_it_matters() {
        use ember_runtime::core::FieldValue;
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let field = |core: &EditorCore, id: EntityId, name: &str| {
            core.world
                .get::<Script>(id)
                .and_then(|s| s.fields.get(name).cloned())
        };
        let spawn = core
            .create_gameplay(GameplayPreset::SpawnPoint, Vec3::ZERO, None)
            .unwrap();
        let Some(FieldValue::Str(sound)) = field(&core, spawn, "respawn_sound") else {
            panic!("the spawn point has a respawn sound");
        };
        assert!(core.assets.exists(&sound), "{sound} was copied in");
        // No enemy: no health on the HUD.
        let calm = core
            .create_gameplay(GameplayPreset::GameRules, Vec3::ZERO, None)
            .unwrap();
        assert_eq!(field(&core, calm, "show_health"), None);
        core.create_gameplay(GameplayPreset::Enemy, Vec3::new(20.0, 0.0, 0.0), None)
            .unwrap();
        let rules = core
            .create_gameplay(GameplayPreset::GameRules, Vec3::ZERO, None)
            .unwrap();
        assert_eq!(
            field(&core, rules, "show_health"),
            Some(FieldValue::Bool(true))
        );
    }

    #[test]
    fn collectibles_are_called_by_their_name() {
        assert_eq!(collectible_noun::<&str>([]), "Coins");
        assert_eq!(collectible_noun(["Coin", "Coin (2)"]), "Coins");
        assert_eq!(
            collectible_noun(["Gem", "Gem (2)", "Gem 3", "gem_4"]),
            "Gems"
        );
        assert_eq!(collectible_noun(["Berry", "Berry (2)"]), "Berries");
        assert_eq!(collectible_noun(["Key"]), "Keys");
        assert_eq!(collectible_noun(["Stars"]), "Stars");
        assert_eq!(collectible_noun(["Gem", "Coin"]), "Coins", "mixed");
    }

    #[test]
    fn a_piece_never_binds_the_projects_own_script_of_the_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        // Lena's own enemy, written before using Create → Gameplay → Enemy.
        let mine = "// My enemy with a state machine.\nexport var hp: int = 3\n";
        core.write_script("scripts/enemy.spk", mine, true).unwrap();
        let a = core
            .create_gameplay(GameplayPreset::Enemy, Vec3::new(5.0, 0.0, 5.0), None)
            .unwrap();
        let path = core.world.get::<Script>(a).unwrap().path.clone();
        assert_eq!(path, "scripts/enemy_chaser.spk");
        assert_eq!(
            core.assets.read_string(&path).unwrap(),
            script_templates::source("Enemy chaser")
        );
        assert_eq!(core.assets.read_string("scripts/enemy.spk").unwrap(), mine);
        // A second enemy reuses the piece's own file, edits included.
        let edited = format!("{}\n// tuned\n", script_templates::source("Enemy chaser"));
        core.write_script(&path, &edited, true).unwrap();
        let b = core
            .create_gameplay(GameplayPreset::Enemy, Vec3::new(-5.0, 0.0, 5.0), None)
            .unwrap();
        assert_eq!(core.world.get::<Script>(b).unwrap().path, path);
        assert_eq!(core.assets.read_string(&path).unwrap(), edited);
        // A project whose usual file is the template (edited) keeps using it.
        let dir2 = tempfile::tempdir().unwrap();
        let mut core2 = EditorCore::open(dir2.path(), true).unwrap();
        let tuned = format!("{}\n// faster\n", script_templates::source("Collectible"));
        core2
            .write_script("scripts/coin.spk", &tuned, true)
            .unwrap();
        let c = core2
            .create_gameplay(GameplayPreset::Coin, Vec3::ZERO, None)
            .unwrap();
        assert_eq!(
            core2.world.get::<Script>(c).unwrap().path,
            "scripts/coin.spk"
        );
        assert!(is_template_copy(
            &tuned,
            script_templates::source("Collectible")
        ));
        assert!(!is_template_copy(
            mine,
            script_templates::source("Enemy chaser")
        ));
        assert!(!is_template_copy(
            "",
            script_templates::source("Enemy chaser")
        ));
    }

    #[test]
    fn names_round_trip_and_templates_exist() {
        for p in GameplayPreset::ALL {
            assert_eq!(GameplayPreset::from_name(p.name()), Some(p));
            assert_eq!(GameplayPreset::from_name(p.label()), Some(p));
            let (template, path) = p.template();
            assert!(
                !script_templates::source(template).is_empty(),
                "{template} is a template"
            );
            assert!(path.starts_with("scripts/") && path.ends_with(".spk"));
            assert!(!p.description().is_empty());
        }
        assert_eq!(GameplayPreset::from_name("nope"), None);
    }

    #[test]
    fn every_gameplay_object_is_one_undo_step_with_its_script() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        for p in GameplayPreset::ALL {
            let before = core.world.entities().len();
            let id = core
                .create_gameplay(p, Vec3::new(1.0, 0.0, 2.0), None)
                .unwrap();
            let (template, path) = p.template();
            assert_eq!(
                core.world.get::<Script>(id).map(|s| s.path.clone()),
                Some(path.to_string()),
                "{p:?}"
            );
            let source = core.assets.read_string(path).unwrap();
            assert_eq!(source, script_templates::source(template));
            for tag in script_templates::SCRIPT_TEMPLATES[script_templates::index(template)].tags {
                assert!(
                    core.world
                        .get::<Tags>(id)
                        .is_some_and(|t| t.0.iter().any(|x| x == tag)),
                    "{p:?} carries {tag}"
                );
            }
            // A moving object is never left Static.
            assert!(core.static_mover(id).is_none(), "{p:?}");
            assert_eq!(
                core.history.undo_label(),
                Some(format!("Create {}", p.label()).as_str())
            );
            core.undo().unwrap();
            assert_eq!(core.world.entities().len(), before, "{p:?}: one undo step");
            core.redo().unwrap();
        }
        // Triggers reach up far enough for a walking character to touch them.
        let player = core.create_entity("Player", None, None).unwrap();
        core.world
            .insert(player, Tags(vec!["player".into()]))
            .unwrap();
        let problems = core.trigger_problems();
        assert!(
            problems.iter().all(|p| !p.never_fires()),
            "{:?}",
            problems
                .iter()
                .map(|p| p.message(&core.world))
                .collect::<Vec<_>>()
        );
        // An edited script file is kept, not overwritten.
        core.write_script("scripts/coin.spk", "// mine\nfn on_start() {}\n", true)
            .unwrap();
        core.create_gameplay(GameplayPreset::Coin, Vec3::ZERO, None)
            .unwrap();
        assert!(
            core.assets
                .read_string("scripts/coin.spk")
                .unwrap()
                .starts_with("// mine")
        );
        assert!(
            core.create_gameplay(GameplayPreset::Coin, Vec3::NAN, None)
                .is_err()
        );
        assert!(
            core.create_gameplay(GameplayPreset::Coin, Vec3::ZERO, Some(EntityId(999_999)))
                .is_err()
        );
    }

    #[test]
    fn the_title_screen_is_a_menu_canvas_connected_to_its_script() {
        use ember_runtime::core::FieldValue;
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.manifest.name = "Sky Hopper".into();
        let rules = core
            .create_gameplay(GameplayPreset::GameRules, Vec3::ZERO, None)
            .unwrap();
        let title = core
            .create_gameplay(GameplayPreset::TitleScreen, Vec3::new(3.0, 0.0, 1.0), None)
            .unwrap();
        let w = &core.world;
        assert_eq!(w.name(title), "Title Screen");
        let canvas = w.get::<UiCanvas>(title).map(|c| c.sort_order);
        assert_eq!(canvas, Some(TITLE_SORT_ORDER), "drawn over the HUD");
        assert_eq!(*w.get::<Transform>(title).unwrap(), Transform::default());
        assert!(
            !w.editor_flags(title).select_as_group,
            "its buttons are picked one by one"
        );
        let field = |name: &str| match w.get::<Script>(title).unwrap().fields.get(name) {
            Some(FieldValue::Entity(e)) => *e,
            other => panic!("{name}: {other:?}"),
        };
        // Every part the script talks to is connected, by reference.
        for (name, part) in [
            ("menu", "Menu"),
            ("buttons", "Buttons"),
            ("play_button", "Play Button"),
            ("options_button", "Options Button"),
            ("quit_button", "Quit Button"),
            ("options_panel", "Options"),
            ("volume_slider", "Volume Slider"),
            ("back_button", "Back Button"),
        ] {
            let e = field(name);
            assert_eq!(w.name(e), part);
            assert_eq!(
                ember_runtime::bindings_ui::canvas_of(w, e),
                Some(title),
                "{part} is on the title canvas"
            );
        }
        // The Game Rules' HUD is hidden until the game starts.
        let hud = w.parent(w.find_by_name("Score Text").unwrap()).unwrap();
        assert_eq!(field("hud"), hud);
        assert!(w.get::<Script>(rules).is_some());
        // The game's name is the title; the Options panel starts hidden.
        let heading = w.find_by_name("Title").unwrap();
        assert_eq!(
            w.get::<UiText>(heading).map(|t| t.text.clone()).as_deref(),
            Some("Sky Hopper")
        );
        let panel = field("options_panel");
        assert!(!w.get::<UiRect>(panel).unwrap().visible);
        let slider = w
            .get::<ember_runtime::core::ui::UiSlider>(field("volume_slider"))
            .map(|s| (s.value, s.step, s.fill.is_valid(), s.handle.is_valid()));
        assert_eq!(slider, Some((1.0, 0.05, true, true)));
        // The menu lays out inside the screen, the buttons in a column.
        use ember_runtime::core::glam::Vec2;
        let screen = Vec2::new(1280.0, 720.0);
        let layout = core.ui_layout(screen, 1.0);
        let rect = |name: &str| {
            let e = core.world.find_by_name(name).unwrap();
            layout.screen_rect(layout.index_of(e).unwrap())
        };
        let (play, options, quit) = (
            rect("Play Button"),
            rect("Options Button"),
            rect("Quit Button"),
        );
        assert!(play.max.y <= options.min.y && options.max.y <= quit.min.y);
        assert!(quit.max.y <= 720.0 && rect("Title").min.y >= 0.0);
        // Without Game Rules, a canvas called "HUD" is the one hidden.
        let dir2 = tempfile::tempdir().unwrap();
        let mut plain = EditorCore::open(dir2.path(), true).unwrap();
        let hud = plain.create_entity("HUD", None, None).unwrap();
        plain.world.insert(hud, UiCanvas::default()).unwrap();
        let t = plain
            .create_gameplay(GameplayPreset::TitleScreen, Vec3::ZERO, None)
            .unwrap();
        assert_eq!(
            plain.world.get::<Script>(t).unwrap().fields.get("hud"),
            Some(&FieldValue::Entity(hud))
        );
        // A project without a name gets a placeholder title.
        core.manifest.name = String::new();
        core.create_gameplay(GameplayPreset::TitleScreen, Vec3::ZERO, None)
            .unwrap();
        let titles: Vec<String> = core
            .world
            .entities()
            .into_iter()
            .filter(|&e| core.world.name(e) == "Title")
            .filter_map(|e| core.world.get::<UiText>(e).map(|t| t.text.clone()))
            .collect();
        assert_eq!(titles, ["Sky Hopper", "My Game"]);
    }

    #[test]
    fn pieces_are_numbered_picked_whole_and_go_into_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        let a = core
            .create_gameplay(GameplayPreset::Coin, Vec3::ZERO, None)
            .unwrap();
        let b = core
            .create_gameplay(GameplayPreset::Coin, Vec3::X, None)
            .unwrap();
        assert_eq!(core.world.name(a), "Coin");
        assert_eq!(core.world.name(b), "Coin (2)");
        // A coin is a root with a disc: one object in the scene view and
        // a collapsed row in the Hierarchy.
        assert!(!core.world.children_ordered(a).is_empty());
        assert!(core.world.editor_flags(a).select_as_group);
        let folder = core.create_scene_folder("Area", None, &[]).unwrap();
        let nest = super::super::placement::Nest {
            parent: Some(folder),
            index: None,
        };
        let c = core
            .create_gameplay_in(GameplayPreset::Checkpoint, Vec3::new(4.0, 0.0, 0.0), nest)
            .unwrap();
        assert_eq!(core.world.parent(c), Some(folder));
        let at = core.world.live_global_transform(c).translation();
        assert!((at.x - 4.0).abs() < 1e-4, "kept its place: {at}");
        assert!(core.world.editor_flags(c).select_as_group);
        // The HUD shows what the rules script will show at the start.
        let rules = core
            .create_gameplay(GameplayPreset::GameRules, Vec3::ZERO, None)
            .unwrap();
        let score = core.world.find_by_name("Score Text").unwrap();
        let text = core.world.get::<UiText>(score).map(|t| t.text.clone());
        assert_eq!(text.as_deref(), Some("Coins 0 / 2"));
        // The rules know their texts by reference.
        let field = |core: &EditorCore, id: EntityId, name: &str| {
            core.world
                .get::<Script>(id)
                .and_then(|s| s.fields.get(name).cloned())
        };
        use ember_runtime::core::FieldValue;
        assert_eq!(
            field(&core, rules, "score_label"),
            Some(FieldValue::Entity(score))
        );
        assert_eq!(
            field(&core, rules, "collectible_name"),
            Some(FieldValue::Str("Coins".into()))
        );
        // A level that already has a "HUD" gets a numbered canvas.
        let canvas = core.world.parent(score).unwrap();
        assert_eq!(core.world.name(canvas), "HUD");
        let second = core
            .create_gameplay(GameplayPreset::GameRules, Vec3::ZERO, None)
            .unwrap();
        // ... and its rules fill in their own texts, not the first HUD's.
        let Some(FieldValue::Entity(second_score)) = field(&core, second, "score_label") else {
            panic!("the second rules have no score label");
        };
        assert_ne!(second_score, score);
        assert_ne!(core.world.parent(second_score), Some(canvas));
        for name in ["timer_label", "message_label"] {
            let Some(FieldValue::Entity(e)) = field(&core, second, name) else {
                panic!("{name}");
            };
            assert_eq!(core.world.parent(e), core.world.parent(second_score));
        }
        let huds: Vec<String> = core
            .world
            .entities()
            .into_iter()
            .map(|e| core.world.name(e).to_string())
            .filter(|n| n.starts_with("HUD"))
            .collect();
        assert_eq!(huds.len(), 2, "{huds:?}");
        assert_ne!(huds[0], huds[1], "{huds:?}");
    }
}
