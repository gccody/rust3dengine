//! glTF models carrying their own collision (`OMI_physics_body` and
//! `OMI_physics_shape`, as Godot exports them): placing the model creates the
//! bodies, colliders and triggers, and the physics loads trimesh and convex
//! shapes from collision meshes that no node draws. The model is
//! `ember_renderer::samples::physics_yard_glb`.

use std::sync::Arc;

use ember_runtime::audio::Audio;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec3;
use ember_runtime::core::pak::{PakAssetSource, PakWriter};
use ember_runtime::core::project::SimulationSettings;
use ember_runtime::core::scene::{SceneFile, SceneSettings};
use ember_runtime::core::{
    BodyType, Collider, ColliderShape, EntityId, MeshCollider, MeshColliderShape, RigidBody, World,
};
use ember_runtime::render::{instantiate_model, load_model_nodes};
use ember_runtime::renderer::samples;
use ember_runtime::{LogLevel, Simulation};

const MODEL: &str = "models/yard.glb";

fn assets() -> Arc<dyn AssetSource> {
    let mut w = PakWriter::new();
    w.add(MODEL, samples::physics_yard_glb().unwrap()).unwrap();
    Arc::new(PakAssetSource::from_bytes(w.to_bytes()).unwrap())
}

fn find(w: &World, name: &str) -> EntityId {
    w.entities()
        .into_iter()
        .find(|&e| w.name(e) == name)
        .unwrap_or_else(|| panic!("no entity {name}"))
}

fn placed() -> World {
    let assets = assets();
    let layout = load_model_nodes(assets.as_ref(), MODEL).unwrap();
    let mut w = World::new();
    instantiate_model(&mut w, &layout, MODEL, "Yard");
    w
}

#[test]
fn placing_a_model_creates_its_bodies_colliders_and_triggers() {
    let w = placed();
    let body = |name: &str| w.get::<RigidBody>(find(&w, name)).map(|b| *b);
    assert_eq!(body("Terrain").unwrap().body_type, BodyType::Fixed);
    let crate_ = body("Crate").unwrap();
    assert_eq!((crate_.body_type, crate_.mass), (BodyType::Dynamic, 2.0));
    assert!(body("GroundVisual").is_none() && body("Zone").is_none());

    let mesh = |name: &str| {
        w.get::<MeshCollider>(find(&w, name))
            .map(|m| m.shape.clone())
    };
    assert_eq!(
        mesh("GroundCollider"),
        Some(MeshColliderShape::GltfMesh {
            path: MODEL.into(),
            mesh: 1,
            convex: false
        })
    );
    assert_eq!(
        mesh("CrateCollider"),
        Some(MeshColliderShape::GltfMesh {
            path: MODEL.into(),
            mesh: 2,
            convex: true
        })
    );
    assert!(
        mesh("GroundVisual").is_none(),
        "drawn nodes get no collider"
    );
    let zone = *w.get::<Collider>(find(&w, "Zone")).unwrap();
    assert!(zone.is_sensor);
    assert_eq!(
        zone.shape,
        ColliderShape::Box {
            half_extents: Vec3::ONE
        }
    );
}

#[test]
fn the_collision_meshes_collide_in_play() {
    let w = placed();
    let scene = SceneFile::from_world(&w, "Yard", SceneSettings::default());
    let mut sim = Simulation::new(
        &scene,
        assets(),
        Audio::silent(),
        &SimulationSettings::default(),
    )
    .unwrap();
    sim.start();
    sim.step_frames(180, 1.0 / 60.0);
    let errors: Vec<String> = sim
        .state
        .log
        .entries()
        .filter(|e| matches!(e.level, LogLevel::Warn | LogLevel::Error))
        .map(|e| format!("[{}] {}", e.source, e.message))
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");
    // The crate sits on the collision mesh at x = 12, outside the 10 m visual
    // ground: only the separate collision mesh holds it up.
    let w = &sim.state.world;
    let at = w.global_transform(find(w, "Crate")).translation();
    assert!((at.y - 0.5).abs() < 0.03, "crate rests at {at}");
    assert!((at.x - 12.0).abs() < 0.05, "{at}");
}
