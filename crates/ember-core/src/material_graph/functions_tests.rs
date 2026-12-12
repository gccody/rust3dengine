use std::collections::BTreeMap;

use glam::{Vec2, Vec3, Vec4};

use super::*;
use crate::material_graph::{MathOp, graph_to_ron, parse_graph};

fn link(from: u32, output: &str, to: u32, input: &str) -> GraphLink {
    GraphLink {
        from,
        output: output.into(),
        to,
        input: input.into(),
    }
}

/// `out = in * 2` (in: vec3, default 0.25).
fn doubler() -> MaterialGraph {
    let mut f = MaterialGraph {
        nodes: Vec::new(),
        ..MaterialGraph::default()
    };
    f.nodes.push(GraphNode::new(
        1,
        NodeKind::FunctionInput {
            name: "Color".into(),
            ty: ValueType::Vec3,
            default: FunctionDefault::Value(Vec4::splat(0.25)),
        },
        Vec2::ZERO,
    ));
    let mut mul = GraphNode::new(2, NodeKind::Math(MathOp::Multiply), Vec2::ZERO);
    mul.values.insert("b".into(), Vec4::splat(2.0));
    f.nodes.push(mul);
    f.nodes.push(GraphNode::new(
        3,
        NodeKind::FunctionOutput {
            name: "Doubled".into(),
            ty: ValueType::Vec3,
        },
        Vec2::ZERO,
    ));
    f.links.push(link(1, "value", 2, "a"));
    f.links.push(link(2, "result", 3, "value"));
    f
}

fn loader(
    files: BTreeMap<&'static str, MaterialGraph>,
) -> impl FnMut(&str) -> Result<MaterialGraph, String> {
    move |p: &str| {
        files
            .get(p)
            .cloned()
            .ok_or_else(|| format!("{p} does not exist"))
    }
}

/// A graph calling `path` (signature from `f`) into the base colour.
fn caller(path: &str, f: &MaterialGraph) -> MaterialGraph {
    let mut g = MaterialGraph::default();
    let sig = signature(f).unwrap();
    g.nodes.push(GraphNode::new(
        2,
        NodeKind::Function(FunctionCall::new(path, &sig)),
        Vec2::ZERO,
    ));
    g.links.push(link(2, "out1", 1, "base_color"));
    g
}

#[test]
fn a_call_is_inlined_and_converts_like_its_pin() {
    let f = doubler();
    let sig = signature(&f).unwrap();
    assert_eq!(sig.inputs.len(), 1);
    assert_eq!(sig.outputs[0].name, "Doubled");
    let mut g = caller("fx/doubler.matfunc", &f);
    // A float feeds the vec3 input: it widens, as on the call's pin.
    g.nodes
        .push(GraphNode::new(3, NodeKind::Scalar(0.1), Vec2::ZERO));
    g.links.push(link(3, "value", 2, "in1"));
    let mut load = loader(BTreeMap::from([("fx/doubler.matfunc", f.clone())]));
    let shader = compile_with_functions(&g, &mut load).unwrap();
    assert_eq!(shader.functions, vec!["fx/doubler.matfunc".to_string()]);
    assert!(
        shader.source.contains("vec3<f32>(0.1f)"),
        "{}",
        shader.source
    );
    assert!(
        shader.source.contains("out.base_color = "),
        "{}",
        shader.source
    );
    // Inlined lines belong to the call node.
    let body: Vec<u32> = shader.line_nodes.iter().flatten().copied().collect();
    assert!(body.contains(&2), "{body:?}");
    assert!(body.iter().all(|n| [1, 2, 3].contains(n)), "{body:?}");

    // Without a connection the call's own constant wins over the function's preview.
    let mut g = caller("fx/doubler.matfunc", &f);
    g.nodes[1]
        .values
        .insert("in1".into(), Vec4::new(0.3, 0.2, 0.1, 0.0));
    let shader = compile_with_functions(&g, &mut load).unwrap();
    assert!(
        shader.source.contains("vec3<f32>(0.3f, 0.2f, 0.1f)"),
        "{}",
        shader.source
    );
    // Plain compile refuses a call (it cannot read files).
    assert!(compile(&g).is_err());
}

