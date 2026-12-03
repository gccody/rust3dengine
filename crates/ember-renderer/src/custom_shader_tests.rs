//! Validation of custom shaders: presets compile, malformed and hostile code is refused
//! with the user's line, parameters pack as declared.

use super::*;

const SURFACE_OK: &str = "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.base_color = vec3<f32>(1.0, 0.0, 0.0);\n    return o;\n}\n";

fn err(source: &str) -> CustomShaderError {
    match compile(source) {
        Ok(_) => panic!("accepted:\n{source}"),
        Err(e) => e,
    }
}

fn forbidden(source: &str, needle: &str) -> CustomShaderError {
    let e = err(source);
    assert!(
        matches!(e, CustomShaderError::Forbidden(_)),
        "expected Forbidden, got {e:?}"
    );
    assert!(e.to_string().contains(needle), "{e}");
    e
}

#[test]
fn the_builtin_mesh_module_is_valid() {
    let source = builtin_mesh_source();
    let module = naga::front::wgsl::parse_str(&source)
        .unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
    validator()
        .validate(&module)
        .unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
    for entry in [
        "vs_main",
        "fs_main",
        "fs_blend",
        "vs_shadow_deformed",
        "fs_prepass_mask",
    ] {
        assert!(
            module.entry_points.iter().any(|e| e.name == entry),
            "{entry}"
        );
    }
}

#[test]
fn every_preset_compiles_with_its_declared_parameters() {
    for p in PRESETS {
        let c = compile(p.source).unwrap_or_else(|e| panic!("{}: {e}", p.id));
        let info = c.info();
        assert!(!info.description.is_empty(), "{}", p.id);
        assert!(!info.params.is_empty(), "{}", p.id);
        assert!(preset(p.id).is_some());
    }
    let dissolve = compile(preset("dissolve").unwrap().source).unwrap();
    let info = dissolve.info();
    assert!(info.alpha_clip);
    assert!(info.hooks.surface && !info.hooks.vertex && !info.hooks.light);
    let amount = info.param("amount").unwrap();
    assert_eq!(amount.kind, ParamKind::Float);
    assert_eq!(amount.range, Some((0.0, 1.0)));
    assert_eq!(amount.label, "Amount");
    let edge = info.param("edge_color").unwrap();
    assert_eq!(edge.kind, ParamKind::Color);
    assert_eq!(&edge.default[..3], &[1.0, 0.45, 0.1]);
    let wind = compile(preset("wind").unwrap().source).unwrap();
    assert!(wind.info().hooks.vertex);
    assert_eq!(wind.info().bounds_padding, 3.0);
    let ramp = compile(preset("ramp").unwrap().source).unwrap();
    assert!(ramp.info().hooks.light && ramp.info().hooks.surface);
}

#[test]
fn parameters_pack_without_crossing_rows() {
    let src = "// @param a: float = 2\n// @param b: vec3 = 1, 2, 3\n// @param c: vec2 = 4, 5\n// @param d: color4\n// @param e: float = -1\n".to_string()
        + SURFACE_OK;
    let c = compile(&src).unwrap();
    let info = c.info();
    let offsets: Vec<usize> = info.params.iter().map(|p| p.offset).collect();
    // a at 0, b fills the rest of row 0, c starts row 1, d (4 wide) row 2, e after c.
    assert_eq!(offsets, vec![0, 1, 4, 8, 6]);
    let packed = info.pack(|_| None);
    assert_eq!(packed[0], Vec4::new(2.0, 1.0, 2.0, 3.0));
    assert_eq!(packed[1], Vec4::new(4.0, 5.0, -1.0, 0.0));
    assert_eq!(packed[2], Vec4::ONE);
    // Given values win; non-finite ones fall back; huge ones are clamped.
    let packed = info.pack(|p| match p.name.as_str() {
        "a" => Some(Vec4::splat(7.0)),
        "b" => Some(Vec4::new(f32::NAN, 0.0, 0.0, 0.0)),
        "e" => Some(Vec4::splat(1e30)),
        _ => None,
    });
    assert_eq!(packed[0], Vec4::new(7.0, 1.0, 2.0, 3.0));
    assert_eq!(packed[1].z, PARAM_LIMIT);
    let shading = CustomShading {
        shader: CustomShaderHandle {
            index: 0,
            generation: 0,
        },
        params: [Vec4::new(f32::NAN, f32::INFINITY, -1e30, 1.0); 4],
    };
    assert_eq!(shading.packed_params()[0], [0.0, 0.0, -PARAM_LIMIT, 1.0]);
}

