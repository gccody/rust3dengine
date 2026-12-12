//! Finds scripts that move an entity whose body is Static, and says so before Play.
//!
//! A newcomer puts the Moving platform template on a platform made from a cube with a
//! Static rigid body, presses Play, and the platform does not do what the template
//! promises — without an error. A Static body (or a collider with no body at all, which
//! physics treats as static scenery) is meant to stay where it is: when a script writes
//! its position or rotation every step, physics teleports it there instead of moving it,
//! so it has no velocity, carries nothing that stands on it and shoves through what it
//! meets instead of pushing it. A moving object needs a Kinematic body.
//!
//! The check reads the entity's script: it moves its entity when it assigns
//! `self.position` / `self.rotation` (or a part of them, `self.position.y += …`) or calls
//! `self.translate`, `self.rotate` or `self.look_at`. The inspector shows the problem
//! under the Rigid Body (or the Collider) with a one-click fix
//! ([`EditorCore::make_kinematic`]); RPC clients read it through `physics.static_movers`;
//! the running game warns once per entity in the console when it happens (the physics
//! reports a Static body moved by a script). Attaching a template that moves its entity
//! sets the body itself (`EditorCore::attach_script`).

use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::{BodyType, Collider, EntityId, RigidBody, Script, World};
use ember_runtime::spark::lexer::{TokenKind, tokenize};
use serde_json::{Value, json};

use super::{EditorCore, EditorResult, invalid};

/// Transform properties whose assignment moves the entity.
const MOVING_PROPERTIES: &[&str] = &["position", "rotation"];
/// Entity methods that move the entity they are called on.
const MOVING_METHODS: &[&str] = &["translate", "rotate", "look_at"];

/// Whether a Spark script moves its own entity (see the module docs). Comments and
/// strings never count; reading `self.position` does not either.
pub fn moves_self(source: &str) -> bool {
    use TokenKind as K;
    let (tokens, _) = tokenize(source);
    let kinds: Vec<&TokenKind> = tokens.iter().map(|t| &t.kind).collect();
    for i in 0..kinds.len() {
        if !matches!(kinds[i], K::SelfKw) || !matches!(kinds.get(i + 1), Some(K::Dot)) {
            continue;
        }
        let Some(K::Ident(name)) = kinds.get(i + 2) else {
            continue;
        };
        let mut next = i + 3;
        if MOVING_METHODS.contains(&name.as_str()) && matches!(kinds.get(next), Some(K::LParen)) {
            return true;
        }
        if !MOVING_PROPERTIES.contains(&name.as_str()) {
            continue;
        }
        // `self.position.y` assigns a part of it.
        if matches!(kinds.get(next), Some(K::Dot))
            && matches!(kinds.get(next + 1), Some(K::Ident(_)))
        {
            next += 2;
        }
        if matches!(
            kinds.get(next),
            Some(
                K::Assign
                    | K::PlusAssign
                    | K::MinusAssign
                    | K::StarAssign
                    | K::SlashAssign
                    | K::PercentAssign
            )
        ) {
            return true;
        }
    }
    false
}

/// Whether a strict ancestor of `id` has a rigid body (a collider then belongs to it).
pub fn body_above(world: &World, id: EntityId) -> bool {
    let mut cursor = world.parent(id);
    while let Some(p) = cursor {
        if world.has::<RigidBody>(p) {
            return true;
        }
        cursor = world.parent(p);
    }
    false
}

/// Why a moving entity is static.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaticBody {
    /// Its Rigid Body is Static (fixed).
    Fixed,
    /// It has a collider but no rigid body (static scenery).
    ColliderOnly,
}

/// An entity whose script moves it while its body is static.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticMover {
    /// The entity.
    pub entity: EntityId,
    /// Its script.
    pub script: String,
    /// What makes it static.
    pub body: StaticBody,
}

impl StaticMover {
    /// The inspector's and console's explanation.
    pub fn message(&self) -> String {
        let what = match self.body {
            StaticBody::Fixed => "its Rigid Body is Static",
            StaticBody::ColliderOnly => {
                "it has a collider but no Rigid Body, so it is static scenery"
            }
        };
        format!(
            "{} moves this object, but {what}. Static objects are meant to stay put: moved by a \
             script they jump from place to place, so they don't carry the player or push \
             things. Make it Kinematic to move it smoothly.",
            self.script
        )
    }