#[test]
fn two_calls_get_their_own_nodes() {
    let f = doubler();
    let mut g = caller("a.matfunc", &f);
    let sig = signature(&f).unwrap();
    g.nodes.push(GraphNode::new(
        5,
        NodeKind::Function(FunctionCall::new("a.matfunc", &sig)),
        Vec2::ZERO,
    ));
    g.links.push(link(5, "out1", 1, "emissive"));
    let mut load = loader(BTreeMap::from([("a.matfunc", f)]));
    let e = expand_functions(&g, &mut load).unwrap();
    assert!(
        !e.graph
            .nodes
            .iter()
            .any(|n| matches!(n.kind, NodeKind::Function(_)))
    );
    assert_eq!(e.graph.nodes.len(), 1 + 3 + 3);
    assert_eq!(e.origin.values().filter(|c| **c == 2).count(), 3);
    assert_eq!(e.origin.values().filter(|c| **c == 5).count(), 3);
    let shader = compile(&e.graph).unwrap();
    assert!(shader.source.contains("out.emissive = "));
}

#[test]
fn problems_inside_a_function_land_on_the_call() {
    // A function whose output takes a texture parameter's texture: a type error inside.
    let mut f = doubler();
    f.nodes.push(GraphNode::new(
        4,
        NodeKind::TextureParameter {
            name: "tex".into(),
            kind: crate::material_graph::TextureKind::Color,
            default: String::new(),
            group: String::new(),
        },
        Vec2::ZERO,
    ));
    f.links.retain(|l| l.to != 2 || l.input != "b");
    f.links.push(link(4, "texture", 2, "b"));
    let g = caller("bad.matfunc", &f);
    let mut load = loader(BTreeMap::from([("bad.matfunc", f)]));
    let errs = compile_with_functions(&g, &mut load).unwrap_err();
    assert!(errs.iter().all(|d| d.node == Some(2)), "{errs:?}");
    assert!(errs[0].message.contains("inside"), "{errs:?}");

    // Missing files, self calls and bad interfaces are errors on the call.
    let g = caller("missing.matfunc", &doubler());
    let errs = compile_with_functions(&g, &mut loader(BTreeMap::new())).unwrap_err();
    assert_eq!(errs[0].node, Some(2));
    assert!(errs[0].message.contains("does not exist"), "{errs:?}");

    let mut selfish = doubler();
    let sig = signature(&selfish).unwrap();
    selfish.nodes.push(GraphNode::new(
        9,
        NodeKind::Function(FunctionCall::new("loop.matfunc", &sig)),
        Vec2::ZERO,
    ));
    let g = caller("loop.matfunc", &doubler());
    let errs = compile_with_functions(&g, &mut loader(BTreeMap::from([("loop.matfunc", selfish)])))
        .unwrap_err();
    assert!(errs[0].message.contains("calls itself"), "{errs:?}");

    let mut no_output = doubler();
    no_output
        .nodes
        .retain(|n| !matches!(n.kind, NodeKind::FunctionOutput { .. }));
    assert!(signature(&no_output).is_err());
    let mut twice = doubler();
    twice.nodes.push(GraphNode::new(
        7,
        NodeKind::FunctionInput {
            name: "Color".into(),
            ty: ValueType::Float,
            default: FunctionDefault::Uv,
        },
        Vec2::ZERO,
    ));
    assert!(signature(&twice).unwrap_err().contains("both named"));
    assert!(signature(&MaterialGraph::default()).is_err());
}