#[test]
fn header_mistakes_are_reported_on_their_line() {
    let cases = [
        ("// @param a float\n", "expected `@param name: type`"),
        ("// @param a: number\n", "unknown parameter type"),
        ("// @param a: vec3 = 1, 2\n", "needs 3 value"),
        ("// @param a: float [1, 0]\n", "minimum must be below"),
        ("// @param a: float [0]\n", "two numbers"),
        ("// @param 9a: float\n", "not a valid parameter name"),
        ("// @param loop: float\n", "reserved word"),
        ("// @param a: float\n// @param a: float\n", "declared twice"),
        ("// @bounds -1\n", "@bounds"),
        ("// @bounds 1e9\n", "@bounds"),
        ("// @alpha_clip yes\n", "takes no value"),
        ("// @todo later\n", "unknown directive"),
        ("// @param a: float = nan\n", "needs 1 value"),
        ("enable f16;\n", "directives are not allowed"),
    ];
    for (header, needle) in cases {
        let e = err(&(header.to_string() + SURFACE_OK));
        assert!(matches!(e, CustomShaderError::Header(_)), "{header}: {e:?}");
        assert!(e.to_string().contains(needle), "{header}: {e}");
        assert_eq!(e.line(), Some(header.lines().count() as u32), "{header}");
    }
    let too_many = (0..5)
        .map(|i| format!("// @param p{i}: vec4\n"))
        .collect::<String>()
        + SURFACE_OK;
    assert!(err(&too_many).to_string().contains("more than 16 numbers"));
    // Comments that are not directives are fine.
    assert!(compile(&("// a note: @ is fine in prose\n".to_string() + SURFACE_OK)).is_ok());
}

#[test]
fn syntax_and_type_errors_point_at_the_users_line() {
    let e = err(
        "// red\nfn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s\n    return o;\n}\n",
    );
    assert!(matches!(e, CustomShaderError::Syntax(_)), "{e:?}");
    assert!(matches!(e.line(), Some(3 | 4)), "{e}");
    let e = err(
        "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.alpha = vec3<f32>(1.0);\n    return o;\n}\n",
    );
    assert_eq!(e.line(), Some(3), "{e}");
    // A misspelt parameter is an unknown member.
    let e = err(
        "// @param amount: float\nfn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.alpha = input.params.amont;\n    return o;\n}\n",
    );
    assert_eq!(e.line(), Some(4), "{e}");
}

#[test]
fn engine_internals_are_out_of_reach() {
    // Engine globals, bindings and functions are unknown identifiers in the sandbox.
    for body in [
        "o.base_color = lights.sun_color.rgb;",
        "o.base_color = draws[0].base_color.rgb;",
        "o.base_color = textureSample(t_base_color, s_material, input.uv).rgb;",
        "o.base_color = vec3<f32>(view.time.x);",
        "o.alpha = sun_shadow(input.position, input.normal, 1.0, 1.0);",
    ] {
        let src = format!(
            "fn surface(input: SurfaceInput, s: Surface) -> Surface {{\n    var o = s;\n    {body}\n    return o;\n}}\n"
        );
        let e = err(&src);
        assert_eq!(e.line(), Some(3), "{body}: {e}");
    }
}

