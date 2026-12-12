use std::collections::BTreeSet;

use glam::{Vec2, Vec3, Vec4};

use super::*;

fn at(x: f32) -> Vec2 {
    Vec2::new(x, 0.0)
}

/// Tinted texture into base colour, a roughness parameter, noise into emissive.
fn tinted() -> (MaterialGraph, u32) {
    let mut g = MaterialGraph::default();
    let out = g.output_node().unwrap();
    let tex = g
        .add_node(
            NodeKind::TextureParameter {
                name: "albedo".into(),
                kind: TextureKind::Color,
                default: "textures/rock.png".into(),
                group: "Surface".into(),
            },
            at(0.0),
        )
        .unwrap();
    let sample = g.add_node(NodeKind::TextureSample, at(100.0)).unwrap();
    let tint = g
        .add_node(
            NodeKind::ColorParameter {
                name: "tint".into(),
                default: Vec3::new(1.0, 0.5, 0.25),
                group: String::new(),
            },
            at(100.0),
        )
        .unwrap();
    let mul = g
        .add_node(NodeKind::Math(MathOp::Multiply), at(200.0))
        .unwrap();
    let rough = g
        .add_node(
            NodeKind::ScalarParameter {
                name: "roughness".into(),
                default: 0.7,
                min: 0.0,
                max: 1.0,
                group: String::new(),
            },
            at(200.0),
        )
        .unwrap();
    g.connect(tex, "texture", sample, "texture").unwrap();
    g.connect(sample, "rgb", mul, "a").unwrap();
    g.connect(tint, "rgb", mul, "b").unwrap();
    g.connect(mul, "result", out, "base_color").unwrap();
    g.connect(rough, "value", out, "roughness").unwrap();
    (g, mul)
}

#[test]
fn the_default_graph_compiles_to_a_pass_through_surface() {
    let g = MaterialGraph::default();
    let shader = compile(&g).unwrap();
    assert!(
        shader
            .source
            .contains("fn surface(input: SurfaceInput, s: Surface) -> Surface")
    );
    assert!(shader.source.contains("return out;"));
    assert!(!shader.source.contains("fn vertex"));
    assert!(shader.params.is_empty());
    assert_eq!(shader.line_nodes.len(), shader.source.lines().count());
}

#[test]
fn a_textured_graph_declares_its_parameters_and_maps_lines_to_nodes() {
    let (g, mul) = tinted();
    let shader = compile(&g).unwrap();
    let src = &shader.source;
    assert!(
        src.contains("// @param tint: color = 1.0, 0.5, 0.25 tint"),
        "{src}"
    );
    assert!(
        src.contains("// @param roughness: float = 0.7 [0.0, 1.0] roughness"),
        "{src}"
    );
    assert!(src.contains("// @texture albedo: color albedo"), "{src}");
    assert!(
        src.contains("sample_texture(TEXTURE_ALBEDO, input.uv)"),
        "{src}"
    );
    assert!(src.contains("out.base_color = mg_"), "{src}");
    assert!(
        src.contains("out.roughness = input.params.roughness;"),
        "{src}"
    );
    // The multiply's statement maps back to the multiply node.
    let line = src
        .lines()
        .position(|l| l.contains(&format!("let mg_{mul} =")))
        .unwrap();
    assert_eq!(shader.node_at_line(line as u32 + 1), Some(mul));
    assert_eq!(
        shader.types.get(&(mul, "result".into())),
        Some(&ValueType::Vec3)
    );
    assert_eq!(
        g.default_textures().get("albedo").map(String::as_str),
        Some("textures/rock.png")
    );
    assert_eq!(param_capacity(&shader.params), (4, 16));
}

#[test]
fn compiling_is_deterministic() {
    let (g, _) = tinted();
    let a = compile(&g).unwrap().source;
    let text = graph_to_ron(&g).unwrap();
    let back = parse_graph(&text).unwrap();
    assert_eq!(back, g);
    assert_eq!(compile(&back).unwrap().source, a);
}

