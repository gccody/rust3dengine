# ember-renderer: architecture and render graph

`crates/ember-renderer` is Ember's wgpu renderer. It is deliberately decoupled from the ECS and
from every other Ember crate. Each frame the runtime or editor extracts what it needs into a
plain [`FrameDesc`] and calls `Renderer::render`. The renderer keeps no scene state between
frames apart from GPU resources (meshes, textures, environment).

```
runtime / editor ──► FrameDesc { camera, sun, point_lights, draws, debug_lines, settings,
                                joint_matrices, morph_weights }
                          │
                          ▼
                Renderer::render(ctx, &frame, &target_view, w, h)
                          │  (one CommandEncoder, one queue.submit per call)
                          ▼
     shadow cascades → depth/normal prepass → SSAO + blur → forward PBR + sky
                → bloom chain → tonemap (→ FXAA) → debug lines → target view
```

## Public API

| Item | Purpose |
|------|---------|
| `GpuContext { instance, adapter, device, queue }` | `new_headless()`, `new_for_surface(instance, &surface)`, `from_parts(..)`, `create_instance()` |
| `WindowSurface` | Owns `wgpu::Surface<'static>` plus its configuration: `new(ctx, surface, w, h, vsync)`, `resize`, `set_vsync`, `acquire() -> Option<SurfaceFrame>`, `present`, `format()` |
| `Renderer::new(ctx, output_format)` | Builds the pipelines, the BRDF LUT and the procedural sky environment |
| `create_mesh` / `try_create_mesh` / `destroy_mesh` / `mesh_bounds` | `MeshData` → `MeshHandle` (generational, `Copy + Eq + Hash`) |
| `create_texture_from_bytes` / `create_texture_rgba8` / `destroy_texture` / `texture_size` | PNG/JPEG or raw RGBA8 → `TextureHandle` with a full mip chain generated on the GPU. `srgb` selects color or data sampling |
| `import_gltf(ctx, bytes, loader)` | glTF/GLB → `ImportedModel { nodes, meshes, textures, skins, animations }`. External URIs go through `loader` |
| `set_environment_hdr(ctx, Option<&[u8]>)` | Radiance `.hdr` panorama → IBL. `None` restores the procedural sky. `_with_options` adds sun clamping (`EnvironmentOptions::max_radiance`) |
| `render(ctx, frame, view, w, h)` | Renders into any `w`×`h` view of `output_format` |
| `DrawItem::deform`, `FrameDesc::{joint_matrices, morph_weights}` | Skinning palettes and morph-target weights of deformed draws (see *Skinning and morph targets*) |
| `render_with_format(..)` | The same, for a target with another color format (pipelines are created on first use) |
| `render_to_rgba(ctx, frame, w, h)` | Offscreen render and readback: tightly packed sRGB RGBA8 |

The CPU building blocks are public and usable without a GPU: `mesh` (generators, tangent and
normal generation, `Aabb`, skin and morph-target data), `gltf_import::parse_gltf` /
`parse_gltf_with_options` (skip texture decoding for CPU-only consumers), `image_data`
(PNG/JPEG/HDR decoding, `ProceduralSky`), `shadow` (cascade math), `math::Frustum`,
`glb::GlbBuilder` (a small glTF writer with skins, morph targets and animations) and `samples`
(procedural sample assets, including the rigged arm and the morph cube).

### Conventions

- Right-handed world, +Y up, counter-clockwise front faces, camera looks down -Z (glTF
  conventions).
- Reversed-Z perspective projection: near maps to depth 1, far maps to 0. The depth buffer is
  `Depth32Float`, cleared to 0, and tested with `Greater`/`GreaterEqual`.
- UV origin is the top-left. `tangent.w` is the bitangent sign, and the bitangent points toward
  image-up (OpenGL/glTF normal maps).
- All colors in `MaterialParams`, lights and settings are linear. `srgb_to_linear` converts UI
  colors.
- Light units: `DirectionalLightDesc::intensity` is an illuminance multiplier. A white Lambertian
  surface facing the sun reflects `intensity / π`. Point lights use inverse-square falloff with a
  smooth window that reaches zero at `range`.

## Per-frame data flow