#[test]
fn hostile_declarations_are_forbidden() {
    forbidden(
        &format!("var<private> counter: f32;\n{SURFACE_OK}"),
        "module-scope variables",
    );
    forbidden(
        &format!("@group(0) @binding(0) var<uniform> secret: vec4<f32>;\n{SURFACE_OK}"),
        "module-scope variables",
    );
    forbidden(
        &format!("@group(9) @binding(0) var<storage, read_write> out: array<f32>;\n{SURFACE_OK}"),
        "module-scope variables",
    );
    forbidden(
        &format!("override knob: f32 = 1.0;\n{SURFACE_OK}"),
        "override",
    );
    forbidden(
        &format!(
            "@fragment\nfn main() -> @location(0) vec4<f32> {{\n    return vec4<f32>(1.0);\n}}\n{SURFACE_OK}"
        ),
        "entry points",
    );
    forbidden(
        &format!("@compute @workgroup_size(1)\nfn main() {{\n}}\n{SURFACE_OK}"),
        "entry points",
    );
    // Reusing an engine name.
    let e = forbidden(
        &format!("fn brdf(x: f32) -> f32 {{\n    return x;\n}}\n{SURFACE_OK}"),
        "`brdf`",
    );
    assert_eq!(e.line(), Some(1));
    forbidden(
        &format!("struct Probe {{\n    x: f32,\n}}\n{SURFACE_OK}"),
        "`Probe`",
    );
    forbidden(
        &format!("const MAX_HDR: f32 = 1.0;\n{SURFACE_OK}"),
        "`MAX_HDR`",
    );
}

#[test]
fn loops_are_forbidden_wherever_they_hide() {
    for (code, line) in [
        ("    loop {\n    }\n", 3),
        ("    while true {\n    }\n", 3),
        (
            "    for (var i = 0; i < 4; i++) {\n        o.alpha *= 0.5;\n    }\n",
            3,
        ),
        (
            "    if o.alpha > 0.5 {\n        loop {\n            break;\n        }\n    }\n",
            4,
        ),
    ] {
        let src = format!(
            "fn surface(input: SurfaceInput, s: Surface) -> Surface {{\n    var o = s;\n{code}    return o;\n}}\n"
        );
        let e = forbidden(&src, "loops");
        assert_eq!(e.line(), Some(line), "{code}");
    }
    // In a helper function too.
    forbidden(
        &format!("fn spin() {{\n    loop {{\n    }}\n}}\n{SURFACE_OK}"),
        "loops",
    );
}

#[test]
fn oversized_code_and_types_are_refused() {
    let huge = "// x\n".repeat(MAX_SOURCE_BYTES / 4) + SURFACE_OK;
    assert!(matches!(err(&huge), CustomShaderError::TooLarge { .. }));
    forbidden(
        "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var big: array<vec4<f32>, 100000>;\n    var o = s;\n    o.alpha = big[7].x;\n    return o;\n}\n",
        "too large",
    );
    let many: String = (0..=MAX_USER_FUNCTIONS)
        .map(|i| format!("fn helper{i}() -> f32 {{\n    return 1.0;\n}}\n"))
        .collect::<String>()
        + SURFACE_OK;
    forbidden(&many, "functions");
    let mut long = String::from(
        "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    var v = 1.0;\n",
    );
    while long.len() < MAX_SOURCE_BYTES - 200 {
        long.push_str("v=v*v+v-v*v;\n");
    }
    long.push_str("    o.alpha = v;\n    return o;\n}\n");
    forbidden(&long, "too complex");
    // Recursion is not WGSL.
    assert!(
        compile(&format!(
            "fn f(x: f32) -> f32 {{\n    return f(x);\n}}\n{SURFACE_OK}"
        ))
        .is_err()
    );
}

#[test]
fn hooks_need_their_exact_signatures() {
    forbidden(
        "fn surface(input: SurfaceInput) -> Surface {\n    var s: Surface;\n    return s;\n}\n",
        "must be declared as",
    );
    forbidden(
        "fn vertex(input: VertexInput) -> vec4<f32> {\n    return vec4<f32>(input.position, 1.0);\n}\n",
        "must be declared as",
    );
    forbidden(
        "fn light(input: LightInput, s: Surface) -> f32 {\n    return 1.0;\n}\n",
        "must be declared as",
    );
    forbidden(
        "fn helper() -> f32 {\n    return 1.0;\n}\n",
        "define at least one",
    );
    forbidden("", "define at least one");
}