    /// JSON for RPC clients.
    pub fn to_json(&self, world: &World) -> Value {
        json!({
            "id": self.entity.0,
            "name": world.name(self.entity),
            "script": self.script,
            "body": match self.body {
                StaticBody::Fixed => "fixed",
                StaticBody::ColliderOnly => "none",
            },
            "message": self.message(),
        })
    }
}

/// The label of the inspector's fix button.
pub const MAKE_KINEMATIC_LABEL: &str = "Make it Kinematic";

impl EditorCore {
    /// The static-mover problem of `id` in the active world, if any (see the module
    /// docs). Disabled scripts and inactive entities are not reported.
    pub fn static_mover(&self, id: EntityId) -> Option<StaticMover> {
        let world = self.active_world();
        // Every enabled script of the entity's list may move it.
        let scripts: Vec<String> = world
            .get::<Script>(id)
            .map(|s| {
                s.slots()
                    .filter(|s| !s.disabled && !s.path.is_empty())
                    .map(|s| s.path.to_string())
                    .collect()
            })
            .unwrap_or_default();
        if scripts.is_empty() {
            return None;
        }
        let body = match world.get::<RigidBody>(id).map(|b| b.body_type) {
            Some(BodyType::Fixed) => StaticBody::Fixed,
            None if world.has::<Collider>(id) && !body_above(world, id) => StaticBody::ColliderOnly,
            _ => return None,
        };
        // A trigger (sensor) may jump around: it carries nothing, and its
        // overlaps follow it all the same (a spinning coin).
        if !world.is_active(id) || world.get::<Collider>(id).is_some_and(|c| c.is_sensor) {
            return None;
        }
        let script = scripts.into_iter().find(|p| {
            self.assets
                .read_string(p)
                .is_ok_and(|source| moves_self(&source))
        })?;
        Some(StaticMover {
            entity: id,
            script,
            body,
        })
    }

    /// Every static mover of the active world, in ascending id order.
    pub fn static_movers(&self) -> Vec<StaticMover> {
        let world = self.active_world();
        let ids: Vec<EntityId> = world
            .entities()
            .into_iter()
            .filter(|id| world.has::<Script>(*id))
            .collect();
        ids.into_iter()
            .filter_map(|id| self.static_mover(id))
            .collect()
    }