1. **Extraction (CPU).** For every `DrawItem` with a live mesh, the renderer writes one `GpuDraw`
   (208 bytes: model matrix, normal matrix, material factors, deformation ranges) into a
   growable **storage buffer**. Material factors travel with the draw, so scripts can change
   colors every frame without material objects. Draws are frustum-culled with their world AABB
   (for deformed draws, the deformed bounds; see *Skinning and morph targets*).
2. **Batching.** Visible opaque and masked draws are sorted by `(double_sided, mirrored, masked, deformed, material, mesh)` and merged into
   instanced `draw_indexed` calls. The vertex shader reads `instance_indices[instance_index]` to
   find its `GpuDraw`, so one call draws any number of instances that share a mesh and texture
   set, even when their colors and transforms differ. Each shadow cascade builds its own culled,
   mesh-sorted list in the same index buffer. 3,600 draws render in about 3 ms (RTX 3080,
   including readback). Draws whose transform has a negative determinant (mirrored scale)
   use pipeline variants with clockwise front faces, so culling and `front_facing` stay
   correct. The shadow pass renders without culling and needs no variant.
3. **Uniforms.** A dynamic-offset uniform buffer holds 5 view slots: the camera, plus one slot per
   cascade. Other uniform blocks are lights (sun, cascades, up to 64 point lights), SSAO, bloom,
   tonemap and sky.
4. **Material bind groups.** Each distinct combination of the 5 material textures and their
   texture transforms gets one cached bind group (textures, sampler and a 160-byte uniform with
   the five `KHR_texture_transform` matrices). Missing textures use 1×1 defaults (white, or flat
   normal for the normal map), so the shader has no branches for them.

## Passes

| # | Pass | Target(s) | Notes |
|---|------|-----------|-------|
| 1 | Shadow cascades (1–4) | `Depth32Float` 2D array, `resolution²` per layer | Depth-only, no culling (single-sided planes still cast shadows), slope-scaled bias. Cascades are fitted with bounding spheres of practical-split frustum slices, so their size does not change when the camera rotates. Centers are snapped to whole texels in light space, which stops shimmering. Depth range extends toward the light to include off-screen casters |
| 2 | Depth + normal prepass | Reversed-Z depth, `Rgba16Float` view-space normals | Same vertex shader as the main pass (`@invariant` position) |
| 3 | SSAO | `R8Unorm` raw | 16 samples of a 32-vector normal-oriented hemisphere kernel, rotated by a 4×4 noise tile. Occlusion is measured from the reconstructed visible surface point (Alchemy-style `max(0, n·v − bias)/‖v‖` with range falloff), so flat surfaces never self-occlude at grazing angles |
| 3b | SSAO blur | `R8Unorm` | 4×4 depth-aware box blur matching the noise tile. With SSAO disabled the target is cleared to 1 |
| 4 | Forward PBR + sky + transparents | `Rgba16Float` HDR, depth loaded from the prepass | Cook-Torrance GGX, height-correlated Smith visibility, Schlick Fresnel, Lambert diffuse. 16-tap Poisson PCF with blended cascade transitions and normal-offset bias. Split-sum IBL with multiple-scattering energy compensation (Fdez-Agüera). SSAO and occlusion textures affect only ambient and IBL light, plus specular occlusion. The sky is a fullscreen triangle at depth 0. Alpha-blended draws follow in the same pass (see *Transparency*) |
| 5 | Bloom | Half-resolution `Rgba16Float` mip chain (≤ 6 levels) | Prefilter: 13-tap downsample with Karis average, exposure and soft-knee threshold. Downsample: 13-tap (Call of Duty: Advanced Warfare). Upsample: 9-tap tent, additive blend |
| 6 | Tonemap | Output format, or `Rgba8Unorm` when FXAA is on | `hdr * exposure + bloom * intensity / levels`, then ACES (Hill fit), AgX (Wrensch polynomial) or clamp. sRGB is encoded in the shader for non-sRGB targets (`override ENCODE_SRGB`) |
| 6b | FXAA | Output format | Runs on the sRGB-encoded image. It decodes to linear when the target is an sRGB format |
| 7 | Debug lines | Output format + scene depth | `LineList`, alpha-blended. Lines with `depth_test` are drawn first with `GreaterEqual` against the scene depth. Overlay lines follow |

### Transparency

`MaterialParams::alpha_mode` (`AlphaMode::{Opaque, Mask(cutoff), Blend}`, imported from glTF
`alphaMode`/`alphaCutoff`) selects how `base_color.a × base color texture alpha` is used:

| Mode | Prepass / SSAO | Forward | Shadows |
|------|----------------|---------|---------|
| `Opaque` | yes | alpha ignored | yes |
| `Mask(c)` | yes (`fs_prepass_mask` discards alpha < c, needs the material bind group) | same pipeline as opaque, `fs_main` discards | yes, cut out (`fs_shadow_mask`) |
| `Blend` | no | after opaque geometry and the sky, sorted back to front by the camera distance of the world AABB centre; premultiplied alpha (`One`, `OneMinusSrcAlpha`), depth test on, depth write off | no |

Blended draws use the full PBR shading (sun with cascaded shadow sampling, point lights, IBL)
but skip SSAO, whose target describes the opaque surface behind them. Their emissive light is
premultiplied by alpha and written into the HDR target before bloom, so emissive smoke and
ghosts still glow. Consecutive back-to-front draws with the same mesh, texture set and
pipeline still merge into one instanced call (instance order is draw order). Double-sided and
mirrored variants exist for every mode.

### Skinning and morph targets

A `DrawItem` with `deform: Some(Deform { joint_offset, joint_count, weight_offset,
weight_count })` references ranges of `FrameDesc::joint_matrices` and
`FrameDesc::morph_weights`. Joint matrices are the mesh's palette *relative to the mesh*,
`inverse(mesh_world) · joint_world · inverse_bind`: the bind pose is the identity, so the draw's
`transform` still places the mesh, culling and normal matrices keep working, and the bind pose
renders exactly like the unskinned mesh (a GPU test compares the two). The runtime builds the
palettes from the joint entities each frame (`ember_animation::joint_palette`).

**Mirrored joints.** A joint with negative scale flips the winding of the triangles it moves.
The renderer checks the determinant sign of every joint the mesh uses: when all are mirrored
the draw takes the mirrored (clockwise) pipeline variant; when they are mixed, the draw is
rendered without culling and the fragment shader decides facing per vertex from the sign of
the blended skinning matrix's determinant, so mirrored limbs are lit from the front, not
inside out.

| Stage | Rigid draws | Deformed draws |
|-------|-------------|----------------|
| Vertex streams | `Vertex` (64 bytes: position, normal, UV, tangent, color) | + `SkinVertex` (24 bytes: four `u16` joints, four weights); all-zero for morph-only meshes |
| Vertex shader | `vs_main`, `vs_shadow` | `vs_main_deformed`, `vs_shadow_deformed`: morph deltas (`position += Σ wᵢ·Δpᵢ`, same for normals), then `Σ wⱼ·Mⱼ` linear blend skinning; normals use the blended matrix's cofactor (its inverse transpose up to scale), exact under non-uniform and mirrored joint scale; joint indices are clamped to the palette and weights renormalized (all-zero weights keep the bind pose) |
| Bind groups | 0 view, 1 material, 2 lighting | + 3: the mesh's morph deltas (`[vertex][target][position, normal]`) |
| Pipelines | every prepass/forward/blend/shadow variant | the same set, created on the first frame with a deformed draw |

Per-frame joint matrices and morph weights live in two growable storage buffers in group 0
(bindings 3 and 4); the renderer copies each draw's ranges into them, so instanced deformed
draws of one mesh keep their own palettes. Ranges outside the slices or non-finite matrices
render the draw undeformed (a warning is logged once); morph weights are clamped to ±16 and
missing ones count as zero. The per-frame buffers stay within the device's storage binding
limit; draws beyond it render undeformed. Material bind groups are keyed by textures and UV
transforms; the cache is cleared when it exceeds 4,096 entries, so animated texture transforms
cannot grow it without bound.

**Culling bounds.** At mesh creation the renderer stores, per joint, the bind-pose box of the
vertices that joint influences, and per morph target its largest displacement. A deformed draw's
mesh-space box is the union of every joint box (grown by `Σ |wᵢ|·max_displacementᵢ`)
transformed by that joint's palette matrix: each skinned vertex is a convex combination of points
inside those boxes, so the box is conservative for any pose. It drives frustum culling, shadow
caster selection and transparent sorting.

### Vertex colors and texture transforms