#[test]
fn deep_chains_are_refused() {
    // f0 calls f1 calls ... f9.
    let leaf = doubler();
    let sig = signature(&leaf).unwrap();
    let mut files = BTreeMap::new();
    let names: Vec<&'static str> = (0..10)
        .map(|i| &*Box::leak(format!("f{i}.matfunc").into_boxed_str()))
        .collect();
    for (i, name) in names.iter().enumerate() {
        let mut f = doubler();
        if i + 1 < names.len() {
            f.nodes.push(GraphNode::new(
                8,
                NodeKind::Function(FunctionCall::new(names[i + 1], &sig)),
                Vec2::ZERO,
            ));
            f.links.retain(|l| l.to != 2 || l.input != "a");
            f.links.push(link(8, "out1", 2, "a"));
        }
        files.insert(*name, f);
    }
    let g = caller(names[0], &leaf);
    let errs = compile_with_functions(&g, &mut loader(files.clone())).unwrap_err();
    assert!(errs[0].message.contains("deep"), "{errs:?}");
    // A short chain is fine.
    let g = caller(names[7], &leaf);
    let shader = compile_with_functions(&g, &mut loader(files)).unwrap();
    assert_eq!(shader.functions.len(), 3);
}

#[test]
fn refreshing_follows_a_changed_interface() {
    let f = doubler();
    let mut g = caller("d.matfunc", &f);
    g.nodes
        .push(GraphNode::new(3, NodeKind::TexCoord, Vec2::ZERO));
    g.links.push(link(3, "uv", 2, "in1"));
    g.nodes[1].values.insert("in1".into(), Vec4::ONE);
    // Unchanged: nothing to do.
    assert!(!refresh_calls(
        &mut g,
        &mut loader(BTreeMap::from([("d.matfunc", f.clone())]))
    ));
    // The function loses its input: the stale link and value go.
    let mut changed = f.clone();
    changed
        .nodes
        .retain(|n| !matches!(n.kind, NodeKind::FunctionInput { .. }));
    changed.links.retain(|l| l.from != 1);
    assert!(refresh_calls(
        &mut g,
        &mut loader(BTreeMap::from([("d.matfunc", changed)]))
    ));
    let NodeKind::Function(call) = &g.nodes[1].kind else {
        panic!("still a call");
    };
    assert!(call.inputs.is_empty());
    assert!(g.nodes[1].values.is_empty());
    assert!(!g.links.iter().any(|l| l.to == 2));
    assert!(
        g.links.iter().any(|l| l.from == 2),
        "the output stays wired"
    );
    assert_eq!(call.name(), "d");
    assert_eq!(call.pin_label("out1"), Some("Doubled"));
    assert_eq!(call.pin_label("in1"), None);
}

/// A layer function: a colour and roughness into Make Attributes.
fn layer(color: Vec3, rough: f32) -> MaterialGraph {
    let mut f = new_function(true);
    for n in &mut f.nodes {
        if let NodeKind::FunctionInput { name, default, .. } = &mut n.kind {
            *default = if name == "Tint" {
                FunctionDefault::Value(color.extend(0.0))
            } else {
                FunctionDefault::Value(Vec4::splat(rough))
            };
        }
    }
    f
}

