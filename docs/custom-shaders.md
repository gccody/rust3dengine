# Custom material shaders

Stylised looks need code: a toon ramp, textures projected without UVs, moss painted
with vertex colours, grass in the wind, an object burning away. A material can name a
**custom shader**: a short WGSL file with up to three functions that the engine splices
into its own PBR mesh shader. Your code changes the surface; the engine keeps doing
everything else (every light, shadows, fog, SSAO, MSAA, skinning, morph targets, the
depth prepass and the shadow pass), so a displaced vertex also casts a displaced shadow.

Prefer nodes to code? A **material graph** (`.matgraph`, [materials.md](materials.md))
builds the same effects by wiring nodes in the editor and compiles to exactly this kind
of shader; everything below (parameters, textures, limits, safety rules) applies to it.

## Using a shader

In the inspector, a mesh renderer's material (or a `.material.ron` asset) has a
**Shader** row. Pick one of the built-in presets, a material graph or a `.wgsl` file of
the project;
the parameters the shader declares appear below it as sliders and colour pickers.
**Edit a copy** writes the preset into `shaders/<name>.wgsl` and switches the material
to it.

| Preset | Reference | What it does |
|--------|-----------|--------------|
| Ramp | `builtin:ramp` | Toon shading: three colour bands per light, shadows in the dark band, optional rim. |
| Triplanar | `builtin:triplanar` | Projects all the material's textures (base colour, normal, metallic-roughness, occlusion, emissive) along the world axes: no UVs, no stretching. Textures stand upright on walls. |
| Vertex blend | `builtin:vertex_blend` | Paints a second layer (moss, dirt, snow) where the vertex colour's red channel is high (paint it with Tools → Paint Mesh, red channel only), with a noisy edge and optional top coverage. |
| Wind | `builtin:wind` | Sways vertices with travelling gusts, weighted by height or vertex colour. |
| Dissolve | `builtin:dissolve` | Burns the surface away along noise with a glowing edge (animate `amount`). |
| Blockout grid | `builtin:grid` | A world-aligned grid of metre cells (a heavier line every 4) over the material colour, projected along the world axes: every greybox piece shows the same 1 m squares however it is scaled. New blockout pieces use it. |

In scene and material files the material gets two fields, plus a third for shaders
that declare textures of their own:

```ron
shader: Some("builtin:dissolve"),
shader_params: { "amount": (0.4, 0.4, 0.4, 0.4), "edge_color": (0.3, 0.8, 1.0, 1.0) },
shader_textures: { "detail": "textures/rock_detail.png" },
```