`COLOR_0` (RGB or RGBA, float or normalized integers) multiplies the base color and its alpha
(also in alpha-masked prepass and shadow coverage); meshes without colors are white.
`KHR_texture_transform` (offset, rotation, scale) is imported per texture slot and applied in the
fragment shader (`MaterialParams::uv_transforms`, order: base color, metallic-roughness,
normal, occlusion, emissive). A `texCoord` override other than 0 is reported and ignored.

### Image-based lighting (computed on the GPU at load)

`IblGenerator` runs compute shaders:

1. Equirect → cubemap (`Rgba16Float`, face size = panorama width / 4, rounded up to a power of
   two and clamped to 32–1024). The source is uploaded as `Rgba32Float` and filtered bilinearly
   by hand, because 32-bit float filtering is optional.
2. 2×2 box mip chain of the environment cubemap. The skybox and filtered importance sampling use
   it.
3. Diffuse irradiance cubemap (32²) by hemisphere integration.
4. Specular prefiltered cubemap (≤ 256², up to 6 roughness mips) by GGX importance sampling
   (512 samples) with filtered importance sampling (source mip chosen from the sample PDF).
5. Split-sum BRDF LUT (256², computed once in `Renderer::new`).

Without an HDRI, a procedural gradient sky (`ProceduralSky`) goes through the same pipeline, so
IBL always works. `EnvironmentOptions::max_radiance` clamps radiance in steps 3–4 only, never in
the skybox. Use it to remove an HDRI's sun when a `DirectionalLightDesc` already represents that
sun. Otherwise the sun's energy is counted twice and leaks into shadows.

## Resource lifetime and resizing

- Size-dependent targets (depth, normals, HDR, AO ×2, bloom chain, LDR) are recreated lazily
  when `render` sees a new `width × height`. Render several views of different sizes (an editor
  viewport and a game view) through separate `Renderer` instances to avoid recreating targets
  every frame.
- The shadow map is recreated when `cascades` or `resolution` changes.
- The draw, instance-index and line buffers grow to the next power of two and never shrink.
- Handles are generational. A stale `MeshHandle` makes its draw skip. A stale `TextureHandle`
  falls back to the default texture.

## Integration notes

- **Window (runtime):** `let instance = GpuContext::create_instance();` → create
  `wgpu::Surface<'static>` from an `Arc<winit::Window>` → `GpuContext::new_for_surface(instance,
  &surface)` → `WindowSurface::new(&ctx, surface, w, h, vsync)` →
  `Renderer::new(&ctx, window_surface.format())`. For each frame:
  `if let Some(frame) = ws.acquire(&ctx)? { renderer.render(&ctx, &desc, frame.view(), w, h);
  ws.present(&ctx, frame); }`. Call `ws.resize` on window resize. `acquire` returns `None` for
  minimized or occluded windows and reconfigures outdated swapchains by itself.
- **Editor (egui-wgpu):** share `ctx.device` and `ctx.queue` with egui-wgpu, or wrap egui's
  device with `GpuContext::from_parts`. Render the viewport into your own texture with usage
  `RENDER_ATTACHMENT | TEXTURE_BINDING` and format **`Rgba8Unorm`**, and create the renderer
  with that format. egui treats texture values as gamma-encoded, and the renderer writes
  sRGB-encoded values into non-sRGB targets. Register the view with
  `egui_wgpu::Renderer::register_native_texture`. Each `render` call submits its own command
  buffer, so it never conflicts with egui's encoder. Call it before egui's frame is submitted.
- **Output formats:** any non-depth, uncompressed color format usable as a render attachment.
  sRGB formats are hardware-encoded. Others are encoded in the shader.
- **Errors:** asset problems return `RenderError` and never panic. wgpu validation errors are
  programming errors, and wgpu's default handler panics on them. `render` skips (and logs)
  requests that are zero-sized or larger than the device's texture limit.
- **Import limits:** one glTF import may allocate at most `gltf_import::MAX_IMPORT_BYTES`
  (1 GiB) for buffers, decoded textures and mesh data, and textures may be at most
  `gltf_import::MAX_TEXTURE_DIMENSION` (8192) on each edge. Accessor counts are checked against
  the budget before anything is read. Only buffer 0 may use the GLB `BIN` chunk, which is
  borrowed rather than copied, and buffers that share a URI are loaded once. Node cycles are
  detected in linear time, and `ImportedModel::world_transforms` is iterative: cycles fall
  back to local transforms.