#[test]
fn type_errors_land_on_the_node_and_pin() {
    let mut g = MaterialGraph::default();
    let out = g.output_node().unwrap();
    // A vec2 cannot widen to a vec3 base colour.
    let uv = g.add_node(NodeKind::TexCoord, at(0.0)).unwrap();
    g.connect(uv, "uv", out, "base_color").unwrap();
    let errors = compile(&g).unwrap_err();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].node, Some(out));
    assert_eq!(errors[0].pin.as_deref(), Some("Base Color"));
    assert!(errors[0].message.contains("vec2"), "{}", errors[0]);

    // Mismatched vectors in a generic node.
    let add = g.add_node(NodeKind::Math(MathOp::Add), at(100.0)).unwrap();
    let pos = g.add_node(NodeKind::WorldPosition, at(0.0)).unwrap();
    g.connect(uv, "uv", add, "a").unwrap();
    g.connect(pos, "position", add, "b").unwrap();
    g.connect(add, "result", out, "emissive").unwrap();
    g.disconnect(out, "base_color");
    let errors = compile(&g).unwrap_err();
    assert_eq!(errors[0].node, Some(add));
    assert!(errors[0].message.contains("same size"), "{}", errors[0]);
    assert!(
        errors[0].to_string().starts_with("Add (node"),
        "{}",
        errors[0]
    );

    // A float widens to anything; a vec4 narrows.
    let s = g.add_node(NodeKind::Scalar(2.0), at(0.0)).unwrap();
    g.connect(s, "value", add, "a").unwrap();
    let shader = compile(&g).unwrap();
    assert!(
        shader.source.contains("vec3<f32>(2.0f)"),
        "{}",
        shader.source
    );
    let col = g.add_node(NodeKind::VertexColor, at(0.0)).unwrap();
    g.connect(col, "rgba", out, "base_color").unwrap();
    assert!(compile(&g).unwrap().source.contains("(input.color).xyz"));
}

#[test]
fn clearcoat_and_sheen_outputs_drive_the_layered_surface() {
    let mut g = MaterialGraph::default();
    let out = g.output_node().unwrap();
    let s = g.add_node(NodeKind::Scalar(0.8), at(0.0)).unwrap();
    let c = g
        .add_node(NodeKind::Color(Vec3::new(0.2, 0.1, 0.3)), at(0.0))
        .unwrap();
    g.connect(s, "value", out, "clearcoat").unwrap();
    g.connect(s, "value", out, "clearcoat_roughness").unwrap();
    g.connect(c, "rgb", out, "sheen").unwrap();
    let src = compile(&g).unwrap().source;
    assert!(src.contains("out.clearcoat = "), "{src}");
    assert!(src.contains("out.clearcoat_roughness = "), "{src}");
    assert!(src.contains("out.sheen = "), "{src}");
    // A colour into the scalar clearcoat narrows to its first channel, like every output.
    g.connect(c, "rgb", out, "clearcoat").unwrap();
    assert!(compile(&g).is_ok());
}

#[test]
fn required_inputs_and_textures_must_be_connected() {
    let mut g = MaterialGraph::default();
    let out = g.output_node().unwrap();
    let sample = g.add_node(NodeKind::TextureSample, at(0.0)).unwrap();
    g.connect(sample, "rgb", out, "base_color").unwrap();
    let errors = compile(&g).unwrap_err();
    assert_eq!(errors[0].node, Some(sample));
    assert!(errors[0].message.contains("must be connected"));
    // A number is not a texture.
    let s = g.add_node(NodeKind::Scalar(1.0), at(0.0)).unwrap();
    g.connect(s, "value", sample, "texture").unwrap();
    let errors = compile(&g).unwrap_err();
    assert!(
        errors[0].message.contains("expects a texture"),
        "{}",
        errors[0]
    );
}

#[test]
fn per_pixel_values_cannot_move_vertices() {
    let mut g = MaterialGraph::default();
    let out = g.output_node().unwrap();
    let fres = g.add_node(NodeKind::Fresnel, at(0.0)).unwrap();
    g.connect(fres, "value", out, "world_offset").unwrap();
    let errors = compile(&g).unwrap_err();
    assert_eq!(errors[0].node, Some(fres));
    assert!(errors[0].message.contains("World Position Offset"));
    // The same node into a surface pin is fine.
    g.disconnect(out, "world_offset");
    g.connect(fres, "value", out, "metallic").unwrap();
    assert!(compile(&g).is_ok());
    // A sine wave of time moves vertices.
    let t = g.add_node(NodeKind::Time, at(0.0)).unwrap();
    let sin = g.add_node(NodeKind::Math(MathOp::Sin), at(0.0)).unwrap();
    g.connect(t, "time", sin, "x").unwrap();
    g.connect(sin, "result", out, "world_offset").unwrap();
    g.bounds = 1.5;
    let shader = compile(&g).unwrap();
    assert!(shader.moves_vertices);
    assert!(
        shader
            .source
            .contains("fn vertex(input: VertexInput) -> vec3<f32>")
    );
    assert!(shader.source.contains("// @bounds 1.5"));
    assert!(
        shader
            .source
            .contains("return input.position + vec3<f32>(mg_")
    );
}

