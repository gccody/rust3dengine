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
        textures: [None; MAX_SHADER_TEXTURES],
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
fn loops_compile_with_a_bound_wherever_they_hide() {
    for code in [
        "    loop {\n        o.alpha *= 0.5;\n    }\n",
        "    while true {\n    }\n",
        "    for (var i = 0; i < 4; i++) {\n        o.alpha *= 0.5;\n    }\n",
        "    if o.alpha > 0.5 {\n        loop {\n            break;\n        }\n    }\n",
        "    loop {\n        loop {\n            continue;\n        }\n        continuing {\n            break if o.alpha > 0.0;\n        }\n    }\n",
    ] {
        let src = format!(
            "fn surface(input: SurfaceInput, s: Surface) -> Surface {{\n    var o = s;\n{code}    return o;\n}}\n"
        );
        let c = compile(&src).unwrap_or_else(|e| panic!("{code}: {e}"));
        // Every loop body counts against one counter per function call.
        let loops = code.matches("loop {").count()
            + code.matches("while ").count()
            + code.matches("for (").count();
        let guards = c
            .source
            .matches(&format!("> {MAX_LOOP_ITERATIONS}u {{ break; }}"))
            .count();
        assert_eq!(guards, loops, "{}", c.source);
    }
    // Helpers loop too, and texture sampling stays allowed in a uniform loop.
    compile(&format!(
        "fn octaves(p: vec3<f32>) -> f32 {{\n    var sum = 0.0;\n    for (var i = 0; i < 4; i++) {{\n        sum += noise3(p * f32(i + 1));\n    }}\n    return sum;\n}}\n{SURFACE_OK}"
    ))
    .unwrap();
    compile(
        "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    for (var i = 0u; i < 3u; i++) {\n        o.base_color += sample_material(SLOT_BASE_COLOR, input.uv * f32(i + 1u)).rgb;\n    }\n    return o;\n}\n",
    )
    .unwrap();
}

