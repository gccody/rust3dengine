//! Material graphs (`.matgraph`) as custom material shaders: every node of the catalog
//! generates WGSL that passes the custom shaders' full validation (naga, the sandbox and
//! the composed mesh module), errors name the node, and a graph renders and hot-reloads on
//! the GPU like a `.wgsl` file (skipped without an adapter; one GPU test in this binary).

use std::path::Path;
use std::time::{Duration, SystemTime};

use ember_runtime::core::assets::{AssetSource, FsAssetSource};
use ember_runtime::core::glam::{Vec2, Vec3, Vec4};
use ember_runtime::core::material_graph::{
    MaterialGraph, MathOp, NodeKind, NoiseKind, TextureKind, catalog, graph_to_ron, node_inputs,
    node_outputs,
};
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::{Material, MeshRenderer, Primitive, World};
use ember_runtime::material_shaders::compile_reference;
use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{CameraDesc, GpuContext};

fn write(dir: &Path, path: &str, text: &str) {
    let full = dir.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(&full, text).unwrap();
}

fn save(dir: &Path, path: &str, graph: &MaterialGraph) {
    write(dir, path, &graph_to_ron(graph).unwrap());
}

fn at() -> Vec2 {
    Vec2::ZERO
}

fn tex_param(g: &mut MaterialGraph, name: &str, kind: TextureKind) -> u32 {
    g.add_node(
        NodeKind::TextureParameter {
            name: name.into(),
            kind,
            default: String::new(),
            group: String::new(),
        },
        at(),
    )
    .unwrap()
}

#[test]
fn every_catalog_node_passes_shader_validation_in_both_stages() {
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    for (i, entry) in catalog().into_iter().enumerate() {
        let mut g = MaterialGraph::default();
        let out = g.output_node().unwrap();
        let id = g.add_node(entry.kind.clone(), at()).unwrap();
        if node_inputs(&entry.kind).iter().any(|p| p.name == "texture") {
            let t = tex_param(&mut g, "detail", TextureKind::Color);
            g.connect(t, "texture", id, "texture").unwrap();
        }
        let first = node_outputs(&entry.kind)[0];
        let (src, pin) =
            if first.ty == Some(ember_runtime::core::material_graph::ValueType::Texture) {
                let s = g.add_node(NodeKind::TextureSample, at()).unwrap();
                g.connect(id, first.name, s, "texture").unwrap();
                (s, "rgb")
            } else {
                (id, first.name)
            };
        // Into a surface pin (widening to vec3 where allowed) ...
        let target = match first.ty {
            Some(ember_runtime::core::material_graph::ValueType::Vec2) => "metallic",
            _ => "emissive",
        };
        g.connect(src, pin, out, target).unwrap();
        let path = format!("graphs/n{i}.matgraph");
        save(dir.path(), &path, &g);
        let r = compile_reference(&assets, &path);
        assert!(r.is_ok(), "{} (surface): {:?}", entry.title, r.err());
        // ... and, for everything that exists per vertex, into the World Position Offset.
        let per_pixel = matches!(
            entry.kind,
            NodeKind::ViewDirection | NodeKind::CameraDistance | NodeKind::Fresnel
        );
        if !per_pixel && target == "emissive" {
            g.disconnect(out, target);
            g.connect(src, pin, out, "world_offset").unwrap();
            save(dir.path(), &path, &g);
            let r = compile_reference(&assets, &path);
            assert!(r.is_ok(), "{} (vertex): {:?}", entry.title, r.err());
        }
    }
}