- **Skins and animations:** skins keep their joint node indices and inverse bind matrices
  (identity when the file has none). A skin with no joints, more than 65,536 joints, an inverse
  bind matrix count different from its joint count, a non-finite or singular inverse bind
  matrix, or vertices referencing joints it does not have is reported (`GltfScene::warnings`,
  which the runtime forwards to the engine log and the editor console) and not assigned, so the
  mesh renders in its bind pose.
  `JOINTS_0/1` + `WEIGHTS_0/1` (up to eight influences) are reduced to the four strongest and
  normalized; negative or non-finite weights count as zero. Up to 256 morph targets per mesh
  (position and normal deltas; tangent deltas are ignored); default weights come from the node,
  else the mesh. Animation channels are decoded into `GltfAnimation` keyframes (all output
  component types converted to `f32`) and validated by the runtime's animation library.
- **HDR range:** material, light and emissive products are clamped to the half-float range
  (65504) on the CPU, and non-finite inputs are sanitized. The forward and bloom shaders also
  clamp their output, so `Rgba16Float` targets never hold inf or NaN.

## Testing

- Unit tests (`cargo test -p ember-renderer --lib`) cover mesh generators (counts, unit normals,
  orthogonal tangents, winding, UV handedness, AABBs), cascade math (splits, coverage, rotation
  invariance, texel snapping, caster extension), frustum culling, draw batching, point-light
  selection, SSAO kernel, uniform layouts, settings serde (JSON and RON), PNG/JPEG/HDR decoding
  and errors, base64, glTF import (hierarchy, materials, sRGB vs linear, missing normals,
  external buffers through the loader, data URIs, corrupt files, cycles, out-of-range indices,
  skins, eight-influence reduction, invalid skins, morph targets, animations, vertex colors and
  per-slot texture transforms), deformed culling bounds, UV transforms and the GLB writer.
- Skinning GPU tests (`tests/skinning.rs`) compare the bind pose with the unskinned mesh, check
  a bent pose and its shadow, culling of a mesh whose joints moved it far from its bind-pose
  bounds, instanced skinned draws with different palettes, invalid deformation input, morph
  targets, vertex colors and texture transforms.
- GPU integration tests (`tests/gpu_render.rs`) render headlessly and inspect pixels. They cover
  sky, lit vs unlit faces, shadows on vs off, contact shadows without acne, cascade coverage near
  and far, SSAO, bloom, the three tonemappers, FXAA, resizing, 3,600 draws, debug-line depth
  testing, HDRI IBL, glTF rendering, double-sided materials, point lights, non-sRGB targets,
  invalid input and NaN/garbage frame values. They share one device per test binary and skip
  when no adapter exists.
- `cargo run -p ember-renderer --example showcase --release -- out.png` renders the feature
  showcase. `--example generate_sample_assets` regenerates
  `projects/sandbox/assets/models/textured_crate.glb`, `rigged_arm.glb` and `morph_cube.glb`.

## Assets

- `projects/sandbox/assets/hdri/kloofendal_48d_partly_cloudy_puresky_1k.hdr`: CC0, from Poly
  Haven (see `LICENSE.txt` next to it).
- `projects/sandbox/assets/models/textured_crate.glb`, `rigged_arm.glb` and `morph_cube.glb`:
  generated by the engine (see `LICENSE.txt` next to them).

## Known limitations

- Transparent surfaces are sorted per draw (not per triangle), so intersecting or
  self-overlapping transparent meshes can show order artifacts. Only `TEXCOORD_0` is
  supported (also as the target of `KHR_texture_transform`).
- Skinning is linear blend skinning with four influences per vertex (no dual quaternions), so
  strongly twisted joints lose volume and vertices blended between a mirrored and an
  unmirrored joint pinch. Morph-target tangent deltas are ignored (tangents are
  re-orthogonalized against the morphed normal in the fragment shader). Morph deltas are stored
  densely (every target for every vertex). Only `COLOR_0` is used.
- Each glTF primitive of a skinned node is its own draw: the palette is built once per entity,
  but culling bounds are computed per primitive.
- One texture sampler (repeat, trilinear, 8× anisotropic) is used for every material texture.
- Point lights are unshadowed. When more than 64 are visible, the 64 nearest are kept.