Scripts switch shaders, animate parameters and swap textures with `self.shader`,
`set_shader_param`, `set_shader_vector`, `shader_param`, `shader_vector`,
`set_shader_texture` and `shader_texture`
([scripting-api.md](scripting-api.md#custom-material-shaders)). Over RPC,
`shader.presets`, `shader.check` and `shader.create` list, compile and copy shaders
([rpc.md](rpc.md)).

## Writing a shader

A shader file is plain WGSL plus a header of `// @` lines:

```wgsl
// @description Stripes that scroll along the object's height.
// @param color: color = 1.0, 0.2, 0.1 Stripe colour
// @param width: float = 0.25 [0.01, 1] Stripe width
// @param speed: float = 1.0 [0, 10] Speed

fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    let p = input.params;
    let h = input.position.y - input.origin.y + input.time * p.speed;
    let stripe = step(fract(h / max(p.width, 0.01) * 0.5), 0.5);
    out.base_color = mix(s.base_color, p.color, stripe);
    return out;
}
```

### Functions

Define any of these (at least one); other helper functions of your own are allowed.

| Function | Runs | Returns |
|----------|------|---------|
| `fn vertex(input: VertexInput) -> vec3<f32>` | per vertex, in every pass | the vertex's new world position |
| `fn surface(input: SurfaceInput, s: Surface) -> Surface` | per pixel | the material at the pixel (`s` arrives filled from the material's values and textures) |
| `fn light(input: LightInput, s: Surface) -> vec3<f32>` | per pixel and light | the light reflected towards the camera, replacing the PBR response (`pbr_light(input, s)` is the built-in one) |

The input structs (`VertexInput`, `SurfaceInput`, `Surface`, `LightInput`) are
documented field by field in `crates/ember-renderer/src/shaders/custom_types.wgsl`. In
short: world and object positions, normals, tangent, view direction, UVs, vertex colour,
the entity's origin, the pixel coordinate, `time` (seconds, wraps every 4096 s), the
pixel's `camera_distance` (metres; `SurfaceInput` only), the material's own factors
(`factors`: metallic, roughness, normal scale, occlusion strength; `emissive_factor`;
`SurfaceInput` only, for shaders that sample the textures themselves) and your `params`. `Surface`
also carries the clearcoat layer (`clearcoat`, `clearcoat_roughness`) and the `sheen`
colour, filled from the material, so `surface` can lacquer or velvet just part of it.

Helpers you may call:

| Helper | Use |
|--------|-----|
| `sample_material(slot, uv)`, `sample_material_grad(slot, uv, dx, dy)`, `sample_material_level(slot, uv, level)` | Sample the material's own textures. `slot` is `SLOT_BASE_COLOR`, `SLOT_METALLIC_ROUGHNESS`, `SLOT_NORMAL`, `SLOT_OCCLUSION` or `SLOT_EMISSIVE`. In `vertex`, only `sample_material_level` works. |
| `sample_texture(TEXTURE_NAME, uv)`, `sample_texture_grad(...)`, `sample_texture_level(...)` | Sample one of the shader's own textures (`// @texture name`, see below), with the same rules as `sample_material`. No texture transform is applied; they use the material's filter and wrap modes. |
| `sample_triplanar(slot, position, normal, scale, sharpness)` | Triplanar projection of a material texture (image up is world +Y on the sides, +Z from above). |
| `unpack_normal_map(texel)` | The tangent-space normal stored in a normal-map texel (`sample_material(SLOT_NORMAL, uv)`): x and y from red and green, z rebuilt. Normal maps are usually block-compressed to two channels (BC5), so never read their blue channel. |
| `tangent_to_world(input, n)` | A tangent-space normal (e.g. from a normal map) in world space. |
| `pbr_light(input, s)` | The engine's PBR light response (inside `light`). |
| `hash13`, `noise3`, `fbm3` | Stable pseudo-random values, value noise and four-octave noise. |
| `luminance`, `remap`, `ramp3`, `triplanar_weights` | Small colour and math helpers. |

### Header

| Line | Meaning |
|------|---------|
| `// @param name: kind = default [min, max] Label` | A parameter, read as `input.params.name`. Kinds: `float`, `vec2`, `vec3`, `vec4`, `color` (RGB picker, a `vec3`), `color4`. The range (floats only) sets the slider; the label is what the inspector shows. Up to 16 numbers in total. |
| `// @texture name: kind Label` | A texture of the shader's own, assigned per material (`shader_textures`, a texture picker in the inspector) and read with `sample_texture(TEXTURE_NAME, uv)` (the name upper-cased). Kinds: `color` (sRGB), `linear` (masks, heights, flow maps) and `normal` (a normal map; read it through `unpack_normal_map`). An unassigned texture reads white, a normal map flat. Up to 4. |
| `// @bounds 2.5` | How far (metres) `vertex` may move a vertex. Culling grows the object's bounds by this much, so swaying geometry is not culled at the screen edge. |
| `// @alpha_clip` | `surface`'s alpha cuts holes even into opaque materials (dissolve, cut-outs), in the shadow pass too. |
| `// @description text` | Shown in the shader picker. |

## Safety rules

Shader files come from projects and downloads, so the engine treats them as untrusted.
A bad shader never crashes the editor or the game and never loses the GPU device:

* Compiling runs on a worker thread with a 64 MiB stack, never on the editor's or the
  game's main thread.
* A token pre-scan runs before the WGSL parser: at most **256 operators per statement**
  (split long formulas with `let` steps), brackets and blocks nested at most **32 deep**,
  at most **64 `else if` branches** per function. These keep the parser's and the
  validator's recursion shallow, so a hostile 60 KB `a + a + a + ...` chain is an error,
  not a stack overflow.
* The file is compiled **in isolation** next, against only the API above. Engine
  internals (lights, draw data, bind groups) are unknown identifiers. Module-scope
  variables, bindings, overrides and entry points are rejected.
* **No loops** (`for`, `while`, `loop`): an endless loop would hang the GPU. Unroll small
  loops by hand.
* Size limits: 64 KiB of source, 64 functions, 16 384 expressions, 65 536 expressions for
  one function with every function it calls inlined (a chain of functions that each call
  the previous one twice doubles per level), 4 KiB per type (local arrays), 16 parameter
  numbers, 32-character parameter names.
* Names you declare must not clash with the engine's shader, and must not be WGSL
  built-in function names (`sqrt`, `all`, `textureDimensions`...), predeclared types or
  their aliases (`vec3f`, `mat4x4f`...), address spaces and access modes, or reserved
  words. Struct members may use such names (`r.min`).
* After composing, naga validates the full module again; the renderer creates the GPU
  module from that validated module, so no WGSL is parsed on the render thread.
* The GPU module and every pipeline are created inside wgpu error scopes, so a
  driver-side failure is reported, not fatal. Pipelines are built on worker threads: the
  first frames after a shader is created or changed may draw the material with the
  built-in shading until they are ready (screenshots, previews and reflection probe
  captures wait for them).
* Non-finite results (NaN or infinity from a division by zero) are replaced on the GPU by
  the material's own values. Parameter values are clamped to ±1 000 000.

A material whose shader fails renders in **magenta**, and the error with the line number
in your file appears in the editor console and in the material inspector. Fix the file
and save: the editor and running games reload shaders whose files change.

### Shader textures and GPU limits

The engine's mesh shader already uses the 16 textures per shader stage every GPU must
offer, so a shader's own textures need four more slots. The engine asks for them on
every GPU that has them (desktop Vulkan, Direct3D 12 and Metal GPUs all do), and only
shaders that declare `// @texture`s bind them: other materials cost exactly what they
did. On a GPU without the slots (some OpenGL and mobile devices) the shader still runs,
but every `sample_texture*` call returns what an unassigned texture of that kind reads,
and a warning is logged once per shader.

## Limitations

* Transparent (blended) materials run `surface` and `light` but do not receive decals.
* The overdraw and wireframe debug views ignore `vertex`.
* Each custom shader is its own set of pipelines; dozens of different shaders in one
  view cost extra pipeline switches (materials sharing a shader batch together).