/// A material an artist would build: scrolling, rotated, triplanar-detailed lava with
/// a voronoi crust, normal-map blending, Fresnel rim and a breathing vertex offset.
fn lava() -> MaterialGraph {
    let mut g = MaterialGraph {
        description: "Lava with a cooling crust".into(),
        bounds: 0.2,
        ..MaterialGraph::default()
    };
    let out = g.output_node().unwrap();
    let add = |g: &mut MaterialGraph, k: NodeKind| g.add_node(k, at()).unwrap();
    let pan = add(&mut g, NodeKind::Panner);
    let rot = add(&mut g, NodeKind::Rotator);
    g.connect(pan, "uv", rot, "uv").unwrap();
    let albedo = tex_param(&mut g, "albedo", TextureKind::Color);
    let sample = add(&mut g, NodeKind::TextureSample);
    g.connect(albedo, "texture", sample, "texture").unwrap();
    g.connect(rot, "uv", sample, "uv").unwrap();
    let detail = tex_param(&mut g, "detail_normal", TextureKind::Normal);
    let tri = add(&mut g, NodeKind::Triplanar);
    g.connect(detail, "texture", tri, "texture").unwrap();
    let base_n = add(
        &mut g,
        NodeKind::MaterialTexture(ember_runtime::core::material_graph::MaterialSlot::Normal),
    );
    let base_s = add(&mut g, NodeKind::TextureSample);
    g.connect(base_n, "texture", base_s, "texture").unwrap();
    let blend = add(&mut g, NodeKind::NormalBlend);
    g.connect(base_s, "rgb", blend, "a").unwrap();
    g.connect(tri, "rgb", blend, "b").unwrap();
    g.connect(blend, "normal", out, "normal").unwrap();
    let vor = add(&mut g, NodeKind::Noise(NoiseKind::Voronoi));
    let crust = add(&mut g, NodeKind::Math(MathOp::Smoothstep));
    g.connect(vor, "distance", crust, "x").unwrap();
    let hot = g
        .add_node(
            NodeKind::ColorParameter {
                name: "heat".into(),
                default: Vec3::new(4.0, 1.0, 0.1),
                group: "Glow".into(),
            },
            at(),
        )
        .unwrap();
    let glow = add(&mut g, NodeKind::Math(MathOp::Multiply));
    g.connect(hot, "rgb", glow, "a").unwrap();
    g.connect(crust, "result", glow, "b").unwrap();
    let fres = add(&mut g, NodeKind::Fresnel);
    let rim = add(&mut g, NodeKind::Math(MathOp::Add));
    g.connect(glow, "result", rim, "a").unwrap();
    g.connect(fres, "value", rim, "b").unwrap();
    g.connect(rim, "result", out, "emissive").unwrap();
    g.connect(sample, "rgb", out, "base_color").unwrap();
    let grad = add(&mut g, NodeKind::Noise(NoiseKind::Gradient));
    let rough = add(&mut g, NodeKind::Math(MathOp::Remap));
    g.connect(grad, "value", rough, "x").unwrap();
    g.connect(rough, "result", out, "roughness").unwrap();
    let t = add(&mut g, NodeKind::Time);
    let sin = add(&mut g, NodeKind::Math(MathOp::Sin));
    g.connect(t, "time", sin, "x").unwrap();
    let n = add(&mut g, NodeKind::WorldNormal);
    let off = add(&mut g, NodeKind::Math(MathOp::Multiply));
    g.connect(n, "normal", off, "a").unwrap();
    g.connect(sin, "result", off, "b").unwrap();
    let small = add(&mut g, NodeKind::Math(MathOp::Multiply));
    g.connect(off, "result", small, "a").unwrap();
    g.node_mut(small)
        .unwrap()
        .values
        .insert("b".into(), Vec4::splat(0.05));
    g.connect(small, "result", out, "world_offset").unwrap();
    // A lacquered crust with a faint velvet sheen: the layered PBR outputs.
    let coat = add(&mut g, NodeKind::Math(MathOp::OneMinus));
    g.connect(crust, "result", coat, "x").unwrap();
    g.connect(coat, "result", out, "clearcoat").unwrap();
    g.connect(grad, "value", out, "clearcoat_roughness")
        .unwrap();
    g.connect(hot, "rgb", out, "sheen").unwrap();
    g
}

#[test]
fn a_full_graph_validates_and_errors_name_the_node() {
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    let g = lava();
    save(dir.path(), "materials/lava.matgraph", &g);
    let compiled = compile_reference(&assets, "materials/lava.matgraph").unwrap();
    let info = compiled.info();
    assert_eq!(info.description, "Lava with a cooling crust");
    assert!(info.hooks.vertex && info.hooks.surface);
    assert_eq!(info.textures.len(), 2);
    assert!(info.param("heat").is_some());
    assert!((info.bounds_padding - 0.2).abs() < 1e-6);

    // A type error is reported with the node, not a generated line.
    let mut broken = g.clone();
    let out = broken.output_node().unwrap();
    let uv = broken.add_node(NodeKind::TexCoord, at()).unwrap();
    broken.connect(uv, "uv", out, "base_color").unwrap();
    save(dir.path(), "materials/broken.matgraph", &broken);
    let err = compile_reference(&assets, "materials/broken.matgraph").unwrap_err();
    assert!(
        err.starts_with("materials/broken.matgraph: Material Output (node"),
        "{err}"
    );
    assert!(err.contains("Base Color"), "{err}");

    // Malformed files are errors too.
    write(dir.path(), "materials/bad.matgraph", "(nodes: [(id: 1)])");
    assert!(compile_reference(&assets, "materials/bad.matgraph").is_err());
    assert!(compile_reference(&assets, "materials/missing.matgraph").is_err());
    assert!(compile_reference(&assets, "../outside.matgraph").is_err());
}

fn gpu() -> Option<GpuContext> {
    match GpuContext::new_headless() {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("skipping GPU test: {e}");
            None
        }
    }
}