#[test]
fn opacity_and_mask_are_exclusive_and_the_mask_clips() {
    let mut g = MaterialGraph::default();
    let out = g.output_node().unwrap();
    let n = g
        .add_node(NodeKind::Noise(NoiseKind::Voronoi), at(0.0))
        .unwrap();
    g.connect(n, "distance", out, "opacity_mask").unwrap();
    let shader = compile(&g).unwrap();
    assert!(shader.alpha_clip);
    assert!(shader.source.contains("// @alpha_clip"));
    assert!(shader.source.contains("fn mg_voronoi"));
    assert!(shader.source.contains("fn mg_hash33"));
    g.connect(n, "cell", out, "opacity").unwrap();
    let errors = compile(&g).unwrap_err();
    assert!(errors[0].message.contains("not both"));
}

#[test]
fn parameters_are_checked_and_packed() {
    let mut g = MaterialGraph::default();
    let out = g.output_node().unwrap();
    // Five vec4 parameters need 20 numbers: the fifth does not fit.
    let add_chain = |g: &mut MaterialGraph, ids: &[u32]| {
        let mut acc = ids[0];
        for &id in &ids[1..] {
            let add = g.add_node(NodeKind::Math(MathOp::Add), at(0.0)).unwrap();
            let pin = if acc == ids[0] { "value" } else { "result" };
            g.connect(acc, pin, add, "a").unwrap();
            g.connect(id, "value", add, "b").unwrap();
            acc = add;
        }
        acc
    };
    let mut ids = Vec::new();
    for _ in 0..5 {
        let id = g
            .add_node(
                NodeKind::VectorParameter {
                    name: "v".into(),
                    default: Vec4::ONE,
                    group: String::new(),
                },
                at(0.0),
            )
            .unwrap();
        ids.push(id);
    }
    let last = *ids.last().unwrap();
    let sum = add_chain(&mut g, &ids);
    g.connect(sum, "result", out, "base_color").unwrap();
    let errors = compile(&g).unwrap_err();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].node, Some(last));
    assert!(errors[0].message.contains("16 numbers"), "{}", errors[0]);

    // Bad and clashing names.
    let mut g = MaterialGraph::default();
    let out = g.output_node().unwrap();
    let p = g
        .add_node(
            NodeKind::ScalarParameter {
                name: "x".into(),
                default: 0.0,
                min: 0.0,
                max: 1.0,
                group: String::new(),
            },
            at(0.0),
        )
        .unwrap();
    *g.node_mut(p).unwrap().kind.parameter_name_mut().unwrap() = "2fast".into();
    g.connect(p, "value", out, "metallic").unwrap();
    assert!(
        compile(&g).unwrap_err()[0]
            .message
            .contains("not a valid parameter name")
    );
    *g.node_mut(p).unwrap().kind.parameter_name_mut().unwrap() = "loop".into();
    assert!(compile(&g).unwrap_err()[0].message.contains("reserved"));
    *g.node_mut(p).unwrap().kind.parameter_name_mut().unwrap() = "tint".into();
    let c = g
        .add_node(
            NodeKind::ColorParameter {
                name: "x".into(),
                default: Vec3::ONE,
                group: String::new(),
            },
            at(0.0),
        )
        .unwrap();
    *g.node_mut(c).unwrap().kind.parameter_name_mut().unwrap() = "tint".into();
    g.connect(c, "rgb", out, "base_color").unwrap();
    let errors = compile(&g).unwrap_err();
    assert!(
        errors[0].message.contains("different type"),
        "{}",
        errors[0]
    );
}

#[test]
fn edits_refuse_loops_unknown_pins_and_a_second_output() {
    let mut g = MaterialGraph::default();
    let a = g.add_node(NodeKind::Math(MathOp::Add), at(0.0)).unwrap();
    let b = g.add_node(NodeKind::Math(MathOp::Sin), at(0.0)).unwrap();
    g.connect(a, "result", b, "x").unwrap();
    assert!(g.connect(b, "result", a, "a").is_err());
    assert!(g.connect(a, "result", a, "b").is_err());
    assert!(g.connect(a, "nope", b, "x").is_err());
    assert!(g.connect(a, "result", b, "nope").is_err());
    assert!(g.add_node(NodeKind::Output, at(0.0)).is_err());
    // Connecting into a linked input replaces its link.
    let c = g.add_node(NodeKind::Time, at(0.0)).unwrap();
    g.connect(c, "time", b, "x").unwrap();
    assert_eq!(g.links.iter().filter(|l| l.to == b).count(), 1);
    // The output cannot be deleted; deleting a node drops its links.
    let out = g.output_node().unwrap();
    let removed = g.remove_nodes(&BTreeSet::from([out, c]));
    assert_eq!(removed, 1);
    assert!(g.output_node().is_some());
    assert!(g.links.iter().all(|l| l.from != c));
}