#[test]
fn loop_bounds_cannot_be_defeated() {
    // The counter's name is reserved, so user code cannot reset it.
    let e = forbidden(
        "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    loop {\n        ember_loop_count = 0u;\n    }\n    return o;\n}\n",
        "reserved",
    );
    assert_eq!(e.line(), Some(4));
    // A looping function called inside a loop would multiply the bounds.
    let e = forbidden(
        &format!(
            "fn inner() -> f32 {{\n    var x = 0.0;\n    loop {{\n        x += 1.0;\n    }}\n    return x;\n}}\nfn outer() -> f32 {{\n    var y = 0.0;\n    loop {{\n        y += inner();\n    }}\n    return y;\n}}\n{SURFACE_OK}"
        ),
        "inside a loop",
    );
    assert_eq!(e.line(), Some(8), "{e}");
    // Also through a helper that does not loop itself.
    forbidden(
        &format!(
            "fn inner() -> f32 {{\n    var x = 0.0;\n    loop {{\n        x += 1.0;\n    }}\n    return x;\n}}\nfn middle() -> f32 {{\n    return inner();\n}}\nfn outer() -> f32 {{\n    var y = 0.0;\n    for (var i = 0; i < 2; i++) {{\n        y += middle();\n    }}\n    return y;\n}}\n{SURFACE_OK}"
        ),
        "inside a loop",
    );
    // Calling it outside a loop is fine.
    compile(&format!(
        "fn inner() -> f32 {{\n    var x = 0.0;\n    loop {{\n        x += 1.0;\n    }}\n    return x;\n}}\nfn outer() -> f32 {{\n    return inner() + inner();\n}}\n{SURFACE_OK}"
    ))
    .unwrap();
    // Errors after a guarded loop keep the user's line.
    let e = err(
        "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    loop { break; }\n    o.alpha = nope;\n    return o;\n}\n",
    );
    assert_eq!(e.line(), Some(4), "{e}");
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
    let real = naga::front::wgsl::parse_str(&compose_engine(&info, "", true).0).unwrap();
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
    let of = |n| user_line_of(c.user_line, c.user_lines, n);
    assert_eq!(of(c.user_line), Some(1));
    assert_eq!(of(c.user_line + 4), Some(5));
    assert_eq!(of(c.user_line - 1), None);
    assert_eq!(of(c.user_line + 500), None);
    // Pure helpers of the API work from user code.
    compile("fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.alpha = fbm3(input.position) * luminance(o.base_color) + hash13(input.position) + remap(0.5, 0.0, 1.0, 0.0, 2.0);\n    o.base_color = ramp3(0.5, o.base_color, o.base_color, o.base_color, 0.3, 0.6, 0.1) * triplanar_weights(input.normal, 2.0).x;\n    o.normal = tangent_to_world(input, unpack_normal_map(sample_material(SLOT_NORMAL, input.uv)));\n    return o;\n}\nfn light(input: LightInput, s: Surface) -> vec3<f32> {\n    return pbr_light(input, s) * 0.5;\n}\n").unwrap();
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

/// A surface hook whose body is `body` (which may use `o`, `v` and `w`).
fn surface_with(body: &str) -> String {
    format!(
        "fn surface(input: SurfaceInput, s: Surface) -> Surface {{\n    var o = s;\n    let v = vec3<f32>(0.5);\n    let w = 0.5;\n{body}\n    return o;\n}}\n"
    )
}

#[test]
fn a_60_kb_operator_chain_is_refused_without_overflowing_the_stack() {
    // naga lowers `w + w + ...` recursively: 60 KB of it overflowed the stack (an abort,
    // not an error). The pre-scan refuses it with the statement's line.
    let chain = "w+".repeat(30_000);
    let source = surface_with(&format!("    o.alpha = {chain}w;"));
    assert!(source.len() > 60_000 && source.len() <= MAX_SOURCE_BYTES);
    let e = forbidden(&source, "operators");
    assert_eq!(e.line(), Some(5), "{e}");
    // Every other recursive shape: unary, member access, nesting, else-if chains.
    let unary = "-".repeat(20_000);
    forbidden(
        &surface_with(&format!("    o.alpha = {unary}w;")),
        "operators",
    );
    let swizzles = ".xyz".repeat(10_000);
    forbidden(
        &surface_with(&format!("    o.base_color = v{swizzles};")),
        "operators",
    );
    let open = "(".repeat(20_000);
    let close = ")".repeat(20_000);
    forbidden(
        &surface_with(&format!("    o.alpha = {open}w{close};")),
        "nested",
    );
    let blocks = "{".repeat(20_000) + &"}".repeat(20_000);
    forbidden(&surface_with(&format!("    {blocks}")), "nested");
    let mut chain = String::from("    if w > 0.0 {\n    }");
    for i in 0..2_000 {
        chain.push_str(&format!(" else if w > {i}.0 {{\n    }}"));
    }
    forbidden(&surface_with(&chain), "else if");
    // Within the limits, long but sane code still compiles.
    let ok = "w*0.5+".repeat(MAX_OPERATORS_PER_STATEMENT / 2 - 1);
    compile(&surface_with(&format!("    o.alpha = {ok}w;"))).unwrap();
    let nested = "(".repeat(MAX_NESTING - 3) + "w" + &")".repeat(MAX_NESTING - 3);
    compile(&surface_with(&format!("    o.alpha = {nested};"))).unwrap();
    // Exponents and comments do not count as operators.
    let floats = "1e-3*".repeat(MAX_OPERATORS_PER_STATEMENT - 2);
    compile(&surface_with(&format!(
        "    /* - - - */ o.alpha = {floats}w; // ------------------"
    )))
    .unwrap();
}

#[test]
fn call_trees_that_double_per_level_are_refused() {
    // g1 calls g0 twice, g2 calls g1 twice...: a few hundred expressions in naga, 2^40
    // once a backend or driver inlines the calls.
    let mut source = String::from("fn g0(x: f32) -> f32 {\n    return x * 1.5 + 0.25;\n}\n");
    for i in 1..=40 {
        let p = i - 1;
        source.push_str(&format!(
            "fn g{i}(x: f32) -> f32 {{\n    return g{p}(x) + g{p}(x + 1.0);\n}}\n"
        ));
    }
    source.push_str(
        "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.alpha = g40(o.alpha);\n    return o;\n}\n",
    );
    let e = forbidden(&source, "inlined");
    // The first function over the budget is reported, on its own line.
    assert!(e.line().is_some_and(|l| l > 3), "{e}");
    // A shallow tree is fine.
    let small = "fn g0(x: f32) -> f32 {\n    return x * 1.5;\n}\nfn g1(x: f32) -> f32 {\n    return g0(x) + g0(x);\n}\n".to_string()
        + "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.alpha = g1(o.alpha) + fbm3(input.position);\n    return o;\n}\n";
    compile(&small).unwrap();
}

#[test]
fn builtin_and_reserved_names_cannot_be_declared() {
    for (decl, name) in [
        (
            "fn all(x: vec3<bool>) -> bool {\n    return true;\n}\n",
            "all",
        ),
        (
            "fn textureDimensions(x: f32) -> vec2<u32> {\n    return vec2<u32>(1u);\n}\n",
            "textureDimensions",
        ),
        ("fn exp2(x: f32) -> f32 {\n    return x;\n}\n", "exp2"),
        ("fn dpdx(x: f32) -> f32 {\n    return 0.0;\n}\n", "dpdx"),
        (
            "fn determinant(m: mat3x3<f32>) -> f32 {\n    return 1.0;\n}\n",
            "determinant",
        ),
        ("fn sqrt(x: f32) -> f32 {\n    return x;\n}\n", "sqrt"),
        ("alias vec3f = vec4<f32>;\n", "vec3f"),
        ("alias mat4x4f = mat3x3<f32>;\n", "mat4x4f"),
        ("struct vec4 {\n    a: f32,\n}\n", "vec4"),
        ("const max: f32 = 1.0;\n", "max"),
        ("const uniform: f32 = 1.0;\n", "uniform"),
        (
            "fn helper(sqrt: f32) -> f32 {\n    return sqrt;\n}\n",
            "sqrt",
        ),
        (
            "fn helper(x: f32) -> f32 {\n    let length = x;\n    return length;\n}\n",
            "length",
        ),
        (
            "fn helper(x: f32) -> f32 {\n    var<function> mix = x;\n    return mix;\n}\n",
            "mix",
        ),
        ("fn typedef(x: f32) -> f32 {\n    return x;\n}\n", "typedef"),
    ] {
        let e = forbidden(&format!("{decl}{SURFACE_OK}"), &format!("`{name}`"));
        assert!(e.to_string().contains("built-in or reserved"), "{e}");
        assert!(e.line().is_some_and(|l| l <= 3), "{decl}: {e}");
    }
    // Struct members and field accesses named like built-ins are fine.
    compile(&format!(
        "struct Range {{\n    min: f32,\n    max: f32,\n}}\nfn width(r: Range) -> f32 {{\n    return r.max - r.min;\n}}\n{SURFACE_OK}"
    ))
    .unwrap();
}

const TEXTURED_OK: &str = "// @texture detail: color Detail map\n// @texture height: linear\n// @texture bumps: normal\nfn vertex(input: VertexInput) -> vec3<f32> {\n    return input.position + input.normal * sample_texture_level(TEXTURE_HEIGHT, input.uv, 0.0).r;\n}\nfn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.base_color = sample_texture(TEXTURE_DETAIL, input.uv).rgb;\n    o.normal = normalize(o.normal + unpack_normal_map(sample_texture(TEXTURE_BUMPS, input.uv)));\n    return o;\n}\n";

#[test]
fn texture_declarations_parse_with_kinds_and_labels() {
    let info = parse_info(TEXTURED_OK).unwrap();
    let declared: Vec<(&str, TextureKind, &str)> = info
        .textures
        .iter()
        .map(|t| (t.name.as_str(), t.kind, t.label.as_str()))
        .collect();
    assert_eq!(
        declared,
        [
            ("detail", TextureKind::Color, "Detail map"),
            ("height", TextureKind::Linear, "height"),
            ("bumps", TextureKind::Normal, "bumps"),
        ]
    );
    assert_eq!(info.texture("height"), Some(1));
    assert_eq!(info.texture("nope"), None);
    assert_eq!(info.normal_slots(), 0b100);
    assert_eq!(info.textures[0].constant(), "TEXTURE_DETAIL");
    assert!(TextureKind::Color.srgb() && !TextureKind::Normal.srgb());

    let header = |source: &str, needle: &str| {
        let e = parse_info(source).unwrap_err();
        assert!(matches!(e, CustomShaderError::Header(_)), "{e:?}");
        assert!(e.to_string().contains(needle), "{e}");
        assert_eq!(e.line(), Some(source.lines().count() as u32), "{e}");
    };
    header("// @texture detail", "expected `@texture name: kind`");
    header("// @texture detail: srgb", "unknown texture kind `srgb`");
    header("// @texture 2d: color", "not a valid texture name");
    header(
        "// @texture detail: color\n// @texture Detail: linear",
        "declared twice",
    );
    header(
        "// @texture a: color\n// @texture b: color\n// @texture c: color\n// @texture d: color\n// @texture e: color",
        "at most 4 textures",
    );
}

#[test]
fn textured_shaders_compile_with_a_fallback_module() {
    let c = compile(TEXTURED_OK).unwrap();
    assert_eq!(c.info().textures.len(), 3);
    assert!(c.source.contains("@binding(18) var t_shader_2"));
    let (unbound, line) = c.unbound.as_ref().expect("a module without the bindings");
    assert!(*line > 0);
    // The fallback module binds nothing beyond the built-in material group.
    let bindings = |m: &naga::Module| {
        m.global_variables
            .iter()
            .filter_map(|(_, g)| g.binding.as_ref().map(|b| (b.group, b.binding)))
            .filter(|&(group, binding)| group == 1 && binding >= SHADER_TEXTURE_BINDING)
            .count()
    };
    assert_eq!(bindings(&c.module), 4, "the sampler and three textures");
    assert_eq!(bindings(unbound), 0);
    // Shaders without textures compile once and look exactly like before.
    let plain = compile(SURFACE_OK).unwrap();
    assert!(plain.unbound.is_none());
    assert!(!plain.source.contains("sample_texture"));
}

#[test]
fn texture_sampling_follows_the_material_sampling_rules() {
    // Implicit derivatives in the vertex stage are refused, like `sample_material`.
    let e = err(
        "// @texture height: linear\nfn vertex(input: VertexInput) -> vec3<f32> {\n    return input.position + sample_texture(TEXTURE_HEIGHT, input.uv).xyz;\n}\n",
    );
    assert!(
        matches!(e, CustomShaderError::Invalid(_)),
        "expected Invalid, got {e:?}"
    );
    // Without declarations there is nothing to sample.
    assert!(matches!(
        err(
            "fn surface(input: SurfaceInput, s: Surface) -> Surface {\n    var o = s;\n    o.alpha = sample_texture(0u, input.uv).a;\n    return o;\n}\n"
        ),
        CustomShaderError::Syntax(_)
    ));
    // The generated names are the engine's while textures are declared.
    let e = err(
        "// @texture detail: color\nfn sample_texture(a: u32) -> f32 {\n    return 1.0;\n}\nfn surface(input: SurfaceInput, s: Surface) -> Surface {\n    return s;\n}\n",
    );
    assert!(matches!(e, CustomShaderError::Syntax(_)), "{e:?}");
}

#[test]
fn texture_helpers_have_the_same_signature_bound_and_unbound() {
    let info = parse_info(TEXTURED_OK).unwrap();
    let real = naga::front::wgsl::parse_str(&compose_engine(&info, "", true).0).unwrap();
    let fallback = naga::front::wgsl::parse_str(&compose_engine(&info, "", false).0).unwrap();
    let sandbox = naga::front::wgsl::parse_str(&compose_sandbox(&info, "").0).unwrap();
    let signature = |m: &naga::Module, name: &str| {
        let (_, f) = m
            .functions
            .iter()
            .find(|(_, f)| f.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("{name} missing"));
        let ty = |h: naga::Handle<naga::Type>| format!("{:?}", m.types[h].inner);
        (
            f.arguments.iter().map(|a| ty(a.ty)).collect::<Vec<_>>(),
            f.result.as_ref().map(|r| ty(r.ty)),
        )
    };
    for name in [
        "sample_texture",
        "sample_texture_grad",
        "sample_texture_level",
    ] {
        assert_eq!(signature(&real, name), signature(&fallback, name), "{name}");
        assert_eq!(signature(&real, name), signature(&sandbox, name), "{name}");
    }
}