fn dark_settings() -> SceneSettings {
    let mut s = SceneSettings::default();
    let env = &mut s.environment;
    env.show_skybox = false;
    env.clear_color = Vec3::ZERO;
    env.ibl_intensity = 0.0;
    env.bloom.enabled = false;
    env.ssao.enabled = false;
    env.fxaa = false;
    env.tonemapping = ember_runtime::core::scene::Tonemapping::None;
    s
}

fn shoot(
    renderer: &mut SceneRenderer,
    ctx: &GpuContext,
    world: &World,
    assets: &dyn AssetSource,
) -> [u8; 4] {
    let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 4.0), Vec3::ZERO, 0.6, 0.1, 50.0);
    let px = renderer
        .render_to_rgba(
            ctx,
            world,
            &dark_settings(),
            assets,
            camera,
            &[],
            &[],
            32,
            32,
        )
        .unwrap();
    let i = (16 * 32 + 16) * 4;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

fn glow_graph(color: Vec3) -> MaterialGraph {
    let mut g = MaterialGraph::default();
    let out = g.output_node().unwrap();
    let c = g
        .add_node(
            NodeKind::ColorParameter {
                name: "glow".into(),
                default: color,
                group: String::new(),
            },
            at(),
        )
        .unwrap();
    g.connect(c, "rgb", out, "emissive").unwrap();
    g
}

#[test]
fn graphs_render_take_instance_values_and_hot_reload_on_the_gpu() {
    let Some(ctx) = gpu() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let assets = FsAssetSource::new(dir.path());
    save(
        dir.path(),
        "materials/glow.matgraph",
        &glow_graph(Vec3::new(1.0, 0.0, 0.0)),
    );
    let material = |params: &[(&str, Vec4)]| Material {
        base_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
        shader: Some("materials/glow.matgraph".into()),
        shader_params: params.iter().map(|(k, v)| ((*k).to_string(), *v)).collect(),
        ..Material::default()
    };
    let world_with = |m: Material| {
        let mut world = World::new();
        let id = world.spawn_named("Cube");
        world
            .insert(id, MeshRenderer::primitive(Primitive::Cube, m))
            .unwrap();
        world.update_global_transforms();
        world
    };
    let mut renderer = SceneRenderer::new(
        &ctx,
        ember_runtime::renderer::wgpu::TextureFormat::Rgba8UnormSrgb,
    )
    .unwrap();
    let p = shoot(&mut renderer, &ctx, &world_with(material(&[])), &assets);
    assert!(
        p[0] > 200 && p[1] < 30 && p[2] < 30,
        "the graph's default glow: {p:?}"
    );
    assert!(renderer.take_errors().is_empty());

    // A material (instance) overrides the graph's parameter.
    let p = shoot(
        &mut renderer,
        &ctx,
        &world_with(material(&[("glow", Vec4::new(0.0, 1.0, 0.0, 0.0))])),
        &assets,
    );
    assert!(p[1] > 200 && p[0] < 30, "overridden glow: {p:?}");

    // Editing the graph file reloads the shader.
    save(
        dir.path(),
        "materials/glow.matgraph",
        &glow_graph(Vec3::new(0.0, 0.0, 1.0)),
    );
    let file = std::fs::File::options()
        .write(true)
        .open(dir.path().join("materials/glow.matgraph"))
        .unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    renderer.reload_changed_assets(&assets);
    let p = shoot(&mut renderer, &ctx, &world_with(material(&[])), &assets);
    assert!(p[2] > 200 && p[0] < 30, "reloaded glow: {p:?}");

    // A graph that stops compiling renders the magenta error material and reports why.
    let mut broken = glow_graph(Vec3::ONE);
    let out = broken.output_node().unwrap();
    let uv = broken.add_node(NodeKind::TexCoord, at()).unwrap();
    broken.connect(uv, "uv", out, "emissive").unwrap();
    save(dir.path(), "materials/glow.matgraph", &broken);
    let file = std::fs::File::options()
        .write(true)
        .open(dir.path().join("materials/glow.matgraph"))
        .unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(10))
        .unwrap();
    renderer.reload_changed_assets(&assets);
    let p = shoot(&mut renderer, &ctx, &world_with(material(&[])), &assets);
    assert!(
        p[0] > 200 && p[1] < 30 && p[2] > 200,
        "error material: {p:?}"
    );
    let errors = renderer.take_errors();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("Material Output") && e.contains("Emissive")),
        "{errors:?}"
    );

    // The lava graph renders without errors (custom textures fall back to white/flat).
    save(dir.path(), "materials/lava.matgraph", &lava());
    let mut m = material(&[]);
    m.shader = Some("materials/lava.matgraph".into());
    let _ = shoot(&mut renderer, &ctx, &world_with(m), &assets);
    let errors = renderer.take_errors();
    assert!(errors.is_empty(), "{errors:?}");
}