#[test]
fn copy_and_paste_remap_ids_links_and_parameter_names() {
    let (mut g, mul) = tinted();
    let tint = g
        .nodes
        .iter()
        .find(|n| n.kind.parameter_name() == Some("tint"))
        .unwrap()
        .id;
    let fragment = g.fragment(&BTreeSet::from([mul, tint, g.output_node().unwrap()]));
    assert_eq!(fragment.nodes.len(), 2);
    assert_eq!(fragment.links.len(), 1);
    let text = graph_to_ron(&fragment).unwrap();
    let pasted = g
        .paste(&parse_graph(&text).unwrap(), Vec2::new(40.0, 40.0))
        .unwrap();
    assert_eq!(pasted.len(), 2);
    let names: Vec<&str> = g
        .nodes
        .iter()
        .filter_map(|n| n.kind.parameter_name())
        .collect();
    assert!(names.contains(&"tint_2"), "{names:?}");
    assert!(
        g.links
            .iter()
            .any(|l| l.from == pasted[0] || l.from == pasted[1])
    );
    assert!(compile(&g).is_ok());
}

#[test]
fn files_are_checked() {
    assert!(graph_path("materials/rock.matgraph").is_ok());
    assert!(graph_path("../rock.matgraph").is_err());
    assert!(graph_path("materials/rock.ron").is_err());
    assert!(graph_path(".matgraph").is_err());
    assert!(parse_graph("(nodes: [], unknown: 1)").is_err());
    let dup =
        "(nodes: [(id: 1, pos: (0.0, 0.0), kind: Output), (id: 1, pos: (0.0, 0.0), kind: Time)])";
    assert!(matches!(
        parse_graph(dup),
        Err(MaterialGraphError::Invalid(_))
    ));
    let nan = "(nodes: [(id: 1, pos: (0.0, 0.0), kind: Scalar(1e39))])";
    assert!(parse_graph(nan).is_err());
    let big = "x".repeat(MAX_GRAPH_BYTES + 1);
    assert!(matches!(
        parse_graph(&big),
        Err(MaterialGraphError::TooLarge(_))
    ));
    // No Material Output: one graph-level error.
    let g = parse_graph("(nodes: [])").unwrap();
    let e = compile(&g).unwrap_err();
    assert!(e[0].node.is_none() && e[0].message.contains("Material Output"));
}

#[test]
fn every_catalog_node_compiles_with_its_defaults() {
    // Each node with default inputs (textures fed from a parameter) into a matching output:
    // nothing in the catalog generates code the compiler itself rejects.
    for entry in catalog() {
        let mut g = MaterialGraph::default();
        let out = g.output_node().unwrap();
        let id = g.add_node(entry.kind.clone(), at(0.0)).unwrap();
        let ins = node_inputs(&entry.kind);
        if ins.iter().any(|p| p.name == "texture") {
            let t = g
                .add_node(
                    NodeKind::TextureParameter {
                        name: "t".into(),
                        kind: TextureKind::Normal,
                        default: String::new(),
                        group: String::new(),
                    },
                    at(0.0),
                )
                .unwrap();
            g.connect(t, "texture", id, "texture").unwrap();
        }
        // Layer inputs get a layer.
        for p in ins
            .iter()
            .filter(|p| p.class == PinClass::Fixed(ValueType::Attributes))
        {
            let m = g.add_node(NodeKind::MakeAttributes, at(0.0)).unwrap();
            g.connect(m, "attributes", id, p.name).unwrap();
        }
        let outs = node_outputs(&entry.kind);
        // A Function Output has no pins outside its function (see functions_tests).
        let Some(first) = outs.first() else {
            continue;
        };
        let first = first.name;
        if outs[0].ty == Some(ValueType::Attributes) {
            g.connect(id, first, out, "attributes").unwrap();
        } else if outs[0].ty == Some(ValueType::Texture) {
            let s = g.add_node(NodeKind::TextureSample, at(0.0)).unwrap();
            g.connect(id, first, s, "texture").unwrap();
            g.connect(s, "rgb", out, "base_color").unwrap();
        } else if outs[0].ty == Some(ValueType::Vec2) {
            g.connect(id, first, out, "metallic").unwrap();
        } else {
            g.connect(id, first, out, "emissive").unwrap();
        }
        let r = compile(&g);
        assert!(r.is_ok(), "{}: {:?}", entry.title, r.err());
    }
}