#[test]
fn stage_and_uniformity_rules_are_checked_in_the_real_module() {
    // Implicit-derivative sampling in the vertex stage.
    let e = err(
        "fn vertex(input: VertexInput) -> vec3<f32> {\n    return input.position + sample_material(SLOT_BASE_COLOR, input.uv).xyz;\n}\n",
    );
    assert!(
        matches!(e, CustomShaderError::Invalid(_)),
        "expected Invalid, got {e:?}"
    );
    // The explicit-level variant is fine there.
    compile("fn vertex(input: VertexInput) -> vec3<f32> {\n    return input.position + sample_material_level(SLOT_BASE_COLOR, input.uv, 0.0).xyz;\n}\n").unwrap();
}

#[test]
fn every_api_helper_has_the_same_signature_in_the_sandbox() {
    let info = CustomShaderInfo::default();
    let real = naga::front::wgsl::parse_str(&compose_engine(&info, "").0).unwrap();
    let stub = naga::front::wgsl::parse_str(&compose_sandbox(&info, "").0).unwrap();
    let describe = |m: &naga::Module, ty: naga::Handle<naga::Type>| {
        let t = &m.types[ty];
        t.name.clone().unwrap_or_else(|| format!("{:?}", t.inner))
    };
    let stub_bind = naga::front::wgsl::parse_str(
        &(src::CUSTOM_TYPES.to_string() + src::CUSTOM_BIND_STUB + &params_struct(&info)),
    )
    .unwrap();
    for (_, f) in stub_bind.functions.iter() {
        let name = f.name.as_deref().unwrap();
        let find = |m: &naga::Module| {
            m.functions
                .iter()
                .find(|(_, g)| g.name.as_deref() == Some(name))
                .map(|(_, g)| g.clone())
                .unwrap_or_else(|| panic!("{name} missing"))
        };
        let (r, s) = (find(&real), find(&stub));
        let args = |m: &naga::Module, f: &naga::Function| {
            f.arguments
                .iter()
                .map(|a| describe(m, a.ty))
                .collect::<Vec<_>>()
        };
        assert_eq!(args(&real, &r), args(&stub, &s), "{name}");
        assert_eq!(
            r.result.as_ref().map(|x| describe(&real, x.ty)),
            s.result.as_ref().map(|x| describe(&stub, x.ty)),
            "{name}"
        );
    }
}

#[test]
fn lines_map_back_to_the_users_file() {
    let c = compile(SURFACE_OK).unwrap();
    assert_eq!(c.user_line_of(c.user_line), Some(1));
    assert_eq!(c.user_line_of(c.user_line + 4), Some(5));
    assert_eq!(c.user_line_of(c.user_line - 1), None);
    assert_eq!(c.user_line_of(c.user_line + 500), None);
    // Pure helpers of the API work from user code.
    compile("fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.alpha = fbm3(input.position) * luminance(o.base_color) + hash13(input.position) + remap(0.5, 0.0, 1.0, 0.0, 2.0);\n    o.base_color = ramp3(0.5, o.base_color, o.base_color, o.base_color, 0.3, 0.6, 0.1) * triplanar_weights(input.normal, 2.0).x;\n    o.normal = tangent_to_world(input, vec3<f32>(0.0, 0.0, 1.0));\n    return o;\n}\nfn light(input: LightInput, s: Surface) -> vec3<f32> {\n    return pbr_light(input, s) * 0.5;\n}\n").unwrap();
    // Division by zero and NaN are valid code (the GPU side sanitises results).
    compile("fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    let zero = input.uv.x * 0.0;\n    o.base_color = vec3<f32>(1.0 / zero);\n    o.normal = vec3<f32>(0.0);\n    return o;\n}\n").unwrap();
}

#[test]
fn parse_info_reads_only_the_header() {
    let info =
        parse_info("// @param speed: float = 2 [0, 10] Speed\n// @bounds 0.5\nthis is not wgsl")
            .unwrap();
    assert_eq!(info.params.len(), 1);
    assert_eq!(info.bounds_padding, 0.5);
    assert!(parse_info("// @param x\n").is_err());
}