#[test]
fn layers_blend_into_the_material_attributes() {
    let rock = layer(Vec3::new(0.4, 0.4, 0.4), 0.9);
    let moss = layer(Vec3::new(0.1, 0.5, 0.1), 0.7);
    let rsig = signature(&rock).unwrap();
    assert_eq!(rsig.outputs[0].ty, ValueType::Attributes);
    let mut g = MaterialGraph::default();
    g.nodes.push(GraphNode::new(
        2,
        NodeKind::Function(FunctionCall::new("rock.matfunc", &rsig)),
        Vec2::ZERO,
    ));
    g.nodes.push(GraphNode::new(
        3,
        NodeKind::Function(FunctionCall::new("moss.matfunc", &rsig)),
        Vec2::ZERO,
    ));
    g.nodes
        .push(GraphNode::new(4, NodeKind::BlendAttributes, Vec2::ZERO));
    g.nodes
        .push(GraphNode::new(5, NodeKind::WorldNormal, Vec2::ZERO));
    g.nodes.push(GraphNode::new(6, NodeKind::Split, Vec2::ZERO));
    g.links.push(link(2, "out1", 4, "base"));
    g.links.push(link(3, "out1", 4, "layer"));
    g.links.push(link(5, "normal", 6, "in"));
    g.links.push(link(6, "y", 4, "alpha"));
    g.links.push(link(4, "attributes", 1, "attributes"));
    // A separately connected pin wins over the attributes.
    g.nodes
        .push(GraphNode::new(7, NodeKind::Scalar(1.0), Vec2::ZERO));
    g.links.push(link(7, "value", 1, "metallic"));
    let mut load = loader(BTreeMap::from([
        ("rock.matfunc", rock.clone()),
        ("moss.matfunc", moss),
    ]));
    let shader = compile_with_functions(&g, &mut load).unwrap();
    let src = &shader.source;
    assert!(src.contains("_t = saturate("), "{src}");
    assert!(src.contains("mix(mg_"), "{src}");
    assert!(src.contains("out.base_color = mg_4_base_color;"), "{src}");
    assert!(src.contains("out.roughness = mg_4_roughness;"), "{src}");
    assert!(src.contains("out.metallic = 1.0f;"), "{src}");
    assert!(!src.contains("out.metallic = mg_4"), "{src}");
    assert!(
        src.contains("tangent_to_world(input, normalize(mg_4_normal"),
        "{src}"
    );

    // Break Attributes reads a layer apart; attributes do not go into math.
    let mut g = MaterialGraph::default();
    g.nodes
        .push(GraphNode::new(2, NodeKind::MakeAttributes, Vec2::ZERO));
    g.nodes
        .push(GraphNode::new(3, NodeKind::BreakAttributes, Vec2::ZERO));
    g.links.push(link(2, "attributes", 3, "attributes"));
    g.links.push(link(3, "base_color", 1, "emissive"));
    let shader = compile(&g).unwrap();
    assert!(
        shader.source.contains("out.emissive = mg_2_base_color;"),
        "{}",
        shader.source
    );
    let mut bad = g.clone();
    bad.nodes
        .push(GraphNode::new(4, NodeKind::Math(MathOp::Add), Vec2::ZERO));
    bad.links.push(link(2, "attributes", 4, "a"));
    bad.links.push(link(4, "result", 1, "roughness"));
    let errs = compile(&bad).unwrap_err();
    assert!(
        errs.iter()
            .any(|d| d.node == Some(4) && d.message.contains("attributes")),
        "{errs:?}"
    );
    let mut wrong = MaterialGraph::default();
    wrong
        .nodes
        .push(GraphNode::new(2, NodeKind::Color(Vec3::ONE), Vec2::ZERO));
    wrong.links.push(link(2, "rgb", 1, "attributes"));
    assert!(compile(&wrong).is_err());
}

#[test]
fn function_previews_compile_and_files_round_trip() {
    for f in [new_function(false), new_function(true), doubler()] {
        let preview = function_preview(&f);
        compile(&preview).unwrap();
        let text = graph_to_ron(&f).unwrap();
        assert_eq!(parse_graph(&text).unwrap(), f);
    }
    let g = caller("fx/doubler.matfunc", &doubler());
    let text = graph_to_ron(&g).unwrap();
    assert!(text.contains("Function("), "{text}");
    assert_eq!(parse_graph(&text).unwrap(), g);
    assert!(is_function_path("a/B.MatFunc"));
    assert_eq!(function_path("a/b.matfunc").unwrap(), "a/b.matfunc");
    assert!(function_path("a/b.matgraph").is_err());
    assert!(function_path("../b.matfunc").is_err());
}