    /// Gives `id` a Kinematic body (changing its body type, or adding one to a bare
    /// collider), keeping its other body settings. One undo step. Returns `false` (and
    /// records nothing) when it already was kinematic.
    ///
    /// # Errors
    /// An unknown entity.
    pub fn make_kinematic(&mut self, id: EntityId) -> EditorResult<bool> {
        let world = self.active_world();
        if !world.contains(id) {
            return Err(invalid(format!("entity {id} does not exist")));
        }
        let current = world.get::<RigidBody>(id).map(|b| *b);
        if current.is_some_and(|b| b.body_type == BodyType::KinematicPosition) {
            return Ok(false);
        }
        self.edit("Make kinematic", move |w, _| {
            let rb = RigidBody {
                body_type: BodyType::KinematicPosition,
                ..current.unwrap_or_default()
            };
            w.insert(id, rb).map_err(|e| invalid(e.to_string()))?;
            Ok(true)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_that_move_their_entity_are_recognised() {
        for moving in [
            "fn on_update(dt: float) { self.position = vec3(0, 1, 0) }",
            "fn on_update(dt: float) { self.position.y += dt }",
            "fn on_update(dt: float) { self.rotation = quat.from_euler(0, dt, 0) }",
            "fn on_update(dt: float) { self.rotate(quat.from_euler(0, dt, 0)) }",
            "fn on_update(dt: float) { self.translate(vec3(dt, 0, 0)) }",
            "fn on_update(dt: float) { self.look_at(vec3(0, 0, 0)) }",
        ] {
            assert!(moves_self(moving), "{moving}");
        }
        for still in [
            "",
            "fn on_update(dt: float) { let p = self.position\n print(f\"{p}\") }",
            "// self.position = vec3(0, 0, 0)\nfn on_start() {}",
            "fn on_start() { print(\"self.rotate(q)\") }",
            "fn on_update(dt: float) { other().position = vec3(0, 0, 0) }\nfn other() -> entity { return world.find(\"A\") }",
            "fn on_update(dt: float) { if self.position == vec3(0, 0, 0) { print(\"home\") } }",
        ] {
            assert!(!moves_self(still), "{still}");
        }
        for t in crate::script_templates::SCRIPT_TEMPLATES {
            if t.name == "Moving platform" || t.name == "Rotator" {
                assert!(moves_self(t.source), "{}", t.name);
                assert_eq!(
                    t.body,
                    Some(BodyType::KinematicPosition),
                    "{} moves its entity, so attaching it makes the body kinematic",
                    t.name
                );
            }
        }
    }

    #[test]
    fn static_movers_are_reported_and_fixed_in_one_undo_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.write_script(
            "scripts/mover.spk",
            "fn on_update(dt: float) { self.position.x += dt }\n",
            true,
        )
        .unwrap();
        core.write_script("scripts/still.spk", "fn on_start() {}\n", true)
            .unwrap();
        let script = |p: &str| Script {
            path: p.into(),
            ..Script::default()
        };
        let (fixed, bare, still, kinematic, child) = core
            .edit("Make", |w, _| {
                let err = |e: ember_runtime::core::WorldError| invalid(e.to_string());
                let fixed = w.spawn_named("Mover");
                w.insert(
                    fixed,
                    RigidBody {
                        body_type: BodyType::Fixed,
                        linear_damping: 0.3,
                        ..RigidBody::default()
                    },
                )
                .map_err(err)?;
                w.insert(fixed, script("scripts/mover.spk")).map_err(err)?;
                let bare = w.spawn_named("Bare");
                w.insert(bare, Collider::default()).map_err(err)?;
                w.insert(bare, script("scripts/mover.spk")).map_err(err)?;
                let still = w.spawn_named("Still");
                w.insert(
                    still,
                    RigidBody {
                        body_type: BodyType::Fixed,
                        ..RigidBody::default()
                    },
                )
                .map_err(err)?;
                w.insert(still, script("scripts/still.spk")).map_err(err)?;
                let kin = w.spawn_named("Lift");
                w.insert(
                    kin,
                    RigidBody {
                        body_type: BodyType::KinematicPosition,
                        ..RigidBody::default()
                    },
                )
                .map_err(err)?;
                w.insert(kin, script("scripts/mover.spk")).map_err(err)?;
                // A collider under a kinematic body belongs to that body.
                let child = w.spawn_named("Part");
                w.insert(child, Collider::default()).map_err(err)?;
                w.insert(child, script("scripts/mover.spk")).map_err(err)?;
                w.set_parent(child, Some(kin)).map_err(err)?;
                Ok((fixed, bare, still, kin, child))
            })
            .unwrap();
        let found: Vec<(EntityId, StaticBody)> = core
            .static_movers()
            .iter()
            .map(|m| (m.entity, m.body))
            .collect();
        assert_eq!(
            found,
            [(fixed, StaticBody::Fixed), (bare, StaticBody::ColliderOnly)]
        );
        assert!(core.static_mover(still).is_none());
        // The script that moves it may be any of its list.
        core.add_script(still, "scripts/mover.spk").unwrap();
        assert_eq!(
            core.static_mover(still).map(|m| m.script),
            Some("scripts/mover.spk".to_string())
        );
        core.undo().unwrap();
        assert!(core.static_mover(kinematic).is_none());
        assert!(core.static_mover(child).is_none());
        let m = core.static_mover(fixed).unwrap();
        assert!(m.message().contains("scripts/mover.spk moves this object"));
        assert!(m.message().contains("Rigid Body is Static"));
        assert_eq!(m.to_json(&core.world)["body"], "fixed");

        // The fix keeps the other body settings and is one undo step.
        assert!(core.make_kinematic(fixed).unwrap());
        let rb = *core.world.get::<RigidBody>(fixed).unwrap();
        assert_eq!(rb.body_type, BodyType::KinematicPosition);
        assert_eq!(rb.linear_damping, 0.3);
        assert!(core.static_mover(fixed).is_none());
        assert!(!core.make_kinematic(fixed).unwrap(), "already kinematic");
        core.undo().unwrap();
        assert_eq!(
            core.world.get::<RigidBody>(fixed).unwrap().body_type,
            BodyType::Fixed
        );
        assert!(core.make_kinematic(bare).unwrap());
        assert!(core.static_mover(bare).is_none());
        assert!(core.make_kinematic(EntityId(999_999)).is_err());

        // A disabled script or an inactive entity is not reported.
        core.edit("Disable", |w, _| {
            let mut s = (*w.get::<Script>(fixed).unwrap()).clone();
            s.disabled = true;
            w.insert(fixed, s).map_err(|e| invalid(e.to_string()))
        })
        .unwrap();
        assert!(core.static_mover(fixed).is_none());
    }
}
