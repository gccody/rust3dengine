# ember-renderer: architecture and render graph

`crates/ember-renderer` is Ember's wgpu renderer. It is deliberately decoupled from the ECS and
from every other Ember crate. Each frame the runtime or editor extracts what it needs into a
plain [`FrameDesc`] and calls `Renderer::render`. The renderer keeps no scene state between
frames apart from GPU resources (meshes, textures, environment).

```
runtime / editor ──► FrameDesc { camera, sun, directional_lights, point_lights, spot_lights,
                                draws, debug_lines, debug_triangles, settings, joint_matrices,
                                morph_weights, debug_view, delta_time, particle_batches,
                                particles, reflection_probes, irradiance_volumes, area_lights }
                          │
                          ▼
                Renderer::render(ctx, &frame, &target_view, w, h)
                          │  (one CommandEncoder, one queue.submit per call)
                          ▼
   (probe atlas copies) → sun cascades + local shadow atlas → depth/normal prepass (→ MSAA
   resolve) → SSAO input + SSAO + bilateral blur (→ linear depth → volumetric fog inject + integrate)
   → forward PBR + area lights + irradiance volumes + reflections + outlines + sky
   (→ reflection history, with volumetric fog) + fog + transparents (MSAA) → particles (MSAA,
   then resolve) (→ reflection history, without) → eye adaptation → bloom chain → depth of field (tiles,
   dilate, gather) → tonemap + grading + LUT
   (→ FXAA) → wireframe overlay + debug lines → target view
```

## Public API

| Item | Purpose |
|------|---------|
| `GpuContext` (derefs to `GpuHandles { instance, adapter, device, queue }`) | `new_headless()`, `new_for_surface(instance, &surface)`, `from_parts(..)`, `create_instance()`; clones share one owner, see *Device lifecycle* |
| `WindowSurface` | Owns `wgpu::Surface<'static>` plus its configuration: `new(ctx, surface, w, h, vsync)`, `resize`, `set_vsync`, `acquire() -> Option<SurfaceFrame>`, `present`, `format()` |
| `Renderer::new(ctx, output_format)` | Builds the pipelines, the BRDF LUT and the procedural sky environment |
| `create_mesh` / `try_create_mesh` / `destroy_mesh` / `mesh_bounds` | `MeshData` → `MeshHandle` (generational, `Copy + Eq + Hash`) |
| `create_texture_from_bytes` / `create_texture_rgba8` / `destroy_texture` / `texture_size` | PNG/JPEG or raw RGBA8 → `TextureHandle` with a full mip chain generated on the GPU. `srgb` selects color or data sampling |
| `create_texture_from_bytes_with` / `create_texture_image_with` | The same with `TextureOptions { srgb, max_size, mipmaps }`: larger images are downscaled on the CPU first (`texture_options::fit_image`, in linear light with premultiplied alpha for color), mipmaps can be turned off (see *Import settings*) |
| `import_gltf(ctx, bytes, loader)` | glTF/GLB → `ImportedModel { nodes, meshes, textures, skins, animations }`. External URIs go through `loader` |
| `set_environment_hdr(ctx, Option<&[u8]>)` | Radiance `.hdr` panorama → IBL. `None` restores the procedural sky. `_with_options` adds sun clamping (`EnvironmentOptions::max_radiance`) |
| `filter_environment(ctx, image, options)` / `set_filtered_environment(env)` | Filter a panorama into a `FilteredEnvironment` without using it; switch to one filtered earlier (here or by an `EnvironmentFilter` on another thread) without GPU work |
| `render(ctx, frame, view, w, h)` | Renders into any `w`×`h` view of `output_format` |
| `DrawItem::deform`, `FrameDesc::{joint_matrices, morph_weights}` | Skinning palettes and morph-target weights of deformed draws (see *Skinning and morph targets*) |
| `render_with_format(..)` | The same, for a target with another color format (pipelines are created on first use) |
| `render_to_rgba(ctx, frame, w, h)` | Offscreen render and readback: tightly packed sRGB RGBA8 |
| `frame_stats()` | `FrameStats { draw_calls, triangles, gpu_passes, gpu_details, gpu_draws, … }` of the last frame (see *Frame statistics*) |
| `set_facing_culling(bool)` | Single-sided draws of meshes made mostly of axis-aligned faces skip the directions facing away from the camera: on by default; off draws whole meshes (same image; see *Batching*) |
| `set_slim_vertex_streams(bool)` | Prepass and shadow draws of opaque rigid meshes read the 20-byte slim vertex stream: on by default; off draws the same image from the whole vertex (see *Batching* under the frame steps) |
| `set_draw_timing(bool)` / `request_draw_timing()` | Per-draw GPU timings of the forward draws: off by default (see *Frame statistics*) |
| `set_gpu_timing(GpuTiming)` / `request_gpu_timing()` / `gpu_timing_active()` | GPU pass timing: off by default, on while asked for (see *Frame statistics*) |
| `set_color_lut(ctx, Option<&ColorLut>)` | The 3D LUT of the color grading (`ColorLut::from_cube`, `from_strip_image`, `from_file_bytes`, `identity`; `with_input(LutInput::AcesCct)` makes it an HDR LUT, see *Color grading*) |
| `FrameDesc::{sun, directional_lights, point_lights, spot_lights}` | Lights (see *Lights and shadows*) |
| `FrameDesc::debug_view` | `DebugView` of this call (see *Debug views*); `DebugView::{ALL, name, from_name}` |
| `FrameDesc::delta_time` | Seconds since the last frame of the view (eye adaptation; 0 adapts instantly) |
| `CameraDesc::{ortho_half_height, exposure_compensation, grading}` | Orthographic projection and per-camera post overrides; `CameraDesc::orthographic(..)` |
| `MaterialParams::{uv_transform, sampler, texture_samplers}` | Material-wide UV tiling/offset/rotation and `SamplerOptions { filter, wrap_u, wrap_v }`; `texture_samplers[slot]` overrides the sampler of one texture (base colour, metallic-roughness, normal, occlusion, emissive; glTF imports fill it from the model) |
| `MaterialParams::atlas` / `TextureAtlas { columns, rows, inset }` | The textures are an atlas of equal cells that mesh UVs address cell by cell: `TextureAtlas::uv(column, row, local)` = cell × 1024 + `local`, and the shader repeats the cell's texture (without its `inset` margin) over `local`, so one greedy-meshed voxel face shows a block texture per block. Sampled with the gradients of the unwrapped `local`, so repeat seams keep their mip level, and the footprint is capped at the mip level where the margin is half a texel, so far, dense repeats never blend in neighbouring cells. At most 64 cells a side and 1023 repeats a quad (f32 precision; half a repeat outside a quad, where multisampled edge pixels interpolate, still reads its cell); the UV transforms do not apply. Scene materials: `Material::atlas` |
| `texture_mip_levels(texture)` | Mip levels of an uploaded texture (`None` for unknown handles) |
| `FrameDesc::{particle_batches, particles}` | Camera-facing particle billboards (see *Particles*): `ParticleInstance` slices grouped by `ParticleBatch` (texture, flipbook grid, `ParticleBlendMode`) |
| `drawn_particle_count()` | Particles drawn by the last frame after culling |
| `FrameDesc::{trail_batches, trail_strips, trail_points}` | Particle trails and ribbons as camera-facing strips (see *Particles*): `TrailPoint { position, width, color, u }` slices, `TrailStrip { first, count }` ranges of them (head first) and `TrailBatch` ranges of strips sharing a texture, blend mode, soft distance and lit amount |
| `drawn_trail_vertex_count()` | Trail strip vertices drawn by the last frame after culling |
| `trails::{expand_strip, expand_strip_with, strip_indices, Facing}` | The CPU strip expansion the trail pass uses (testable without a GPU; `expand_strip_with` hands each vertex pair to a closure) |
| `ParticleBatch::{soft_distance, lit}` | Soft-particle depth fade distance and scene-lighting amount of a batch (see *Particles*) |
| `MaterialParams::stylized` | `StylizedShading`: toon bands, hard highlight, rim light, outline (see *Stylised materials*) |
| `CameraDesc::depth_of_field`, `RenderSettings::depth_of_field` | `DepthOfFieldSettings { enabled, focus_distance, f_stop, max_blur, quality }` (see *Depth of field*) |
| `capture_reflection_probe(ctx, frame, position, resolution)` / `destroy_reflection_probe` / `reflection_probe_count` / `is_reflection_probe` / `reflection_probe_memory` | Render the scene of `frame` around `position` into a prefiltered cubemap → `ProbeHandle`; GPU bytes held by probes and their atlas (see *Reflection probes*) |
| `depth_of_field_allocated()` | Whether the depth-of-field targets exist (they are created on first use) |
| `FrameDesc::reflection_probes` | `ReflectionProbeDesc` volumes of this frame (box transform, capture position, box projection, blend distance, intensity, priority) |
| `custom_shader::compile(source)` → `CompiledShader`; `create_custom_shader(ctx, &compiled)` / `destroy_custom_shader` / `custom_shader_error` / `custom_shader_info` / `custom_shader_ready` / `custom_shader_builds_pending` / `wait_for_custom_shaders` / `shader_textures_supported`; `MaterialParams::custom` | Validated user WGSL hooks (`vertex`, `surface`, `light`) with declared parameters and textures; `custom_shader::PRESETS` are the five built-in looks (see *Custom material shaders*) |
| `FrameDesc::{decals, time}`, `DecalDesc`, `MAX_DECALS`, `drawn_decal_count()` | Projected box decals of this frame (see *Decals*); `time` is the clock custom shaders read |
| `create_irradiance_volume(ctx, &IrradianceVolumeData)` / `destroy_irradiance_volume` / `is_irradiance_volume` / `irradiance_volume_counts` / `irradiance_volume_count` / `irradiance_volume_memory` | Upload a baked probe grid → `IrradianceVolumeHandle` (see *Indirect, area and volumetric lighting*) |
| `start_irradiance_bake(..)` / `step_irradiance_bake(ctx, frame, max_probes)` / `step_irradiance_bake_faces(ctx, frame, max_faces)` / `irradiance_bake_progress` / `irradiance_bake_faces_done` / `is_baking_irradiance` / `cancel_irradiance_bake` | Bake a volume over many calls without waiting on the GPU; `BakeStatus::Finished` carries the `IrradianceVolumeData` (`to_bytes` / `from_bytes`: the `.irradiance` file format) |
| `relight_irradiance_volumes(ctx, frame, &[IrradianceRelightRequest], delta_time, blend_time)` / `irradiance_volume_settling` / `read_irradiance_volume` | Dynamic GI: capture each probe's surfaces once, then relight uploaded volumes from them on the GPU and blend the result in (see *Indirect, area and volumetric lighting*, *Dynamic volumes*); read a volume back (tools, tests) |
| `take_irradiance_bake_surfaces` / `upload_irradiance_surfaces(ctx, &request, &IrradianceSurfaceData)` / `read_irradiance_surfaces` | The surface captures a bake with `IrradianceBakeSettings::surfaces` saved (`to_bytes` / `from_bytes`: the `.surfaces` file format); fill a dynamic volume's cache from them so it relights at once (`Ok(false)` when they no longer fit it); read a cache back (tools, tests) |
| `FrameDesc::{irradiance_volumes, area_lights}` | `IrradianceVolumeDesc` volumes (box transform, handle, blend distance, intensity, priority, normal bias) and `AreaLightDesc` rectangles and discs of this frame |
| `RenderSettings::{volumetric_fog, ssr}` | `VolumetricFogSettings` and `ScreenSpaceReflectionSettings`, both off by default; `screen_effects_memory()` reports what they allocated |

The CPU building blocks are public and usable without a GPU: `mesh` (generators, tangent and
normal generation, `Aabb`, skin and morph-target data), `gltf_import::parse_gltf` /
`parse_gltf_with_options` (skip texture decoding for CPU-only consumers; `ParseOptions::processing`
applies `mesh_process`), `mesh_process` (crease-angle normals, mesh optimisation, simplification
and generated levels of detail), `geometry_cache` (keyed binary entries of processed geometry,
no I/O), `texture_options` (texture size fitting), `image_data`
(PNG/JPEG/HDR decoding, `ProceduralSky`), `shadow` (cascade math), `math::Frustum`,
`glb::GlbBuilder` (a small glTF writer with skins, morph targets and animations), `samples`
(procedural sample assets, including the rigged arm, the morph cube, the `_LOD<n>` rock and a
smoke flipbook), `particles` (instance and batch types, flipbook rects, sorting), `color`
(black-body temperature, white balance, photometric conversions) and `lut` (`.cube` and PNG
strip parsing).

### Conventions

- Right-handed world, +Y up, counter-clockwise front faces, camera looks down -Z (glTF
  conventions).
- Reversed-Z perspective projection: near maps to depth 1, far maps to 0. The depth buffer is
  `Depth32Float`, cleared to 0, and tested with `Greater`/`GreaterEqual`. Orthographic cameras
  may use a negative near plane (the editor's ortho views keep the eye at the orbit position and
  draw what lies behind it); the first shadow cascade then reaches back to the shadow distance.
- UV origin is the top-left. `tangent.w` is the bitangent sign, and the bitangent points toward
  image-up (OpenGL/glTF normal maps).
- All colors in `MaterialParams`, lights and settings are linear. `srgb_to_linear` converts UI
  colors.
- Light units (scene-referred, "physical-ish"): `DirectionalLightDesc::intensity` is an
  illuminance `E`; a white Lambertian surface facing the light reflects radiance `E / π`.
  Point and spot `intensity` is a luminous intensity `I` (candela-like): the illuminance at
  distance `d` is `I / d²` times a smooth window reaching zero at `range`
  (`(1 − (d/range)⁴)²`). A spot light's `I` is its on-axis intensity, so narrowing the cone does
  not brighten it (use `color::spot_intensity_from_lumens` for a constant flux). See
  [Light units and exposure](#light-units-and-exposure) for what the numbers mean physically.
- Color temperature: `color::kelvin_to_linear_rgb(k)` is the black-body color (Planckian
  locus, normalized to luminance 1), multiplied into a light's color by the runtime.

## Per-frame data flow

1. **Extraction (CPU).** For every `DrawItem` with a live mesh, the renderer writes one `GpuDraw`
   (256 bytes: model matrix, normal matrix, material factors, stylised shading, deformation
   ranges) into a
   growable **storage buffer**. Material factors travel with the draw, so scripts can change
   colors every frame without material objects. Draws are frustum-culled with their world AABB
   (for deformed draws, the deformed bounds; see *Skinning and morph targets*).
   A host that keeps its draw list between frames says which draws changed
   (`FrameDesc::draw_changes`, a `DrawChanges`: this list's revision, the revision it derives
   from, how many leading draws it kept and which of those changed; removed draws become
   draws of `MeshHandle::NONE`, which are skipped, so one removal changes one draw). When the renderer's last
   prepared frame was that base, it prepares only the changed and new draws (plus deformed and
   custom-shaded ones, every frame) and uploads only their part of the draw buffer; the rest
   keep their `GpuDraw`, bounds, sort keys and shadow-cache hashes. When no draw was prepared
   again and the view (matrices, debug view) is the last one, the culled lists, batches and the
   cascades' caster lists stand as well. When the view is the last one and at most a quarter of
   the draws were prepared again (a spawn, a hidden prop, the skinned characters of a level),
   the lists are patched: each changed draw is found in the sorted lists by binary search from
   what it was prepared as and removed, culled again and merged back in, and each cascade whose
   projection did not change patches its caster list and its content hash (an
   order-independent sum over the casters' hashes, so removing and adding casters updates it)
   the same way; the batches are then rebuilt from the sorted lists. The shadow casters do not
   depend on the view, so they are patched whenever the prepared draws are kept, for a moving
   camera and capture faces too; each cascade and each local light's shadow view (kept for 30
   frames after its last use) remembers the casters' generation it was culled from and is
   patched with the casters that changed since, or stands when none did. In a level of 20,000
   boxes a frame that spawns, despawns or hides one costs 0.18–0.28 ms of CPU instead of
   1.4 ms (culling 0.72 → 0.04–0.09 ms, cascade caster lists 0.59 → 0.08 ms;
   `layout_change_cost` in `crates/ember-runtime/tests/render_reuse.rs`).
   `Renderer::draws_culled` counts the draws culled. A probe capture, a destroyed mesh or
   texture, or a frame without the hint prepares every draw again.
2. **Batching.** Visible opaque and masked draws are sorted by `(double_sided, mirrored, masked, deformed, material, mesh)` and merged into
   instanced `draw_indexed` calls. The vertex shader reads `instance_indices[instance_index]` to
   find its `GpuDraw`, so one call draws any number of instances that share a mesh and texture
   set, even when their colors and transforms differ. Each shadow cascade builds its own culled,
   mesh-sorted list in the same index buffer. 3,600 draws render in about 3 ms (RTX 3080,
   including readback). Draws whose transform has a negative determinant (mirrored scale)
   use pipeline variants with clockwise front faces, so culling and `front_facing` stay
   correct. In shadow passes, closed meshes (every edge shared by exactly two triangles) cull
   the faces turned towards the light: the silhouette is the same, half the triangles are
   rasterized and lit faces cannot shadow themselves. Open meshes, cut-out and custom-shaded
   casters render both faces, so a single-sided plane still casts from either side. A draw
   with `DrawItem::single_sided_shadows` (and a single-sided, opaque material) instead culls
   its back faces in the shadow passes, as Godot's default "on" shadow mode does: a plane
   facing away from the light lets it through. It reuses the closed-mesh pipelines with the
   winding flipped, so it costs no pipeline and no pass.
   Rigid meshes share **pooled vertex and index buffers** (`mesh_pool`): each takes a range of a
   page and draws with a base vertex and a first index, so consecutive draws of one page bind
   its buffers once per pass instead of twice per draw. A level is mostly unique meshes that
   instancing cannot merge (Godot's TPS demo: 1,150 meshes, 3,400 draws a frame), and wgpu
   validates every recorded command when the frame is finished, so the bindings had cost as
   much as the draws (submit 1.7 -> 0.7 ms). Pages start at 65,536 vertices (4 MiB) and each
   new one doubles the last up to 2²⁰ vertices; a larger mesh gets a page of its own. Freed
   ranges are reused (first fit, neighbours merged) and an emptied page is released unless it
   is the newest. Creating a pooled mesh writes through the queue, so it calls the queue gate
   (see *Preparing and recording separately*). Deformed meshes keep their own buffers: their
   skin stream and morph deltas are indexed from vertex 0.
   Rigid meshes also upload a **slim vertex stream** (`SlimVertex`, 20 bytes: the position as
   `Float32x3` and the normal as `Snorm16x4`) next to the whole vertex (64 bytes), at the same
   vertex positions of the page. The depth prepass and the shadow casters of opaque rigid
   draws with the built-in shader read it (`vs_prepass_slim`, `vs_shadow_slim`); masked
   materials (which sample the base color), fading draws (masked), deformed meshes and custom
   shaders (whose `vertex` hook sees every attribute) keep the whole vertex, in the same passes.
   Those passes draw every visible mesh again and need only where a vertex is and which way it
   faces, so they fetched mostly attributes they threw away. The position is copied exactly
   and transformed with the same expression as `vs_main` (`@invariant`), so the forward pass
   meets the prepass depth bit for bit. Strata on an RTX 3080: depth prepass 0.197 -> 0.174
   ms standing, 0.300 -> 0.273 ms flying (the shadow passes there are not bound by vertex
   fetch and did not change); it costs 20 more bytes of video memory per rigid vertex.
   `Renderer::set_slim_vertex_streams(false)` draws from the whole vertex instead (for
   comparisons; `tests/slim_streams.rs` checks both give the same image) and
   `FrameStats::slim_draw_calls` counts the draws that read the slim stream.
   Rigid meshes made mostly of **axis-aligned faces** (at least half of 64 or more
   triangles: voxel terrain, buildings, crates) are uploaded with their triangles sorted into
   **facing groups** (`facing.rs`): -Y, +X, +Z, +Y, other, -Z, -X, with the outermost plane of
   each direction. A single-sided draw of one instance of such a mesh, in the depth prepass
   and the opaque forward pass, moves the camera into the mesh's space (the inverse of its
   transform) and draws only the groups the camera is in front of, as at most four index
   ranges (one or two from above, thanks to the order). A face is back facing when the camera
   is behind its plane, and a group is left out only when the camera is behind every plane in
   it, so the left-out triangles are exactly ones the rasterizer would have culled after
   running the vertex shader on them; the image is the same pixel for pixel
   (`tests/facing.rs`, mirrored transforms included). Shadow passes, double-sided materials,
   deformed meshes, instanced batches and orthographic cameras draw everything. On Strata
   (RTX 3080) it leaves out 27 % of the triangles standing and 24 % flying: GPU 0.757 -> 0.707
   ms and 1.407 -> 1.365 ms, at the price of 50 % more draw calls (758 -> 1,152; the frame
   still got faster); on an Apple M1 at 1080p, 17.9 -> 16.5 ms a frame (GPU 16.7 -> 15.7 ms),
   where the slim vertex stream saves another 10 % of GPU time (17.5 -> 15.7 ms). Measure
   both on any machine with `cargo test --release -p ember-runtime --test voxel
   render_cost -- --ignored --nocapture` (offscreen, no window).
   `Renderer::set_facing_culling(false)` draws whole meshes;
   `FrameStats::facing_culled_triangles` counts what was left out.
3. **Uniforms.** A dynamic-offset uniform buffer holds 69 view slots: the camera, one slot per
   cascade and one per local shadow atlas tile. Other uniform blocks are lights (sun, cascades,
   4 extra directional lights, 128 local lights, 64 shadow tiles; ~15 KiB), fog, SSAO, bloom,
   eye adaptation, tonemap/grading and sky.
4. **Material bind groups.** Each distinct combination of the 5 material textures, their
   samplers and the texture transforms gets one cached bind group (textures, one sampler per
   texture and a
   160-byte uniform with the five final UV matrices: each slot's `KHR_texture_transform`
   followed by the material-wide transform). Missing textures use 1×1 defaults (white, or flat
   normal for the normal map), so the shader has no branches for them. Samplers are cached per
   `SamplerOptions` (linear trilinear 8× anisotropic or nearest; repeat, clamp or mirror per
   axis), so a per-texture sampler costs nothing per draw: the key packs the five slot samplers
   into one word, and materials with the same samplers share them. Each slot uses
   `texture_samplers[slot]` when set, else the material's `sampler`.

## Passes

| # | Pass | Target(s) | Notes |
|---|------|-----------|-------|
| 1 | Shadow cascades (1–4) | `Depth16Unorm` 2D array, `resolution²` per layer | Primary sun only. Shadow maps are 16-bit (like Godot's default): half the bandwidth of 32-bit depth, which is most of their cost, and ample precision for the biases used (a cascade's depth range over 65536 steps is far below its texel size). Depth-only, slope-scaled bias; closed meshes render only their faces turned away from the light, open ones both faces (single-sided planes still cast shadows). Cascades are fitted with bounding spheres of practical-split frustum slices (boxes for orthographic cameras), so their size does not change when the camera rotates. Centers are snapped to whole texels in light space, which stops shimmering. Depth range extends toward the light to include off-screen casters |
| 1b | Local shadow atlas | `Depth16Unorm`, `local_atlas_resolution²`, allocated on first use | One pass; every tile is a viewport. Spot lights: one perspective tile; point lights: six 90°+ tiles (cube faces); area lights: one 150° tile per emitting face and segment, sized by the light's screen coverage. Casters are culled by the light sphere and the tile frustum (see *Lights and shadows*) |
| 2 | Depth + normal prepass | Reversed-Z depth, `Rgb10a2Unorm` target: view-space normal octahedron-encoded in RG, the draw's decal layers (8 bits) in B (`normal_pack.wgsl`; multisampled with MSAA; ten bits per axis are plenty for SSAO and decals at half the bandwidth of half floats) | Same vertex shader as the main pass (`@invariant` position) |
| 2b | MSAA resolve | Single-sample depth + normals | Only with MSAA: a fullscreen pass keeps each pixel's nearest sample (and its normal) for SSAO, the blur, debug lines and the wireframe overlay (hardware depth resolve is not portable). When outlines are drawn, the depth is resolved again after the forward pass, so their hulls reach depth of field and the debug lines |
| 3a | SSAO input | `Rgba16Float`, half resolution | Packs the normal and linear view depth of the top-left full-resolution pixel of each 2×2 block into one texel. The occlusion spiral and both blurs read this instead of the full-resolution depth and normal targets: one small fetch per tap from a texture a quarter the size (it stays in cache), and depth is unprojected once per pixel instead of once per tap |
| 3 | SSAO | `R8Unorm` raw, half resolution | Computed at half resolution from the packed input (a quarter of the full-resolution cost, as in most engines). 4–32 samples (default 16) on a golden-angle spiral inside the screen projection of a view-space sphere of `radius`, rotated per pixel by interleaved gradient noise. Each sample is the visible surface point there; it occludes by the sine of its elevation above the receiver's tangent plane (normal-aware, flat surfaces never self-occlude) with a range falloff. Calibrated so a 90° crease reads ≈ 0.5; `intensity` is an exponent |
| 3b | SSAO blur | `R8Unorm` half then full resolution | Separable 7-tap bilateral Gaussian (horizontal at half resolution, then vertical writing full resolution) weighted by linear-depth and normal similarity (taps from the packed input, the vertical pass's centre from the full-resolution targets), so noise disappears and the half-resolution term is upsampled without bleeding across silhouettes or creases. A packed texel holds the top-left pixel of its 2×2 block, so a pixel in a block's right column blurs the next block's column when its depth is closer (otherwise a silhouette between them would reject every tap). With SSAO disabled the target is cleared to 1 |
| 3c | Screen-space GI | Half-resolution storage buffers (RGBA16F packed in two words), then a full-resolution `Rgba16Float` storage texture; allocated on first use | Only when `ssgi` is enabled: trace, temporal accumulation, two à-trous denoise passes and a depth-guided upsample, all compute, after the linear depth pass. Replaces passes 3a-3b: the result takes the SSAO target's binding (see *Indirect, area and volumetric lighting*) |
| 4 | Forward PBR + fog + sky + transparents | `Rgba16Float` HDR (multisampled with MSAA, resolved at the end), depth loaded from the prepass | Cook-Torrance GGX, height-correlated Smith visibility, Schlick Fresnel, Lambert diffuse. Sun with 16-tap Poisson PCF over blended cascades; up to 4 extra directional lights; up to 64 point + 64 spot lights in one loop (spot cone `saturate(cos θ · scale + offset)²`), atlas shadows with 16-tap PCF clamped to the tile. Both filters stop after five taps (the four outermost and one at the centre) when those agree, so only penumbra fragments pay for all sixteen; the centre tap keeps the shadows of casters narrower than the kernel. Split-sum IBL with multiple-scattering energy compensation (Fdez-Agüera), environment rotated and tinted; inside reflection probe volumes the probes replace the sky (see *Reflection probes*). SSAO and occlusion textures affect ambient and IBL light plus specular occlusion; `direct_lighting_strength` of the SSAO also darkens direct light. Fog is applied per fragment (see *Fog*). Toon and rim shading are part of this shader; outline hulls are drawn right after the opaque batches (see *Stylised materials*). The sky is a fullscreen triangle at depth 0 with the same rotation, tint and (height-integrated) fog. Alpha-blended draws follow in the same pass (see *Transparency*). With screen-space reflections and volumetric fog both on, the pass is split after the sky: the reflection history is taken there, before the fog (see *Indirect, area and volumetric lighting*) |
| 4a | Particles and trails | `Rgba16Float` HDR (multisampled with MSAA, then resolved), scene depth as a load/store attachment (never written: the pipelines have depth writes off) | A fullscreen pass first copies the scene depth into an `R32Float` image (each pixel's farthest sample with MSAA) for the soft fade, so the particle pass never samples its own depth attachment. Billboards and trail strips then draw in one pass, interleaved back to front. With MSAA they draw into the multisampled colour before its resolve, so silhouettes in front of them stay anti-aliased (see *Particles*). Skipped when there are no particle or trail draws and in the overdraw view |
| 4b | Eye adaptation | Compute (one 16×16 workgroup) | Only when enabled: see *Eye adaptation* |
| 5 | Bloom | Half-resolution `Rgba16Float` mip chain (≤ 6 levels) | Prefilter: 13-tap downsample with Karis average, exposure (incl. eye adaptation) and soft-knee threshold. Downsample: 13-tap (Call of Duty: Advanced Warfare). Upsample: 9-tap tent, additive blend, each coarser level weighted by `BloomSettings::spread` (0.25–2; the tonemap divides the glow by the chain's total weight, so the spread changes the glow's size, not its amount). Tonemap adds the glow times `1 + lens dirt × dirt_intensity` (`Renderer::set_lens_dirt`, a texture stretched over the view; scene setting `bloom_lens_dirt`, `bloom.size`, `bloom.lens_dirt_intensity`) |
| 5b | Depth of field | `R16Float` near-blur tiles (1/16 size) ×2, full-resolution `Rgba16Float`; all allocated on first use | Only when the view's depth of field is enabled, the camera is perspective and the view is not a data debug view (see *Depth of field*). Three passes: near-field tile maximum, tile dilation, gather. Tonemapping then reads this image instead of the forward result; bloom is built from the sharp image |
| 6 | Tonemap + grading | Output format, or `Rgba8Unorm` when FXAA is on | See *Color grading*. sRGB is encoded in the shader for non-sRGB targets (`override ENCODE_SRGB`) |
| 6b | FXAA | Output format | Runs on the sRGB-encoded image. It decodes to linear when the target is an sRGB format |
| 7 | Wireframe overlay + debug lines | Output format + scene depth | Wireframe view only: every drawn mesh's unique edges as a `LineList` (orange, alpha-blended, depth-tested against the scene, pulled 0.2 % towards the camera). Then debug triangles (`FrameDesc::debug_triangles`: translucent fills such as the editor's navmesh, alpha-blended and depth-tested with `GreaterEqual`, no depth write), then debug lines: lines with `depth_test` are drawn first with `GreaterEqual` against the scene depth, overlay lines follow |
| 8 | Render-scale resample | Output format | Only for live frames with a render scale other than 1 (`Renderer::set_render_scale`, 0.25-2.0; scripts: `display.set_render_scale`): passes 1-7 render at the scaled size into an intermediate texture of the output format, which one fullscreen pass resamples into the target, Catmull-Rom in nine bilinear taps when upscaling, one bilinear tap when downscaling (a 2x2 box at 2.0). The HUD is drawn after it at the target's resolution; depth-tested world-space UI maps its pixels onto the scaled depth buffer. `prepare`/`record` only: screenshots, probe captures and bakes are never scaled. Measured on the TPS demo level at 2560x1440 (RTX 3080, GPU time per frame, 10th percentile of 100 frames, release): 0.5 → 1.7-2.3 ms, 0.75 → 2.4 ms, 1.0 → 3.4-5.6 ms (the GPU's clocks vary run to run), 1.5 → 5.9 ms, 2.0 → 9.1 ms |

### Lights and shadows

- **Directional lights.** `FrameDesc::sun` is the primary light and the only one with cascaded
  shadows; `FrameDesc::directional_lights` adds up to `MAX_DIRECTIONAL_LIGHTS` (4) unshadowed
  ones (e.g. a cool fill or a rim light). The runtime makes the first shadow-casting
  directional light (entity order) the primary.
- **Point and spot lights.** Lights whose influence sphere (a tight cone sphere for spots)
  misses the view frustum are culled; at most 64 of each kind are shaded, nearest first.
  Spot cones fall off smoothly between `inner_angle` and `outer_angle` (radians from the axis,
  outer ≤ 89°).
- **Local shadow budget.** Lights with `cast_shadows` compete for the shadow atlas each frame.
  They are ranked by importance = `luminance(color × intensity) / (1 + d²)`, `d` being the
  distance from the camera to the light's influence sphere (0 inside it), ties in submission
  order. In that order a spot light takes one tile, a point light six and a shadowed area
  light one per emitting face (see *Area lights*), until
  `ShadowSettings::max_local_shadows` lights (default 8, at most 32) are shadowed, 64 tiles
  are used or the atlas is full; a spot light may still take a tile a point light could not.
  The rest are shaded unshadowed. The atlas is allocated the first time a shadowed light is
  visible (4096² `Depth16Unorm` = 32 MiB by default) and released when local shadows are
  disabled.
- **Tile sizes.** A torch across the hall covers a few dozen pixels, the lamp the camera stands
  under the whole screen, so tiles come in three sizes: `local_tile_resolution` (default 512)
  and its half and quarter (never below 64). A light gets the smallest size with at least as
  many texels as its influence sphere covers pixels on screen (its projected diameter; any
  size inside the sphere). Sizes have hysteresis: a light keeps last frame's size until its
  coverage leaves that size's range by a quarter of a size step (×2^0.25), so a camera
  hovering at a boundary does not make the shadow switch resolution every frame. When the
  atlas cannot hold a light's size any more, it takes a smaller one, and only when even the
  smallest does not fit is it unshadowed. Tiles are placed in a quadtree on a grid of the
  smallest size (`shadow_atlas.rs`): free aligned blocks are searched in Morton order and new
  tiles are placed largest first, so any set of tiles whose area fits the atlas fits.
  `FrameStats::local_shadow_tiles` lists each tile's size and whether it was rendered this
  frame. In `projects/tps_demo` (a large lit level) the frame and GPU shadow times are
  unchanged against equal-size tiles (benchmark 2.010 ms before, 2.014 ms after; GPU shadows
  0.187 → 0.185 ms; sandbox GPU shadows 0.051 → 0.052 ms).
- **Reused shadow tiles.** A local light's shadow does not depend on the camera, and in most
  frames nothing in its range moves, so each tile remembers what it was rendered from: its
  view-projection and a hash of the casters it saw (mesh and generation, transform, and for
  cut-out casters their material and alpha). A tile whose light and casters are unchanged keeps
  its depth; the atlas pass loads the atlas, resets only the changed tiles to the far depth (a
  depth-only triangle in the tile viewport) and renders them again, and is skipped when no tile
  changed. Lights keep their tiles while their view and tile size are unchanged, even when
  importance reorders them (a light that moved or changed size takes free tiles, and small
  tiles fill the holes left between the ones that stayed; an atlas too fragmented for a light
  is packed again from empty). Rendering a tile forgets the cached tiles it overlaps. Skinned or morphed casters and casters with a custom shader make a tile
  render every frame (their depth can change while the draw does not). A five-torch dungeon
  (`projects/brackeys3d`) went from 30 cube faces per frame to none once the level settled.
- **Reused cascades.** The sun's cascades follow the camera, but a still camera over a
  still scene (an editor viewport, a paused game, a cutscene's held shot) renders the same
  depth every frame. Each layer of the cascaded shadow map remembers the view-projection
  and the hash of the casters it was rendered from (as local tiles do), and a cascade whose
  projection and casters are unchanged keeps its depth; skinned, morphed or custom-shaded
  casters make it render every frame. `FrameStats::shadow_cascades_rendered` counts the
  cascades the last frame rendered, `Renderer::shadow_render_counts()` the cascades and
  tiles rendered since creation (captures included).
- **Shadows of captures.** Reflection probe captures and irradiance bakes render six 90°
  views from one point. Their sun cascades are *omnidirectional*: spheres of the split
  distances around the capture point, which all six faces share (the shader then picks the
  cascade by distance instead of view depth), with centres snapped to a world grid of a
  quarter of their radius (the radius grows to cover the snap) so neighbouring probes of a
  bake share the outer cascades. Local lights are chosen around the capture point instead
  of in each face's frustum, so every face keeps the tiles the first one rendered. The
  faces of one capture also prepare the frame's draws once and trust the shadow caches
  without hashing the casters again. A capture renders one set of cascades and each
  shadowed light's tiles once, not once per face.
- **Shadow filtering.** Tiles are widened by the PCF kernel so filtering never leaves a tile
  (point faces use a slightly wider than 90° field of view). Receivers are offset along the
  normal (`normal_bias` texels, growing at grazing angles) and towards the light (`depth_bias`
  texels), with the texel size computed from the distance along the tile's axis, so the bias
  scales correctly with the perspective projection.

### Light units and exposure

Ember light intensities are physical units scaled to a fixed reference, so scenes keep small
numbers (the default sun is 3) while every value has a physical meaning:

| Quantity | Ember unit | Physical |
|----------|------------|----------|
| Directional light `intensity` | 1 | 39,321.6 lux (illuminance) |
| Point / spot light `intensity` | 1 | 39,321.6 cd (luminous intensity) |
| Scene exposure `exposure_ev = 0` | – | a camera at EV100 15 (a sunny day) |
| Scene exposure `exposure_ev = +8` | – | EV100 7 (a lit interior) |

The factor is `1.2 × 2^15` (`lookdev::PHYSICAL_PER_UNIT`): at exposure 0 the renderer's
multiplier is 1, which is exactly the standard saturation-based exposure `1 / (1.2 × 2^EV100)`
at EV100 15 applied to physical lux and candela (`lookdev::{physical_from_intensity,
intensity_from_physical, ev100_of_exposure, exposure_of_ev100}`; a unit test checks the
calibration). The default sun of 3 is about 118,000 lux, a bright summer sun; a 100 W
incandescent bulb (~1,700 lm, ~135 cd) is about 0.0034.

Exposure is in stops everywhere: the scene's `environment.exposure_ev` (−16..16, +1 doubles
the brightness), the camera's `exposure_compensation` and `grading.exposure_compensation` add
to it, and `RenderSettings::exposure` receives the linear `2^EV`. Scenes written before
`exposure_ev` stored a linear multiplier (`exposure: 0.8`); loading such a scene folds it into
`exposure_ev = log2(0.8)` so it looks exactly the same (`EnvironmentSettings::
migrate_legacy_exposure`, logged once), and saving writes only `exposure_ev`. The editor shows
and takes light intensities in the units artists light with: a sun in **lux**, a point or spot
light in **lumens** (4π × candela, as a bare bulb; Unreal's convention, so a spot's cone does
not change its lumens) with the candela next to it, an area light in **lumens** (π × its
normal intensity per emitting face) with the luminance of its panel in nits next to it. The
Ember value is shown too, and the button on the row types Ember units instead (the
`ember_light_units` preference). Stored values stay Ember units, so scenes are unchanged.
The field accepts thousands separators and `k`/`M` suffixes (`1.5k`, `3M lm`). The exposure
slider shows the matching EV100.

New lights made in the editor (Create menu, Add Component) are sized for the scene's exposure
(`core::light_defaults`, also `lighting.new_light_intensity` over RPC): the camera renders an
illuminance of `3 × 2^-EV` like the default sun at 0 EV, so a new sun gets that and a new lamp
a fifth of it on what it lights (`intensity = 0.2 × 3 × 2^-EV × d²` for its distance `d`: the
2 m of a point light above the ground, the 3 m of a spot light, the 2.5 m of an area light, or
the distance to what a Create-menu spot or area light is aimed at), rounded to a readable
value in the inspector's unit. A lamp at the default sun's exposure is 1,000,000 lm; at an
interior exposure (+10 EV, camera EV100 5) about 1,000 lm, a household bulb like Unreal's and
Unity's default lamps. A fixed default looked right by day and blew the frame out in a night
or interior scene; half the key (the earlier share) made a torch in a small room a second sun.
The numbers are large at daylight exposures because they are physical: at camera EV100 13 a
real 800 lm bulb is invisible, as it is to a camera exposed for the street outside.

### IES profiles and cookies

A point or spot light can be shaped by an **IES profile** (`ember_renderer::ies::IesProfile`,
IES LM-63 type C files from 1986 to 2019; `TILT=INCLUDE` data is skipped; type A and B
photometry is rejected), and a spot light or the primary sun by a **cookie** image. Both are
layers of one texture array: `Renderer::set_light_textures(ctx, &[LightTexture])` (at most
`MAX_LIGHT_TEXTURES` = 32) appends them, 256 × 256 half-float layers, after the split-sum
and LTC tables in the array the lighting group already binds, so they cost no extra binding
(the forward shader is at WebGPU's 16 sampled textures). Lights refer to a layer by its index
(`LightTextureId`): `PointLightDesc::profile`, `SpotLightDesc::{profile, cookie}`,
`DirectionalLightDesc::cookie` (`SunCookie`: texture, world `size` of one repeat, `origin`
and `rotation`, which slide and turn it). An index past the set is dropped at upload, so a
light never samples a wrong layer.

- **Profiles** are stored as relative intensity over the vertical angle (x, 0–180° from the
  nadir) and horizontal angle (y, 0–360°), the file's symmetry filled in (0° only: round;
  0–90°: quadrants; 0–180° and 90–270°: bilateral), normalised to the file's peak. The
  light's intensity is therefore the peak intensity, and a profile only redistributes it
  (Unreal's default, without "use IES brightness"). Points aim the nadir along their local
  −Y, spots along their axis; local +X is the 0° horizontal angle. `cone_attenuation`
  multiplies the cone by the profile, so mesh lighting, lit particles, volumetric fog and
  irradiance relighting all follow it.
- **Spot cookies** are projected through the cone (the image fills the square around the
  outer angle; the light's +X is the image's right, +Y its top). **Sun cookies** repeat
  every `size` metres in the plane square to the sun, so a scrolling `origin` drifts cloud
  shadows. Cookies are sRGB colour times alpha: white passes, black blocks, colours tint.
  They are sampled without mipmaps (256² bilinear), fine for gobos and soft cloud masks;
  very fine repeating patterns seen from far away alias.

The runtime gathers the files of active lights (`light_textures::LightTextureCache`):
components `light_profile` (`ies`: an `.ies` path) on point and spot lights and
`light_cookie` (`texture`, `size`) on spot and directional lights. It reloads the set when
it or a file changes on disk; a file that fails is reported once (until it changes) and
its light renders unshaped. The editor adds them from **Add Component › Rendering** (*IES
Light Profile*, *Light Cookie*) with file pickers and a note saying which light they shape.

### Fog

`RenderSettings::fog` (`FogSettings`) applies analytically per fragment and to the sky:

- distance term (`mode`): linear `saturate((d − start) / (end − start))`, exponential
  `1 − exp(−density · max(d − start, 0))` or exponential squared
  `1 − exp(−(density · max(d − start, 0))²)`, with `d` the distance to the camera (the view
  depth for orthographic cameras);
- height term (`height_fog`): the optical depth of `height_density · exp(−height_falloff ·
  (y − height))` integrated along the view ray in closed form; transmittance multiplies;
- opacity = `min(1 − transmittance, max_opacity)`; the fog color is `color` blended by
  `sky_tint` towards the (rotated, tinted) environment radiance in the view direction, plus a
  Henyey-Greenstein glow (g = 0.7) around the primary sun scaled by `sun_scattering`;
- the sky receives the height fog integrated to infinity (so the horizon fogs and the zenith
  clears) plus `sky_amount` times the distance fog at infinity. Blended surfaces are fogged
  before premultiplication. A GPU test checks the analytic values at a known distance.

### Color grading

The tonemap pass, in order: chromatic aberration (red/blue HDR samples offset radially) →
exposure (`exposure × 2^(grading.exposure_compensation + camera.exposure_compensation)`, times
`2^−EV` with eye adaptation) + bloom → white balance (von Kries in LMS from a white point
shifted by `temperature`/`tint`, matrix built on the CPU, exact identity when neutral) →
contrast (log space around 0.18) → saturation → tonemapper (see below) → lift/gamma/gain
(`gain · (c + lift · (1 − c))`, then `c^(1/gamma)`, display-linear) → display 3D LUT on
sRGB-encoded values (`lut_strength` blend; an identity LUT is a no-op within 1/255, tested) → vignette
(corners darkened by `vignette_intensity`, falloff width `vignette_smoothness`) → film grain
(interleaved gradient noise animated per frame, strongest in mid-tones). LUTs come from `.cube`
files (sizes 2–65, `DOMAIN_MIN/MAX` honoured, values clamped to 0–1) or PNG/JPEG strips of
`size² × size` pixels (red along x, green along y, blue selecting the slice) and are stored as a
`Rgb10a2Unorm` 3D texture. `CameraDesc::grading` replaces the settings' grading for that view.

In the editor the LUT picker (Scene Settings › Colour Grading) offers only `.cube` files and
images whose size makes them a LUT strip (`size² × size`, read from the image header,
`gui::lut_files`). The lift/gamma/gain wheels respond gently near their centre (the puck's
offset is the square of its distance, so small moves make small shifts), Shift drags five
times finer, and each wheel has a luminance bar below it (drag sideways, Shift for fine,
double-click resets; double-clicking a wheel resets its colour).

A LUT has one of two inputs (`ColorLut::with_input`, scene setting
`environment.color_lut_input`):

| `LutInput` | Indexed by | Output | Where |
|------------|------------|--------|-------|
| `Display` (default) | the tone-mapped, graded sRGB-encoded colour (0–1) | sRGB-encoded colour | after lift/gamma/gain, as above. Look LUTs exported by most grading tools (and the PNG strips) are this kind |
| `AcesCct` | the scene-referred HDR colour (after exposure, white balance, contrast and saturation), converted from linear Rec.709 to ACES AP1 (Bradford) and encoded with the ACEScct log curve, which maps 0 to 0.073 and covers up to 222 in the 0–1 cube | the final sRGB-encoded display colour | replaces the tonemapper: the LUT is the whole HDR-to-display transform (a film emulation, a show LUT, or an ACES output transform baked by OpenColorIO). `lut_strength` blends it with the selected tonemapper's output. Lift/gamma/gain, vignette and grain still apply after it |

`lut::acescct_from_linear` and `linear_from_acescct` are the CPU encodings and
`ColorLut::apply` samples a LUT on the CPU; `tests/tonemapping.rs` renders a wall through an
ACES output transform baked into a 65³ ACEScct LUT and checks it against the built-in ACES
tonemapper (within 4/255) and the CPU reference (within 3/255), at full and half strength.

### Tonemappers

`Tonemapper::{Aces, AgX, HuePreserving, TonyMcMapface, None}` (scene setting
`environment.tonemapping`, `Tonemapping::{Aces, AgX, HuePreserving, TonyMcMapface, None}`):

| Tonemapper | Curve | Use |
|------------|-------|-----|
| `Aces` (default) | Stephen Hill's fitted ACES RRT+ODT, per channel | Filmic contrast. Bright saturated colours shift towards yellow/white (an orange emissive of 20 ends near-white) because every channel saturates on its own |
| `AgX` | AgX base with the punchy look | Neutral highlights; saturated colours desaturate gracefully instead of skewing in hue |
| `HuePreserving` | The ACES curve applied to the brightest channel, the colour scaled with it | Emissives, neon, fire and lasers keep their hue at any brightness; past a peak of 4 (exposed scene units) the colour blends at most half way towards white (`1 − e^−(peak−4)/64`) so extreme highlights still read as bright. Grey maps exactly like ACES |
| `TonyMcMapface` | Tomasz Stachowiak's 48³ LUT (Bevy's default), indexed by `c / (c + 1)` with trilinear filtering | Neutral, hue-stable highlights that roll off to white without the "Notorious Six" hue skews; matches Bevy renders (`projects/many_foxes` uses it). The LUT (`src/luts/tony_mc_mapface.rgb9e5`, 432 KiB of `Rgb9e5Ufloat` texels taken from Bevy's KTX2 copy) is MIT-licensed (`src/luts/LICENSE-tony-mc-mapface`), uploaded the first time the tonemapper is selected, and costs one 3D texture fetch per pixel (tone map pass 0.025 ms against AgX's 0.026 ms at 1280×720) |
| `None` | Clamp | Unlit or UI-like looks, debugging |

`color::hue_preserving_tonemap` and `color::aces_fitted` are CPU twins of the shader
functions; a GPU test (`tests/tonemapping.rs`) renders an orange (20, 5, 0.5) emissive wall
under ACES and hue-preserving tonemapping and checks the shader against the CPU reference;
`color::tony_mc_mapface` is the CPU twin of the LUT lookup and is checked the same way.
The editor's Tone Mapping section explains the trade-off next to the menu.

### Eye adaptation

With `auto_exposure.enabled`, a compute pass meters the resolved HDR image on a 64×64 grid
(center weighted 4:1) into a 64-bin histogram of `log2(luminance / 0.18)` (−16..16 EV, with
per-bin EV sums so the mean is exact), averages the bins between `low_percent` and
`high_percent` and moves the stored EV towards it with `1 − exp(−dt · speed)` (`speed_up`
when the scene got brighter, `speed_down` otherwise). The fixed exposure (manual exposure
and compensations) works as a compensation on top of the metered one, and the EV is clamped
so that the camera's resulting exposure stays within `min_ev..=max_ev` stops of the
reference (`renderer::AutoExposureSettings`); Ember's scenes store these limits as absolute
camera EV100 (`auto_exposure.min_ev100`/`max_ev100`, 15 a sunny day; scenes saved with the
older relative `min_ev`/`max_ev` are converted to the same camera exposures on load). A
night stays a night because its limits sit near its own exposure: the sky presets set
`AutoExposureSettings::around` their exposure (two stops either way), and so does turning
auto exposure on in the editor while the limits are the defaults. The EV lives in a storage
buffer that bloom and tonemap read, so eye adaptation needs no CPU readback; `delta_time = 0`
(screenshots) adapts instantly.

**Exposure metering.** `Renderer::set_exposure_metering(true)` runs the same pass on every
shaded frame even with a fixed exposure and copies its state (adapted and target EV, the
unclamped average and the histogram's share per bin) into a 272-byte staging buffer mapped
asynchronously, one readback in flight, so it never stalls a frame;
`Renderer::exposure_meter()` returns what a recent frame measured (`ExposureMeter`), and
`read_exposure_meter` waits for it. The editor's Exposure card turns it on while it is open
and shows the scene's metered EV100, the camera's EV100 and the histogram with the camera's
exposure marked (`render.exposure_meter` over RPC). The **False colour** debug view
(`DebugView::FalseColor`, `"false_color"`) shows the exposed image (after exposure, eye
adaptation and bloom, before grading and tone mapping) in bands of stops from middle grey,
like a cinema camera's exposure tool: purple and blue under-exposed (below −2.5 stops), teal
−2.5..−1, grey −1..−0.5, green middle grey (±0.5), light grey +0.5..+1.5, pink +1.5..+2.5,
yellow +2.5..+3.5, orange +3.5..+4.5 and red beyond (clipping under every tone mapper).

### Anti-aliasing

`msaa_samples` (1, 2, 4, 8) renders the prepass and forward pass multisampled; the HDR color
resolves in hardware at the end of the forward pass. 4× is always available; 2× and 8× need the
adapter-specific format features the context requests when present, otherwise the largest
supported count below the request is used (logged once). FXAA can be combined or used alone.
MSAA was chosen over TAA for this forward renderer: geometry edges are resolved exactly without
motion vectors (skinned and morphed meshes would need their own), there is no history
ghosting or reprojection blur on fast-moving games, and transparent and emissive surfaces need
no special casing. Its cost is bandwidth (+0.2 ms at 1080p, see below) and it does not
anti-alias shading or alpha-tested edges (alpha-to-coverage is not used).

### Debug views

`FrameDesc::debug_view` selects, per render call: `Lit`, `Unlit` (albedo), `LightingOnly`
(neutral 0.6 grey material, all lights), `IndirectLighting` (only the indirect diffuse light,
baked irradiance volumes or the sky's irradiance, on the same grey material: where global
illumination lands), `Reflections` (only the reflected surroundings, reflection probes,
screen-space reflections and the sky, as each material picks them up, clear coat included),
`Normals` (world normal × 0.5 + 0.5), `Roughness`, `Metallic`, `AmbientOcclusion` (SSAO combined
with occlusion textures), `Wireframe` (lit image plus edges; edge lists are built from the index
buffer the first time a mesh is shown, read back once), `Overdraw` (every opaque and transparent
surface adds one, no depth test; heat map blue 1 → green 4 → red 8+), `LightComplexity`
(point/spot lights reaching each pixel, same heat map) and `LightmapDensity` (a checker of
lightmap texels on lightmapped surfaces, dark red elsewhere; see *Baked lightmaps*). Data views write display values directly
and skip fog, bloom, eye adaptation, grading and FXAA; the sky is black in them.

`Lit`, `LightingOnly`, `Wireframe`, `IndirectLighting` and `Reflections` are radiance and go
through exposure and tonemapping like the final image (the last two skip fog). `DebugView::ALL`
only ever grows at the end, because the editor stores an index into it; each view's shader id is
fixed (`shader_id`), so the menu order is free (the editor's View › Render mode groups the
lighting views first), and a chip in the view's top-left corner names the render mode and
any show flag that differs from the game's view, with a **Reset** button, so a view left in
*Lighting only* is never mistaken for the final image.

The editor's scene view shows the game's look (`core::show_flags`, View › Show,
`viewport.show_flags` over RPC, saved in `.ember/viewport.ron`): the editor camera takes the
primary game camera's exposure compensation and, when it overrides the grading, its grading,
so what an artist grades in the editor is what the game shows; the game camera's depth of
field is opt-in. The other switches take a feature out of the edit view only (the scene does
not change): post-processing (grading, LUT, bloom, vignette, grain, chromatic aberration,
lens dirt; exposure and tone mapping stay, and post-process volumes are ignored), fog
(distance, height and volumetric), SSAO, SSR, SSGI and the baked GI of irradiance volumes
(`SceneRenderer::set_baked_gi`; probe captures keep it). Turning SSGI off shows the baked GI
on its own; turning baked GI off shows the scene before the bake. The quad panes and
`render.screenshot` with `camera: "editor"` render the same way. The editor's View › *Light probes* overlay (`gui/probe_view.rs`) draws
every active irradiance volume's probes as small diamonds whose faces show the light baked from
that direction (red crosses: probes the bake found inside geometry, grey crosses: a volume not
baked yet) and every reflection probe's capture point and box. The bake's scale is checked
against an analytic reference (`tests/lighting.rs`, a probe in a room of glowing walls stores
their radiance).

### Cameras

`CameraDesc::ortho_half_height = Some(h)` makes the camera orthographic (reversed-Z
`orthographic(−h·aspect, h·aspect, −h, h, far, near)`): view vectors are parallel to the
camera's forward axis for specular lighting, cascades fit box slices, the SSAO radius and fog
distance use the view depth, and the sky direction is derived from two points on each pixel's
ray. `exposure_compensation` and `grading` are per-camera post overrides.

### Performance

Frame time of the sandbox scene at 1920×1080 on an RTX 3080 (headless, including readback,
best of 10 interleaved rounds; `cargo test --release -p ember-runtime --test lookdev_render --
--ignored --nocapture`): 3.17 ms with the new passes off and FXAA; fog +0.02 ms; grading with a
LUT +0.10 ms; local shadows for one spot and one point light (7 tiles of 512²) +0.04 ms; eye
adaptation +0.01 ms; MSAA 4× instead of FXAA +0.18 ms (3.52 ms in total).

Lighting features, sandbox game camera at 1920×1080 on the same GPU (live frames waited for
on the GPU, best of 10 interleaved rounds; `cargo test --release -p ember-runtime --test
lighting_perf -- --ignored --nocapture`): 1.52 ms with all of them off; volumetric fog Low
+0.15 ms, Medium +0.18 ms, High +0.27 ms (the capped 160 × 90 grid; 8-pixel tiles cost
+0.44 ms at this size); screen-space reflections Low +0.28 ms, Medium +0.23 ms, High
+0.32 ms (differences under 0.05 ms are noise). The sandbox's area light and baked
irradiance volume are part of the baseline (each costs a uniform or storage-buffer read per
pixel). Baking the sandbox's 4×2×4-probe volume with 2 bounces at 32² per face took 85 ms
in 14 steps of the editor's 8 ms budget (median step 6.2 ms, worst 17 ms: the first step
compiles the capture pipelines). Expect several times these figures on integrated GPUs; both screen effects are
off by default.

Screen-space GI, same scene, camera and GPU (2026-12-11, `lighting_perf`; the GPU time of
the "Ambient occlusion & GI" group, which it takes over from SSAO's 0.15 ms):

| Quality | Rays × steps per half-resolution pixel | AO & GI group | Frame (GPU) vs. SSAO |
|---|---|---|---|
| Low | 2 × 12 | 0.61 ms | +0.51 ms |
| Medium (default) | 4 × 16 | 1.08 ms | +0.99 ms |
| High | 8 × 24 | 2.53 ms | +2.45 ms |
| Medium without the denoiser | 4 × 16 | 0.93 ms | +0.84 ms |

The two denoise passes cost 0.15 ms; the rest grows with rays × steps, so it is the
trace, whose rays read the linear depth incoherently. Low with the
accumulation on is the setting for 60 Hz on mid-range GPUs; High is for stills and
cinematics (the movie writer renders every frame, so the accumulation converges there
too). The figures were taken while another test suite used the same GPU (the baseline
frame was 0.80 ms of GPU time here), so treat them as upper bounds.

Dynamic irradiance volumes relight from surface caches (see *Dynamic volumes*).
`projects/tps_demo`'s benchmark (`cargo test --release -p ember-runtime --test
lighting_perf -- --ignored --nocapture tps_demo_dynamic_gi_cost`; 1280×720, RTX 3080, its
24×10×24 volume switched to `Realtime`, 3,527 usable probes, 2 bounces, 16² faces;
2026-12-09; median frame times, waited for the GPU):

| Probes relit per frame | Before (bake captures) | Relight only | Relight + 1 surface refresh |
|---|---|---|---|
| 0 (static) | 1.73 ms | 1.65 ms | 3.56 ms |
| 1 | 4.70 ms | 2.12 ms | 4.14 ms |
| 4 | 12.39 ms | 2.10 ms | 4.13 ms |
| 16 | 44.70 ms | 2.11 ms | 4.11 ms |
| 1,024 (the default) | — | 2.17 ms | 4.16 ms |
| every probe (3,527) | — | 2.67 ms | 4.67 ms |

A relighting frame costs about 0.5 ms of CPU for its lights and shadow passes, whatever
the number of probes, plus about 0.3 µs of GPU time per probe (a whole pass of 3,527
probes adds 1 ms). A whole relight after a lamp changed (`OnLightChange`, 7,054 probe
relights) took 6.5 ms over 2 frames at the largest budget and 18 ms over 7 frames at the
default; with the bake's captures it took 18.7 s over 111 frames at 64 probes per frame.
What still costs is the surface capture: six renders of the scene per probe without lights
or shadows, once per probe before the first relight and, for `Realtime` volumes, one
probe per frame again all the time (the right column) so that moving geometry shows up.
Probes are captured in batches of up to 64 in one render pass (see *Dynamic volumes*),
which cut the CPU cost from about 2.1 ms per probe to about 0.2 ms (16 captures a frame:
4.0 ms of CPU against 0.6 ms without). What is left is GPU vertex work, about 0.7 ms per
probe here (each face draws the geometry it sees; clamping triangles to their tile, which
removes all overdraw outside it, saved nothing), so 16 captures make a 14.3 ms frame and
one a frame still adds about 2 ms. Capturing every probe at 64 per frame took 5.1 s over
56 frames (8.1 s before batching; a minute at the default 1 per frame). Since the level's
heavy models have generated levels of detail and captures choose levels from each probe's
position (see *Levels of detail in captures*), the vertex work is about 0.43 ms per probe:
16 captures make an 8.6 ms frame, and capturing every probe takes 3.5 s. A bake for a
dynamic volume saves the captures instead (a 65 MB `.surfaces` file here), and a volume
that loads them relights from its first frame (about 0.1 s to read, check and upload the
file). The cache takes 18 KiB per probe at 16² (65 MB here, was 30 KiB and 108 MB);
irradiance volumes hold 71 MB in all.

#### Dynamic GI quality

Dynamic irradiance volumes are Ember's answer to Lumen-style GI: every probe sees all
around it, so bounce light comes from surfaces off screen and behind the camera (which
screen-space GI cannot see), and relights follow moving lights, and with `Realtime`
moving geometry. **Add dynamic GI for the whole level** (Scene Settings › Baked Lighting ›
Dynamic volumes; `lighting.dynamic_gi` with `add_volume` over RPC) fits one volume to the
scene's bounds with a preset's probe spacing (`ember_core::lighting::dynamic_gi_volume`),
so no volume has to be placed by hand; SSGI can stay on for the fine near-field bounce
on top. The presets (`LightingQuality::dynamic_gi` for the scene's budget,
`dynamic_volume` for each volume; the **Quality** row, `lighting.dynamic_gi`,
`env.set_gi_quality` for an options menu):

| Preset | Probes relit / captured per frame | Blend | Volumes | Spacing of a new volume |
|---|---|---|---|---|
| Low | 256 / 1 | 1 s | 1 bounce, 8² captures, `OnLightChange` | 4 m |
| Medium (the default budget) | 1,024 / 1 | 0.5 s | 2 bounces, 16², `Realtime` | 3 m |
| High | 4,096 / 4 | 0.25 s | 3 bounces, 16², `Realtime` | 2 m |

Measured on `projects/tps_demo` (`lighting_perf -- --ignored --nocapture
tps_demo_dynamic_gi_presets`: its 24×10×24 volume with each preset's settings, 1280×720,
RTX 3080, 2026-12-12; each frame interleaved with one without relights, medians of 60;
the machine was running three other builds, load average 8-9, so the CPU-bound frames
are about twice what an idle machine gives, compare the table above):

| Preset | Frame (without relights) | Whole relight after a lamp changed |
|---|---|---|
| Low, nothing changing | 2.6-2.9 ms (2.6-2.9 ms): free | 14 frames, 51-58 ms |
| Medium | 8.5-10.1 ms (2.5-3.0 ms) | 7 frames, 22-29 ms |
| High | 8.6-11.1 ms (2.1-2.7 ms) | 3 frames, 11-19 ms |

What a `Realtime` volume costs per frame is mostly CPU: one relight's shadow passes and
the batch of surface captures (planning and recording six small views per probe), so
High's four captures and four times the relit probes cost about what Medium's one does;
the presets differ in how quickly light settles after a change and how soon moving
objects show up. Low costs nothing until a light changes and then relights over about
14 frames; its captures are taken once (56 frames of warm-up at the largest capture
budget here; a bake with saved surfaces skips them).

### Frame statistics

`Renderer::frame_stats()` reports the last frame (reflection probe captures excluded):
`draw_calls` and `triangles` count the mesh draws of the shadow, depth prepass, forward and
outline passes (instances included; full-screen passes are not counted), `slim_draw_calls`
those of them that read the slim vertex stream, `facing_culled_triangles` the triangles facing
culling left out (not in `triangles`),
`shadow_cascades_rendered` the sun cascades rendered (unchanged ones keep their depth, see
*Reused cascades*), and `gpu_passes`
holds the GPU time of seven pass groups (`GPU_PASS_GROUPS`: shadows, depth prepass, ambient
occlusion, opaque & transparent, particles, post (exposure, bloom, DoF), tone map & output).
A pass added to `encode_passes` counts towards the group it is encoded in. `gpu_details` times
the passes inside the groups that usually dominate (`GPU_DETAILS`): every shadow cascade and
the local-light shadow atlas (separate passes, measured wherever the groups are), and the
forward pass's draw groups (opaque, outlines, sky & fog, transparent), which share one render
pass and are measured only where the device writes timestamps inside passes
(`TIMESTAMP_QUERY_INSIDE_PASSES`; not at pass boundaries; when the forward pass is split
around the reflection history, "Sky & fog" sums both halves). A frame lists the details it drew
(no cascades without a shadowing sun, none that kept their depth); detail timestamps follow the group marks in the same
query set and a frame resolves only the queries it wrote. Like the groups, nothing of this
runs while timing is off.

Where the device writes timestamps inside the command encoder
(`TIMESTAMP_QUERY_INSIDE_ENCODERS`), one timestamp marks the start of the frame and the end of
each group. Devices that sample only at pass boundaries (Metal on Apple GPUs) time every pass
of the frame instead (its `timestamp_writes`, up to 256 passes): a group ends when its last
pass, and every pass before it, ended, and a detail spans its passes' first beginning and
last end. Apple GPUs overlap independent passes, so on them the cascades of one frame can
add up to more than the Shadows group, and a group that only waits for an earlier one reads
near zero. `GpuTiming::PassBoundaries` forces this path on any device (the tests use it on
Vulkan). Separate marker passes between the groups measured nothing there: Metal does not
sample an encoder without work, and a marker with work ran alongside the passes it was
meant to follow (4 million triangles read 0.4 ms; at pass boundaries 6.5 ms on an M1).

**Per-draw timings** (`gpu_draws`) are a second opt-in on top of pass timing
(`set_draw_timing(true)`, or `request_draw_timing()` for the next 120 frames): every opaque and
transparent forward draw (one instanced batch, a mesh with one material) gets a timestamp
pair inside the forward pass, up to `MAX_TIMED_DRAWS` (1024) per frame (wgpu caps a query set
at 4096 queries; later draws go untimed), and the frame reports them costliest first as
`DrawTiming { mesh, label, instances, triangles, transparent, ms }` (`SceneRenderer` names
the mesh: the primitive, or the model path and node). Only devices that write timestamps
inside passes can do it (`None` elsewhere, Metal's pass-boundary path included); shadow,
prepass and outline draws are not timed one by one. What a draw's time means: the GPU had
finished everything before the draw at its first timestamp and the draw at its second, so
the spans never overlap and sum to at most the draw group, but the GPU overlaps consecutive
draws, so a small draw behind a large one reads near zero and a draw's time is not what it
would cost alone. They rank draws; for exact costs, profile one draw in isolation. The
extra timestamps cost GPU time of their own, which is why draws are not timed with the
groups; with timing off the draw loops pay one `Option` check per batch. `cpu` holds the
wall-clock time of the renderer's CPU phases (`renderer: prepare` with its sub-phases
`prepare: collect draws`, `prepare: shadow batches` and `prepare: uploads & effects`,
`renderer: encode`, `renderer: submit`), always measured; the runtime forwards it to the
frame profiler (`docs/profiling.md`).

### Preparing and recording separately

`render` is `prepare` + `record` + submit. Hosts that submit frames themselves call the halves:
`prepare(ctx, frame, width, height)` does all CPU work and uploads and returns a
`PreparedFrame`; `record(ctx, prepared, target)` records it into the target and returns the
encoder (submit it, then call `frame_submitted`). The target does not have to exist before
`record`, so the player prepares a frame before acquiring its swapchain image. Only the latest
prepared frame records; one dropped without recording makes the next frame redraw every
local shadow tile (the tile cache had counted it as drawn).

Queue writes take effect before any command buffer submitted after them, so a host that
submits a recorded frame later (on another thread) installs a **queue gate**
(`set_queue_gate`): a hook the renderer calls right before its first queue write of a frame
(and before captures, bakes, environment and LUT changes), which blocks until that frame is
submitted. Everything up to the uploads (culling, batching, shadow planning) may not write to
the queue, so it overlaps the submission. `before_queue_writes()` calls the gate for hosts
that write to the queue themselves (the runtime's HUD).

Counting is always on (two atomic adds per draw). **GPU timing is off by default**, so a
shipped game never pays for it: `set_gpu_timing(GpuTiming::On)` keeps it on (the editor does
while its statistics overlay is shown), `request_gpu_timing()` turns it on for the next
`GPU_TIMING_LEASE_FRAMES` (120) frames (the `render.stats` RPC), and `gpu_passes` is `None`
while it is off. While on, a timestamp is written between the groups, the query set is
resolved at the end of the frame into one of three readback buffers, mapped after the
submission and read a frame or two later without waiting (`PollType::Poll`), so it never
stalls the GPU.

Timestamps need `TIMESTAMP_QUERY`, which the device requests when the adapter has it. With
`TIMESTAMP_QUERY_INSIDE_ENCODERS` too they are written straight into the command encoder;
without it (Apple's Metal samples only at pass boundaries) every pass records its beginning
and end through its `timestamp_writes`. `GpuTiming::PassBoundaries` forces that path so it is
tested everywhere (`tests/frame_stats.rs` checks that both paths measure non-zero time and
put a heavy scene's time in its prepass and forward pass).
Without `TIMESTAMP_QUERY`, `gpu_passes` stays `None`. The editor's statistics overlay and the
`render.stats` RPC show these numbers; the overlay's *Time each draw* (View menu, or the
*Toggle Per-Draw GPU Timings* command) and `render.stats {draws: true}` add the costliest
forward draws.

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

### Clearcoat, sheen and specular

`MaterialParams::layers` (`MaterialLayers`; on scene materials `Material::layers`, written to
files only when set) carries glTF's `KHR_materials_clearcoat`, `KHR_materials_sheen`,
`KHR_materials_specular` and `KHR_materials_ior` factors. glTF import reads them (malformed
values keep the defaults, out-of-range ones are clamped; the extensions' textures are not
read), material extraction keeps them, and the material editor shows them under
*Clearcoat, sheen and specular*. The defaults are the core glTF material, and they travel in
three extra `vec4`s of the draw data (`DrawData::coat`, `sheen`, `specular`), packed and
sanitized by `MaterialLayers::packed`.

- **Specular and IOR.** A dielectric reflects `((ior − 1) / (ior + 1))² × specular_color`
  head-on (0.04 at IOR 1.5), computed on the CPU. `specular` scales the base layer's whole
  Fresnel term (head-on and grazing alike, as the extension's `f90 = specular` does), mixed
  towards 1 by metalness; it scales the split-sum image-based terms the same way.
- **Clearcoat.** A second GGX lobe at the coat's roughness with a fixed 4 % Fresnel and
  Kelemen's visibility, on the shading normal; where it reflects (`Fc`, by `v · h` for
  lights, by `n · v` for the environment) it dims everything under it by `1 − Fc`. Its
  environment reflection is a second probe/sky lookup at the coat's roughness, with its own
  screen-space reflection trace, so a rough paint under a glossy coat shows sharp reflections.
- **Sheen.** A Charlie lobe (Estevez and Kulla) with Neubelt's visibility, tinted by
  `sheen_color`; the layers under it are dimmed by `1 − max(sheen_color) × 0.157` (a constant
  directional albedo instead of a lookup table), and its environment light is that albedo
  times the diffuse irradiance.
- **Area lights** (`area.wgsl`) apply the specular strength to their LTC lobe, light the
  sheen like the diffuse term and evaluate the clearcoat as a second LTC lobe (one more table
  lookup per pixel, one more form factor per light, coated materials only). Toon materials
  and the irradiance relight ignore the layers.

`tests/material_layers.rs` renders a floor under the sun, a rectangle light and the sky: a
glossy coat adds a sharp highlight, specular 0 removes the reflection, a higher IOR
strengthens it, and a white sheen brightens grazing light.

### Stylised materials

`MaterialParams::stylized` (`StylizedShading`, sanitized on upload: bands ≤ 16, outline ≤ 32
px, every factor finite and bounded) adds three independent looks to any material; the
default is plain PBR and costs nothing.

- **Toon bands.** With `toon_bands = n > 0`, every direct light (sun, extra directional
  lights, point and spot lights) goes through a ramp: `N·L × shadow` is quantised into `n`
  lit steps whose edges are smoothed over `band_smoothness` (0 hard … 1 smooth), and the
  shadow edge is a band edge too, since shadowing and `N·L` share the ramp. The diffuse
  colour is the PBR one, so metallic and base colour still read. `toon_specular` adds a
  hard Blinn–Phong highlight (gloss from the roughness) that is itself thresholded. Ambient
  and IBL light stay smooth, so a toon object still sits in its environment.
- **Rim light.** `rim_color × rim_strength × (1 − N·V)^rim_power` is added before fog, on
  top of whatever shading the material uses (it works on PBR materials too).
- **Outlines.** `outline_width > 0` (pixels) draws the mesh a second time as an inverted
  hull: front faces culled, each vertex pushed out along its clip-space normal by the width,
  scaled by `w` so the line has the same pixel width at every distance and resolution. Hulls
  draw after the opaque batches with depth test and write (so they sit behind the object and
  in front of the background), use the same instancing, skinning and morph deformation as
  the object and are fogged like it. Only opaque materials on closed meshes get a hull:
  blended surfaces would show the hull through themselves, the hull ignores a masked
  material's alpha cut-outs, and on an open mesh (a plane, a single-sided shell) the
  back-facing hull would fill the whole silhouette when seen from behind. A mesh is closed
  when, with positions welded, every edge is shared by an even number of triangles (UV and
  normal seams do not count). Data debug views (normals, roughness, ...) draw no outlines.
  Hard edges with split normals (a cube) show small gaps at the corners, as inverted hulls
  always do.
- **Screen-space outlines.** Open meshes, masked and blended materials are outlined in
  screen space instead (`renderer/outline_flood.rs`). Before the forward pass their draws
  are rendered once more into a seed image (`Rgba32Uint`: the outline colour fogged at
  the surface and the width as half floats, and the surface's depth as `f32` bits, since
  OpenGL's shading language cannot load from depth textures; with a depth buffer of its
  own, so the nearest outlined surface wins). Masked materials keep their cut-outs, and blended ones seed where their
  coverage is at least 2%. A jump flood (`Rg16Uint` ping-pong) then gives every pixel the
  nearest seed pixel. It starts at the smallest power-of-two step that reaches the
  frame's widest outline, so 3–6 fullscreen passes. Right after the hulls, a fullscreen
  composite draws the outline colour where a pixel lies within its seed's width (with a
  one-pixel soft edge) and never inside the surface itself. It is depth tested and written
  at the seed's depth like a hull, so nearer geometry hides it, the sky does not cover
  it, and MSAA's depth resolve, depth of field and soft particles see it. Corners are
  round (Euclidean distance), and split normals leave no gaps. Unlike a hull, the outline
  follows only the visible silhouette and an object's own overlapping parts get no inner
  lines. Frames without such outlines run none of these passes. The images are created
  on first use at the render size and kept. Reflection-probe captures and the data and
  overdraw views draw none.

### Custom material shaders

`MaterialParams::custom` (`CustomShading { shader, params, textures }`) runs user WGSL on a material
(the writing guide is [custom-shaders.md](custom-shaders.md)). `custom_shader::compile` runs on
a worker thread with a 64 MiB stack; it parses the `// @` header, runs a token pre-scan
(`custom_shader_scan.rs`: at most 256 operators per statement, nesting 32 deep, 64 `else if`
branches per function, no declarations named after WGSL built-ins, types, aliases or
reserved words; naga lowers expression trees recursively, so these bounds are what keeps a
hostile operator chain from overflowing the stack), **bounds every loop** (`guard_loops`:
each function with a loop gets a local counter, and every `loop`, `while` and `for` body
starts by counting and breaking out after `MAX_LOOP_ITERATIONS` = 1024 iterations of that
function call in total; the insertions stay on their lines so diagnostics keep the user's
line numbers, and the counter's name `ember_loop_count` is reserved), validates the snippet with naga *in
isolation* (against
`custom_types.wgsl` and placeholder bodies of the binding helpers, so engine internals are
unknown identifiers), rejects module-scope variables, bindings, overrides, entry points,
calls of a looping function inside a loop (bounds would multiply) and oversized code
(including call trees above 65 536 expressions once inlined), then
composes it into the mesh module (`compose_engine`: common + custom types + binding helpers +
generated `Params` and hook wrappers + user code + mesh shader) and validates that again.
`create_custom_shader` creates the GPU module from that validated naga module
(`ShaderSource::Naga`, wgpu's `naga-ir` feature; no WGSL is parsed again) inside
wgpu error scopes (validation, out-of-memory, internal), so driver errors come back as
`CustomShaderError` with the user's line numbers instead of a panic.

Draws are batched by shader (`0` = built-in): each custom shader has its own forward,
prepass, shadow and outline pipelines (rigid always, deformed when a skinned or morphed mesh
uses it). They are built on worker threads, each inside its own error scopes (scopes are
per thread): `create_custom_shader` prewarms the rigid set at the last frame's sample count,
and a frame that needs a missing set starts its build and **hides** the draws of those
materials (ordinary draws and instance batches, in every pass) until it is ready: a
material appears with its own look or not at all, never briefly with the built-in shading
(a cut-out or displaced material would show the wrong silhouette). Precompiling everything
up front was rejected: the deformed and multisampled sets are only known once a frame needs
them, and compiling them on the frame thread is the stall the workers exist to avoid. `render_to_rgba` and reflection probe captures wait for
the sets they need (`wait_for_custom_shaders` waits for all;
`custom_shader_builds_pending` and `custom_shader_ready` report progress). No wgpu pipeline
cache is used (Vulkan-only and optional); driver shader caches make rebuilds cheap. A shader
that fails there is marked failed, its pipelines dropped and its draws use the built-in
pipelines. The hooks run
in every pass, so `vertex` displacement reaches the prepass and shadows (`// @bounds` pads
culling bounds), and `// @alpha_clip` shaders bind their material in the prepass and shadow
pass. The hook wrappers replace non-finite results with the material's own values (checked
on bit patterns, since GPU compilers fold `x != x`), and parameters are clamped to ±1e6
before upload. The material textures are visible to the vertex stage so `vertex` can call
`sample_material_level`.

**Shader textures.** `// @texture name: color|linear|normal` declares up to four textures of
the shader's own (`CustomShading::textures`, in declaration order). The forward fragment stage
already uses WebGPU's guaranteed 16 sampled textures, so `GpuContext::required_limits` asks
for `SHADER_TEXTURE_LIMIT` (20) where the adapter offers it, and `Pipelines` then builds a
second material layout (`textured_material_layout`: the plain entries plus a sampler at
binding 15 and four textures at 16..=19, vertex and fragment) and pipeline layouts over it.
Only shaders with textures use it: their `MaterialKey` carries a `ShaderTextureKey` (the
handles, which unassigned slots are normal maps and bind the flat normal instead of white,
and the material-wide sampler), so plain materials keep their groups, keys and pipelines.
`compile` also builds a second module whose `sample_texture*` return each kind's fallback
(the same generated code validates the shader in isolation); `create_custom_shader` uses it
on devices below the limit, with a warning, so the shader runs there without its textures.
A textured shader never falls back to the built-in pipelines (`forward_for`, `shadow_for`,
`overdraw_for`): its groups do not fit their layout. Loops are allowed but bounded: an endless loop ends after 1024
iterations instead of hanging the GPU (the counter is a function-local variable, so a loop
with a uniform condition stays uniform for naga and may sample textures). The bound limits
the damage, not the cost: a heavy body × 1024 iterations per pixel can still make a frame
slow, which is the shader author's to avoid. The overdraw and wireframe debug views use the
shader's own module for its draws (built on the frame thread inside error scopes the first
time a view needs them; a refused pipeline falls back to the built-in, undisplaced one), so
they show `vertex` displacement like the lit image.

### Decals

`FrameDesc::decals` (`DecalDesc`, at most `MAX_DECALS` = 1024 per frame) are projected box
decals: the unit box `[-0.5, 0.5]³` placed by `transform` projects along its local -Z onto
the opaque surfaces inside it. They are screen-space decals in two steps:

1. **Decal pass** (after the depth/normal prepass, before SSAO): each decal draws its box's
   back faces (front-face culled, no depth test, so the camera may be inside the box) into a
   four-layer `Rgba16Float` array target at the render size (32 bytes per pixel, about
   66 MB at 1080p; allocated only while decals are drawn). The fragment shader rebuilds the
   world position from the resolved prepass depth, moves it into box space, discards outside
   the box, fades over `depth_fade` near the front and back and by the angle between the
   prepass normal and the projection (`angle_fade` is the cosine where the fade ends; it
   reaches full strength 0.25 later), samples the colour texture (sRGB), normal map
   (tangent space in box axes), surface map (`surface_texture`: roughness in G, metalness in
   B, the glTF layout, multiplying `roughness` and `metallic`) and emission map
   (`emission_texture`, sRGB) and blends ("over", in draw order): layer 0 accumulates
   colour × alpha, layer 1 the world normal × weight, layer 2 the decal's roughness and
   metalness × alpha (only with `affect_surface`) and layer 3 its emission × the emission
   map's colour (else the colour texture's) × alpha (only with a non-zero `emission`). The
   four maps are one bind group per texture set; unused slots bind neutral placeholders. Decals are drawn in ascending `sort`, equal
   values in submission order, so overlaps layer deterministically. A decal only paints
   pixels whose draw shares one of its `cull_mask` bits with `DrawItem::decal_layers`
   (read from the prepass target's blue channel; layers 1–8, `DECAL_LAYER_COUNT`): draws
   default to layer 1 and decals to every layer, so a car on layer 2 keeps its own blob
   shadow (mask without layer 2) off its roof.
2. **Apply** (`decal_apply.wgsl`, in the opaque forward pass): the surface's base colour
   becomes `decal.rgb + base × (1 − decal.a)`, its shading normal
   `normalize(decal_normal + normal × (1 − weight))`, its roughness and metalness
   `decal + own × (1 − surface weight)`, and the decal emission is added to its own, before
   any lighting, so decals are lit, shadowed, fogged and reflect like the surface they lie
   on (a puddle with roughness 0.05 mirrors the sky, a glowing crack blooms).

Moving objects are kept out with decal layers: a decal paints everything in its box,
including a character walking through it, unless the character's draw is on a layer the
decal's `cull_mask` leaves out (e.g. characters on layer 2, static decals painting only
layer 1, `ember_core::decal::STATIC_DECAL_LAYERS`).

Transparent (blended) surfaces receive no decals, by design: the decal buffer holds one
surface per pixel, the opaque one whose depth the prepass recorded, and a blended surface
in front of it writes no depth to project from. Painting them would mean evaluating every
decal inside the blended forward shader (a per-pixel decal list plus all decal textures
bound there, where the fragment stage has no sampled-texture slots left), for surfaces that
are usually glass, water or effects.

Invalid decals (non-finite or degenerate transforms) are skipped; mirrored transforms are
drawn unmirrored along X; colours, strengths and fades are clamped. Without decals a 1×1
placeholder is bound and the pass does nothing. The decal buffer binds at slot 24 of the
lighting group.


`DepthOfFieldSettings` (in `RenderSettings`, overridden per view by
`CameraDesc::depth_of_field`) is a thin lens: the focal length follows from the vertical
field of view on a 24 mm sensor, the aperture is `focal / f_stop`, and the circle of
confusion of a point at view depth `d` is `aperture × focal / (focus − focal) × |d − focus|
/ d`, converted to pixels for the view height. `max_blur` caps the radius (in pixels at 1080
lines, scaled with the view height). World units are metres (an engine-wide convention, see `architecture.md`, which
physics, audio and light falloff share), so the lens needs no unit setting: a scene built at
another scale is out of scale for all of them, not only for the depth of field. The lens is physical, so wide
angles keep a deep focus: with the defaults (focus 10 m, f/2.8) and a 60° field of view the
radius only approaches ~0.35 px towards infinity at 1080 lines (1.4 px at 2 m). For a
visible effect focus closer, open the aperture (f/1.4) or narrow the field of view.

The pass is a scatter-as-gather in three steps. A tile pass stores the largest near-field
(in front of the focus) radius of every 16×16 pixel tile, and a dilation pass spreads it
over the tiles that radius can reach. The gather then takes 16, 32 or 64 samples
(`quality`) over a disc whose radius is the larger of the pixel's own circle and the dilated
near-field radius, so the disc fits the blur at that pixel rather than the largest blur on
screen: samples sit at `r = R · t^0.75` along a golden-angle spiral rotated per pixel by
interleaved gradient noise, so moderate blur stays smooth instead of showing ghost copies of
the image at the sample offsets. A sample counts when its own circle reaches the centre
pixel and is weighted by the inverse of its circle's area, so a blurred foreground spills
over sharp background as a real lens does, while samples behind the centre are limited to
the centre's circle, so a sharp foreground is never smeared by the blurred background. The
CoC comes from the resolved depth, so transparent surfaces and particles blur with what is
behind them. Orthographic cameras and data debug views skip the pass, and its targets are
only created when a view first uses it.

### Reflection probes

A reflection probe is a cubemap captured at a point and used instead of the sky's
image-based lighting inside a box.

- **Capture.** `capture_reflection_probe(ctx, frame, position, resolution)` renders `frame`
  (its draws, lights and settings; not its particles, debug lines or probes, and without
  bloom, eye adaptation or depth of field) six times with a 90° camera at `position`, at
  `resolution²` per face (16–512, rounded to a power of two), through the normal pipeline up
  to the HDR image, with tonemapping replaced by a raw pass-through. The regular view's
  targets are set aside meanwhile, so the next frame is undisturbed. The faces land in a
  6-layer texture that a compute pass turns into a cubemap, which the IBL generator filters
  into a 128² specular cube with 6 roughness mips and a 32² irradiance cube. Everything stays
  on the GPU (no read-back, nothing is waited for), and only the two filtered cubes are kept
  (about 1.1 MB per probe at any resolution); the capture faces and source cube are
  dropped. Captures see the sky but not other probes (one bounce), and include the dynamic
  objects present at that moment. Each face culls the draws by its own frustum and picks
  levels of detail from the capture point: draws whose `DrawItem::lod` is not
  `DrawLod::ALL` are drawn when their capture range holds the capture position, so a probe
  next to an object sees its fine level and one across the level its coarse one, and an
  object the camera culls by size or distance still shows (see *Levels of detail in
  captures*). Shadows use the camera's levels (the `main` draws).
  The runtime captures on load, when a probe moves or changes resolution and on a bake, at
  most one probe per live frame.
- **Refresh.** `refresh_reflection_probe(ctx, probe, frame, position, resolution, faces)`
  re-renders up to `faces` (1–6) cube faces of an existing probe, continuing a cycle where
  the last call stopped; the call that renders the sixth face filters them and replaces
  the probe's cubemaps (the probe shows its previous capture until then, and is re-copied
  into the atlas), and the next call starts a new cycle. A different position or size
  restarts the cycle. The cycle's faces live in a texture kept per probe (allocated once
  for a probe refreshed all the time, freed with the probe). The runtime uses it for the
  dynamic update modes of probe entities (`ProbeUpdate`): `OnChange` probes refresh when a
  mesh or local light inside their box changes (from the world's change log), `Realtime`
  probes continuously; each renders `faces_per_frame` faces per frame and all dynamic
  probes of a live view share the scene's face budget (`ReflectionProbeSettings::face_budget`,
  0–24, six by default: one capture's worth), served in turn (0 pauses them);
  screenshots refresh due probes whole. The runtime refreshes all of a frame's due
  probes with one `refresh_reflection_probes` call (`ProbeRefreshRequest`s, planned
  within the budget with `reflection_probe_faces_done`): one capture, so the frame is
  prepared for the first face only (later faces, of any of its probes, prepare nothing,
  not even skinned or custom-shaded draws, and trust the shadow depth the first face
  checked), where a `refresh_reflection_probe` call per probe prepared it per call.
  Captures keep storage of their own (prepared draws and their GPU buffers, sun cascades
  of at most 1024², a local-light atlas of at most 2048² with tiles of at most 256², the
  shadow caches and the casters of each cascade and light view), swapped in for the
  capture: the main view keeps its prepared draws and shadows across frames with
  captures, and a face rendered in a later frame prepares only the draws the frame's
  `DrawChanges` report changed, plus the volatile ones, patches the shadow casters of
  the cascades and light views with them (see *Per-frame data flow*) and keeps the
  shadow tiles whose light and casters did not change. Lights and shadow tiles are
  chosen around the capture point, not per face, so the six faces share one set of
  tiles. On `projects/tps_demo` (3,400 draws, 14 shadowed spot lights, 174 skinned
  draws) the planning of a face (preparation, culling, shadow lists, uploads) costs
  30 % less than with a preparation per call and per-frame shadow lists with one realtime
  probe, and about half with three (thread CPU time on a loaded machine: 1.33-1.56 →
  0.96-1.03 ms and 1.35 → 0.68-0.75 ms); what a face costs beyond that is its own view:
  culling every draw, recording (about 0.26 ms), wgpu's validation when the encoder is
  finished (0.49 ms) and the submission (0.11 ms).
- **Shading.** `FrameDesc::reflection_probes` lists the volumes of the frame (a box transform
  mapping `[-1, 1]³` to the world, the capture position, `box_projection`, `blend_distance`,
  `intensity`, `priority`). Up to `RenderSettings::max_reflection_probes` visible volumes
  (1–`MAX_FRAME_PROBES` = 8, `DEFAULT_FRAME_PROBES` = 4; the scene's
  `ReflectionProbeSettings::max_per_frame`) are kept per frame, chosen by priority, then
  distance from the camera, then size, and copied into a cube-array atlas with one slot per
  probe the budget allows (one array for specular, one for irradiance, so the forward shader
  keeps within the 16 sampled textures per stage of WebGPU; about 1.1 MB per slot, and a
  changed budget reallocates it); a slot is only re-copied when its probe changes, and the
  atlas is released once no probes are left. The per-fragment loop runs over the kept probes
  only, so a larger budget costs only where more probes are actually in view. The camera
  distance only decides which are kept: per fragment, every kept probe whose box contains the point
  gets a weight that rises from 0 at the box face to 1 at `blend_distance` inside it, and
  probes are layered by priority, then from the largest box to the smallest, so a small
  probe nested inside a large one wins inside its box wherever the camera is. The remaining
  weight goes to the sky.
- **Box projection.** With `box_projection` the reflection ray is intersected with the box
  (in box space, the same parameter applies in world space) and the cubemap is sampled in
  the direction from the capture position to the hit point, so reflections of a room's walls
  line up with the walls instead of sliding with the viewer. Without it the captured
  surroundings are treated as infinitely far away (right for open areas). Diffuse light
  uses the irradiance cube unprojected.

### Levels of detail in captures

The host picks an object's level of detail for the camera it renders, but a reflection
probe face, a bake face or a dynamic volume's surface capture sees the scene from
elsewhere: with the camera's levels, a probe far from the camera would capture coarse
meshes, one next to an object fine ones, and objects the camera culls by size or distance
would be missing. So each draw says which views draw it (`DrawItem::lod`, a `DrawLod`):

- `DrawLod::ALL` (ordinary draws): every view.
- `main`: the level the host chose for its camera. The frame's own view draws only `main`
  draws, and only they cast shadows, in captures too (a capture's shadow maps are shared
  by its six faces, or its batch of probes, and match the camera's).
- `center`, `near`, `far`: a capture draws the draw when its capture point is at least
  `near` and less than `far` metres from `center`, `main` or not. Captures draw levels
  whole (no cross-fade dithering). A surface capture batch culls by the distances to the
  box around its probes, then pairs each draw with only the probes in range.

`SceneRenderer` emits every level of a `Lod` entity whose levels are loaded, with ranges
from the screen-size thresholds as a 90° cube face sees them: a sphere of radius `r` at
distance `d` covers `r / d` of the face, so level `i` is drawn from `max(r, r / t(i-1))` to
`max(r, r / t(i))`, capped by `cull_distance` (`Lod::capture_range`). Captures switch
without hysteresis, and a forced level is drawn at every distance. Rigid levels are cached
with the entity's draws (`DrawKind::Lod`): a frame chooses the camera's level again and
rewrites the entity's draws only when the choice changed, a cross-fade is under way or the
entity moved. Deforming (skinned, morphed) and custom-shaded levels are resolved again every
frame, like any such draw; the levels of a skinned object bind one joint palette (they
share its skin), so its extra levels cost draws, not skinning, and the renderer deforms
only the camera's level unless a capture renders that frame.

Choosing the camera's level costs a distance test per `Lod` entity on most frames. The
choice depends on the camera only through its projection and its distance to the entity's
bounding sphere, and stands over an interval of distances (the hysteresis band,
`Lod::kept_sizes`, plus distance culling). `lod::choice_slack` turns that interval into how
far the camera may move before the choice could change, checking both ends with
`Lod::select` itself (it is monotonic in the distance, so this is exact, not a threshold).
The retained draws keep the camera position and slack per `Lod` entity and skip the
selection, its cache lookups and the hysteresis memory while the entity stays put, the
camera keeps its projection and stays within the slack, no cross-fade runs and no level is
overridden (`lod_choice_cpu_cost` in `tests/lod_particles.rs`: 4096 rocks, 0.43 → 0.04 ms
a frame, still or moving; `kept_levels_match_choosing_every_frame` checks that the kept
choices match choosing every frame along a walk with zooms, overrides and a moved object).

A capture face draws only the levels whose range holds its capture point, and the faces of
a probe (or of a bake's probe) share that point: the first face that culls the draws keeps
a list of the ones in range (`Scratch::capture_draws`, over a dense array of their boxes
and ranges, `Scratch::cull`), and the other faces frustum-test only those, so a face visits
about as many draws as before the levels were added. A face that prepares draws, or
collects the shadow casters of every draw, walks them all and lists them again. Bakes pass
the frame's draw changes, so their capture sessions reuse prepared draws across probes and
frames like the reflection probes, and a session checks the material bind groups of only
the materials added since its last face.

Irradiance accuracy: a bake of `projects/tps_demo` (6 × 3 × 6 probes, one bounce, 16²) with
its generated levels matches a bake with LOD 0 everywhere within 1.1 % (RMS of the probes'
L0 coefficients). Counting distances four times longer for irradiance captures (coarser
levels for their small faces) moved the result by 10 % and saved no measurable time (16²
faces are CPU-bound), so every capture uses the same distances.

Cost, on `projects/tps_demo` before and after it got generated levels of detail for its
three heavy models (516 entities; 2,996 draws → 6,682) and captures chose their own
(`lighting_perf`, 1280×720, RTX 3080, interleaved runs, 2026-12-09/10). The bake and probe
face rows have three columns: before the levels, when they landed (every face walked every
level's draw), and with the per-capture-point lists:

| | Before | With capture LOD | With draw lists |
|---|---|---|---|
| Dynamic GI, first capture of every probe (64 per frame) | 4.85 s | 3.50 s | |
| Frame with 1 / 4 / 16 surface captures | 2.92 / 5.08 / 13.6 ms | 2.85 / 4.2-4.5 / 8.6 ms | |
| Whole relight after a lamp changed, largest budget | 6.4-6.6 ms | 7.8-7.9 ms | |
| Bake, 6 × 3 × 6 probes, 16² (best of 3) | 291-306 ms | 326-340 ms | 288-296 ms |
| Reflection probe face (`Realtime`, CPU) | 0.70-0.73 ms | 0.75-0.79 ms | 0.70-0.77 ms |
| Planning a reflection probe face | 197-226 µs | | 162-203 µs |

Surface captures are GPU vertex work, which the coarser levels cut from 0.75 to 0.43 ms
per probe (16 captures). Bakes and probe faces are CPU work. When the levels landed each
face walked every level's draw (planning a bake face 0.16 → 0.23 ms). With the lists, the
bake's draw loop takes 19 ms of its 648 faces (44 before the lists, 40 before the levels),
collecting the draws 50 ms (69-71 before the levels) and it prepares 1,000-9,000 draws
instead of 53,456; a probe face's draw loop takes 41-53 µs (63-67 before the levels).
Recording, wgpu's `finish` (about 0.24 ms) and submission did not change and are most of a
face. Measured on a loaded machine, the probe-face totals overlap before and after. Frames
that prepare every draw again (a relight after a lamp changed) prepare the coarser levels
too.

### Indirect, area and volumetric lighting

The module docs of `lighting.rs` explain the choices; in short:

- **Irradiance volumes.** An `IrradianceVolumeData` is a grid of up to 64 probes per axis
  (65,536 in all, 4 MiB), each four RGB L1 spherical-harmonic coefficients plus a validity
  flag. Inside the volume's box, and fading out over `blend_distance` outside it, the
  forward shader interpolates the surrounding valid probes, offset along the normal by `normal_bias` and
  weighted against probes behind the surface, and uses the result instead of the sky's
  diffuse light. The sky's specular light inside a volume is scaled by the volume's diffuse
  brightness relative to the sky's, so a dark room does not mirror a bright sky. The fade
  lies outside the box (like post-process volumes) so that a box fitted to a room's
  interior gives its walls and floor the full baked light: a fade inside the box would
  bring the sky's light back onto exactly those surfaces. At most four volumes shade a
  frame (`MAX_FRAME_VOLUMES`, ranked like reflection probes, by their box grown by the
  blend distance); a scene without volumes binds a 256-byte placeholder and writes nothing
  per frame. Reflection probe captures see the frame's volumes, so a probe in a baked room
  reflects its walls as baked, not as the sky lights them.
- **Baking.** `start_irradiance_bake` takes the volume's box, probe counts, bounces (1–4)
  and capture resolution (8–64 per cube face). Each `step_irradiance_bake` call renders the
  six faces of up to `max_probes` probes with the regular frame graph (shadows included,
  screen effects off) and projects them onto spherical harmonics in a compute pass;
  `step_irradiance_bake_faces` counts cube faces instead and may stop between the faces
  of a probe, so a host can keep a step within its frame budget even when one probe (six
  renders) costs more. The faces of a probe share its shadow maps and prepared draws (see
  *Shadows of captures*): on `projects/tps_demo` (3,400 draws, 14 shadowed spot lights) a
  probe went from 7.35 to 2.95 ms (`lighting_perf::tps_demo_bake_cost`: 6 × 3 × 6 probes,
  16² faces), most of it the CPU work of culling and recording six views. The
  first bounce sees the volume black, so a closed room gets no sky light; each later bounce
  sees the previous one. Back faces of one-sided surfaces mark probes inside geometry as
  invalid. The result is read back with `map_async` and picked up by a later call: nothing
  in a bake waits for the GPU. One probe costs about six renders of the scene at the capture
  size, so its cost follows the scene's draw and shadow work, not its pixel count. In the
  editor, the bake controls (the volume's inspector, Scene Settings › Baked Lighting) have
  **Compare in the view** toggles for the scene view's *Baked GI* and *Screen-space GI*
  show flags (before/after the bake, and the bake on its own), and a note while SSGI is on
  and shown with the bake, since its bounce light adds to the baked light and near the
  camera can drown it out. When the queue ends, the status bar's "Baking N irradiance
  volume(s)" gives way to the outcome.
- **Dynamic volumes.** (For the editor's one-click level-wide setup and the quality
  presets, see *Performance › Dynamic GI quality*.) `relight_irradiance_volumes` bakes
  uploaded volumes again while the game runs, spread over frames (`renderer/gi_relight.rs`). A bake's probe costs six renders
  of the scene, most of it the CPU work of culling and recording draws; a relight cannot
  afford that for thousands of probes. But what a probe sees changes only when geometry
  moves; when lights change, only how it is lit does. So each probe first captures a
  *surface cache*: its six faces rendered once by `fs_surface` (the bake's captures, both
  faces drawn, without lights or shadows) into three words per texel: the distance to the
  surface as f16 (its sign bit flags the back of a one-sided surface; 0 is sky) and an
  8+8-bit octahedral normal; sRGB base colour and roughness, 8 bits each; emissive light
  as rgb6e5 (6-bit mantissas, shared exponent) with 4-bit metallic and 5-bit occlusion.
  Everything is rounded with interleaved-gradient dither, so the averages the harmonics
  take stay unbiased (the relight tests' errors did not grow from five words to three).
  Probes are captured in batches (`renderer/gi_surface.rs`): up to 64 probes' faces are
  the tiles of one atlas, drawn in one render pass from one frame plan whose draws are
  culled once by the box around every probe's reach, then per draw and face by the face's
  frustum. Each draw is one instanced call over its (draw, tile) pairs, `vs_surface` maps
  each instance into its tile (the fragment shader drops what spills over), and
  `cs_store` copies the atlas into one storage buffer slot per probe. A relight then
  shades the cache again: one frame planned around the box's centre (its sun cascades the
  bake's, see below, the last grown by the box's radius, its local lights the ones reaching the box, shadow
  caches kept between calls while lights and casters stay put) records only its shadow
  passes, and one compute dispatch (`gi_reshade.wgsl`, a workgroup per probe) evaluates
  every texel with the forward shader's own light functions (sun, directional, point,
  spot and area lights with their shadows, sky and ambient light, the volume of the pass
  before, emissive light and fog, as a capture's pixel), skips the sky to the sky pass's
  colour, and projects the result onto L1 harmonics as the bake does. Requests carry
  `captures` (probes captured per call: the ones not captured yet, then with `refresh`
  every probe again in turn) and `probes` (relit per call, nothing until every probe is
  captured). Passes go through two buffers in turn over `bounces`: the first sees the
  volume black, each later one the pass before. A relight of an unchanged scene therefore
  reproduces the bake: within 0.2% per probe without shadows. With them, sun shadows use
  the bake's cascade splits around the box's centre: omnidirectional cascades of one
  split have the same texel size and snap to the same world grid wherever they are
  centred, so a texel picks the cascade the bake picked (by its distance to its own
  probe) and samples the bake's texels; where that cascade does not reach the texel from
  the box's centre, the first one that does stands in (`tests/lighting.rs`: 2.8% on the
  worst probe of a sunlit room and 0.2% on average, against 6% and 0.7% with cascades
  fitted around the centre; with local, area and sky light, fog and an emissive block
  2.1% and 0.15%), and a light switched off
  leaves nothing behind. When the last pass ends its light becomes the volume's result,
  and every call moves what frames show towards it by `1 − e^(−dt / blend_time)`, snapping
  exactly once six time constants passed, so the new light fades in instead of popping;
  `restart` drops the passes done so far (the lights changed during them). Probes go in a
  fixed order per volume (a stride through the grid, coprime with the probe count), which
  is also the cache's slot order, so runs are deterministic; `skip_buried` leaves out the
  probes the uploaded bake marks as inside geometry (they are never captured). The cache's
  face size is the request's `resolution` up to `MAX_SURFACE_RESOLUTION` (16), halved
  until the cache fits one storage buffer binding (down to 4²); changing it, the set of
  probes or the box's transform captures every probe again. A bake with
  `IrradianceBakeSettings::surfaces` captures the cache of every probe outside geometry
  the same way after its bounces and reads it back (`take_irradiance_bake_surfaces`: an
  `IrradianceSurfaceData`, saved as a versioned file of the counts, the box, the face
  size, the fingerprint of the bake's probes and the texels, validated and bounded to
  1 GiB on load); `upload_irradiance_surfaces` fills a volume's cache from it so its
  relights start at once, or returns `Ok(false)` and leaves the probes to be captured
  when the grid, the box or the face size no longer match. A dynamic volume keeps three
  probe buffers (64 bytes per probe each), its cache (`6 × size² × 12` bytes per probe:
  18 KiB at 16², 4.5 KiB at 8²) and a few small buffers, and the renderer one capture
  atlas (`irradiance_volume_memory` includes them). Cost: a relight is one frame's shadow
  passes plus about 0.3 µs of GPU time per probe; a surface capture six renders of the
  scene (on the TPS demo about 0.2 ms of CPU in a batch and 0.7 ms of GPU per probe; see
  *Performance*).
- **Area lights.** Rectangles and discs (`AreaLightShape`), one- or two-sided, with a
  range. `intensity` is the luminous intensity straight in front of the panel (Ember units,
  like a point light's); the editor shows and takes it as the panel's total output in lumens
  (π · intensity per emitting face) with its luminance in nits (cd/m², for its size in the
  scene, entity scale included) next to it. Both terms integrate the polygon (a disc is an octagon of the same area) edge by
  edge. Diffuse light is its exact form factor. Specular light uses linearly transformed
  cosines (LTC; Heitz, Dupuy, Hill and Neubelt, SIGGRAPH 2016): in the frame of the normal
  and the view direction, the polygon is transformed by the fitted inverse matrix for the
  roughness and view angle, which turns the GGX lobe into a clamped cosine, so the lobe's
  integral is the transformed polygon's form factor, scaled by the fit's magnitude and
  Fresnel terms (`f0 · m + (1 − f0) · f`). Both are clipped at the horizon with the fit's
  sphere table. A glossy floor shows a rectangle as a rectangle, stretched towards the
  viewer; against a brute-force integral of the GGX lobe over the light
  (`glossy_reflections_of_area_lights_match_the_integrated_ggx_lobe`) the highlight is
  within about 12 %; the faint glow around it (a few percent of the highlight's brightness)
  is up to half as bright, as fitted cosines have shorter tails than GGX. The fit (`src/luts/ltc.bin`, two 64² RGBA tables from the paper's code,
  `selfshadow/ltc_code`, converted unchanged by `tools/make_ltc_table.py`; licence in
  `src/luts/LICENSE-ltc` and below) is uploaded as layers 1 and 2 of the 256² split-sum
  BRDF texture, so the forward shader needs no extra texture binding (it uses all 16): each
  texel's inverse matrix is scaled to fit half floats (only its direction matters) and the
  tables are resampled so the 256² grid reproduces the fit's bilinear lookup (`src/ltc.rs`).
  Each light integrates its corners twice (diffuse and specular) and takes one texture
  lookup; the lobe's frame and matrix are looked up once per pixel. Each edge's weight
  `θ / sin θ` is Hill's rational fit in `cos θ` (from the paper's code, within 0.001 %),
  which needs no inverse trigonometry and tends to 1 for vanishing edges, so thin strips and
  tiny lights keep their energy (an `acos` of a clamped dot product over-counts short
  edges). On an RTX 3080 at 1920 × 1080 with a glossy floor filling the view, 16 area
  lights cost 0.63 ms of opaque shading (the representative point it replaced: 0.60 ms).
  `intensity` is the luminous intensity straight in front of the light, like a point
  light's; `range` is measured from the nearest point of the shape, so a long strip lights
  its whole length. At most 16 area lights shade a frame (`MAX_AREA_LIGHTS`, those whose
  reach, range plus half diagonal, comes closest to the camera).
  In the editor, **Create → Light** makes a 2 × 1 m **Area Light**, a 1 m **Disc
  Light** or a 2 m × 5 cm **Light Strip**, hanging 2.5 m above the spot and shining
  down onto it; a selected area light shows its outline and arrows the way it shines
  (both ways when two-sided).

  **Area light shadows.** A light with `cast_shadows` joins the local shadow budget (ranked
  like point and spot lights, by its colour × intensity and its reach) and takes one
  perspective tile per emitting face, rendered from its centre along its normal: 150° wide
  (the hemisphere in front up to 75° off the normal, where its cosine falloff has dimmed it
  to a quarter; a wider perspective tile wastes its resolution at the rim), two tiles for a
  two-sided light. A rectangle longer than twice its width is cut into segments along its
  length (one per two widths, at most 4, `AREA_MAX_SEGMENTS`), each with its own tile(s)
  rendered from its own centre, so a 2.4 × 0.8 panel takes two views and a 4 × 0.1 strip
  four: one view from the middle of a long strip cannot see around a caster as the strip's
  ends do. When the atlas or the tile table has no room for the segments, the light takes
  one view per face (discs always do). Every tile is turned so its x and y follow the
  light's width and height. There is no texture slot left for a separate map, so the tiles
  share the point and spot lights' atlas, tile table (64 entries) and tile cache, and the
  light's uniform carries its first tile and segment count (`radiance.w` = first + 64 ×
  (segments − 1), −1 unshadowed). The shader filters each segment's tile with
  percentage-closer soft shadows (PCSS): a blocker search over the part of the tile where
  casters can hide some of the segment (8 taps), a penumbra from similar triangles — radius
  `size × (1/z_blocker − 1/z_receiver)` in the tile's units at distance 1, `size` being the
  segment's larger half side — and a 16-tap PCF kernel of that radius stretched to the
  segment's shape along the tile's axes (each axis between the local PCF radius and 24
  atlas texels; the five-tap early out of the point and spot lights applies). The segments'
  visibilities are averaged weighted by each segment's form factor from the point (how
  much of the light it brings; segments under 2 % are skipped), so a caster near one end
  darkens what that end lights and the shadow stretches along the strip as far as the
  strip reaches, sharp across it. Segmented lights use half the taps per segment (4
  search taps, 3 bisection steps, 8 kernel taps), so two segments cost what one view
  does. Depth textures cannot be read in OpenGL's shading language (`textureLoad` from a
  depth texture does not translate), only compared, so the blocker search bisects (4
  steps of 8 comparisons) for the blockers' median distance: the projection's depth is
  affine in 1 / distance, like the penumbra, so each step halves the range of penumbra
  widths left. Both sample patterns are turned per pixel by interleaved gradient noise, so
  wide kernels show fine noise instead of 16 offset copies of the hard shadow. The
  volumetric fog's light shafts take one comparison per froxel and segment. Against ray
  casting (a 3 × 0.1 strip 1.5 m over a thin plate and over a cube, `tests/lighting.rs`)
  the visibility on the floor is within 0.07 everywhere, where one view from the centre
  missed by up to 0.25 (a round penumbra the size of the strip spilling across it). The
  sandbox's 2.4 × 0.8 panel (two segments) casting shadows, seen from inside its Light Lab
  at 1920 × 1080 (`lighting_perf`), costs 0.38 ms of GPU time (1.00 → 1.38 ms), as much as
  its one view did before; unshadowed area lights only test their tile index.
- **Volumetric fog.** A froxel grid (`quality`: 16-pixel tiles with 32 or 64 depth slices,
  or 8-pixel tiles with 128) up to `distance` from the camera. The grid has at most
  `MAX_FOG_TILES` (160 × 90) columns × rows: larger views get larger tiles, so memory and
  cost stop growing with the resolution (High keeps its 8-pixel tiles up to 1280 × 720).
  The three froxel volumes (two injection volumes for the temporal blend, the integrated
  one) take 24 bytes per froxel, at most `LightingQuality::fog_memory_limit`:

  | Quality | Grid (at most) | Memory (at most) |
  |---------|----------------|------------------|
  | Low | 160 × 90 × 32 | 10.5 MiB |
  | Medium | 160 × 90 × 64 | 21.1 MiB |
  | High | 160 × 90 × 128 | 42.2 MiB |

  (Before the cap, 4K at High took 480 × 270 × 128, about 400 MiB.) The linear depth
  buffer (4 bytes per pixel) and the reflection history (8 bytes per pixel plus mips) add
  to this when the effects are on. One compute pass injects the
  density (with height falloff) and the light scattered towards the camera from the sun
  (through its cascaded shadows), the point and spot lights (through the local shadow atlas
  when they have a tile) and the ambient light, with a Henyey–Greenstein phase, jittered in
  depth every frame and blended with the reprojected previous frame. A second pass
  integrates along each view ray. The forward pass composites the result over opaque
  surfaces and the sky; transparents and particles look it up per fragment. The analytic
  fog still applies beyond `distance`.
- **Screen-space reflections.** Surfaces smoother than `max_roughness` march their
  reflection ray through the linear depth (16, 32 or 64 steps by `quality`, up to
  `max_distance`, `thickness` for hits) and read the hit from the previous frame's HDR
  image, reprojected; rougher surfaces read blurrier mips of it. That history is taken
  after the particles, or, with volumetric fog on, before the fog: the forward pass is
  split after the sky and the opaque scene and the sky are kept, unfogged (the reflecting
  surface fogs what it reflects along its own view ray; a fogged history fogged
  reflections twice). Transparents and particles are then not in the reflections (they
  fog themselves). The split costs a pass boundary, and with MSAA a second resolve: on the
  sandbox at 1920 × 1080 (RTX 3080, `lighting_perf`) reflections and fog together went
  from 1.31 to 1.38 ms without MSAA and from 1.60 to 1.71 ms with 4× MSAA. Analytic fog
  stays in the history (as in Godot, whose reflections read the fogged opaque image). Where the ray misses, the
  result fades to the reflection probes or the sky, also towards the screen edges, the end
  of the ray and the roughness cut-off. The steps are offset by a per-pixel noise that
  stays fixed from frame to frame: the reflections are not accumulated over frames, so a
  moving noise would make thin reflected objects flicker in a still image.
- **Screen-space GI.** One bounce of the light on screen (`RenderSettings::ssgi`, off by
  default; Unreal's SSGI and Godot's SSIL are the models). There is no albedo G-buffer in
  a forward renderer, so the effect computes *irradiance* and the forward shader applies it
  to each surface's diffuse colour like any other indirect diffuse light. Four compute
  passes run after the linear depth pass (`renderer/ssgi.rs`, `ssgi_*.wgsl`):
  *trace* (half resolution) marches 2, 4 or 8 cosine-weighted rays of 12, 16 or 24 steps
  per pixel (`quality`) through the linear depth, up to `max_distance`, with `thickness`
  for hits, and reads what a ray hits from the previous frame's HDR image (the reflection
  history, reprojected, from a blurred mip; so light bounces again every frame); *temporal*
  reprojects the last result and averages exponentially (weight 0.92, about 12 frames,
  while the view or the scene changes; once they have been still for a while every frame
  weighs the same until the weight reaches 0.975, about 40 frames, so a still view up
  close loses the blotches a dozen frames of a few rays leave), rejecting taps whose depth
  shows another surface; *denoise* runs an edge-aware 5×5
  à-trous filter twice (steps 1 and 2, depth and normal weights); *resolve* upsamples to
  full resolution guided by depth. The result's `rgb` is the hits' light averaged over all
  rays and `a` the fraction of rays that missed; the forward shader computes
  `rgb + a × irradiance` where `irradiance` is what it would have used anyway (an
  irradiance volume, the reflection probes or the sky), mixed in by `intensity`. Screen
  and probe light thus blend ray by ray: in a baked room the bounce of a moving lamp shows
  where its light is on screen, and the bake fills in the rest. The misses are also the
  occlusion, so SSAO does not run while SSGI is on: the forward shader's fragment stage is
  at its 16-texture limit, and the GI image takes the SSAO target's binding. The noise
  changes every frame with `temporal` (and stays fixed without it, so a still image is
  still); the first frame after enabling it, a resize or an MSAA change has no previous
  image, so `render_to_rgba` renders a warm-up frame, as for reflections. GPU cost: see
  *Performance*.
- **Settling.** `Renderer::settling` (and `SceneRenderer::settling`, which adds dynamic
  irradiance volumes still capturing, relighting or blending) says whether drawing the
  same view again would still change the image: SSGI or temporal fog has averaged fewer
  than 60 frames since the camera, the settings or the scene last changed, or eye
  adaptation has not reached its target (given up after 1200 frames). The renderer notices
  view and settings changes; `SceneRenderer` restarts the count when the world's change
  cursor moves (`Renderer::restart_settling`). A host that draws on demand keeps drawing
  while it holds; the count is also what lengthens SSGI's memory on a still view.
- **Binding budget.** The forward shader's fragment stage may sample 16 textures (the
  WebGPU limit). These features add two (the fog volume and the reflection history, in the
  lighting group at bindings 13–19) and the decal buffer one more (binding 24), for 16 in
  all: the forward shader is at the limit. The irradiance probes and the linear depth
  (written by a small compute pass after the prepass) are storage buffers instead.
  `gpu_util::FORWARD_SAMPLED_TEXTURES` pins the count (a test compares it with the
  shader's declarations, and another checks the particle pipelines, which share the
  lighting group); a new forward texture must replace one, or become a storage buffer or
  an array layer.
- **Allocation.** The froxel textures, the linear depth buffer, the reflection history and
  the GI buffers exist only while a view enables an effect; their pipelines compile on
  first use. The GI buffers are dropped when it is turned off (18 bytes per pixel, 37 MB at
  1920 × 1080, on top of the linear depth and the history it shares with reflections,
  about 15 bytes per pixel). Captures (reflection probes, bakes) and the data
  debug views skip these effects.

### Baked lightmaps

Irradiance volumes and screen-space GI cannot hold the sharp contact shading and bounce
colour of a level's static surfaces: a volume has a probe every metre or so, and SSGI only
sees the screen. Lightmaps store that light per surface texel. They are *Mixed* lighting:
the lightmap holds the **indirect diffuse light** (the sky occluded by the level, the
bounced light of the sun, point and spot lights, and glowing surfaces), and the lights'
direct light and shadows stay real time, so lights can still be moved and dimmed (only
their bounce is baked).

- **What is baked.** Every active, visible mesh whose `MeshRenderer::lightmap` is on
  (`MeshLightmap { enabled, scale }`, off by default; `scale` multiplies the scene's texel
  density for that mesh). Skinned meshes are left out: they move, so they stay dynamic
  and keep the volumes' and sky's light like every moving object (the editor says so
  under the checkbox). Meshes with levels of detail are baked level by level: each
  distinct level mesh gets its own lightmap (id `entity << 16 | level << 12 | draw`,
  level 0 keeping the plain ids; up to 16 levels of 4096 draws), the texels of level *n*
  see that level of the object and level 0 of everything else, and every other object
  sees level 0 (`BakeMesh::lod`, `lightmap/sources.rs`), so a coarse level is not baked
  dark inside its full-detail mesh. The drawn level picks its own lightmap. The scene's settings are `EnvironmentSettings::lightmaps`
  (`LightmapSettings { data, texels_per_meter, page_size, samples, bounces, denoise }`,
  8 texels/m, 1024² pages, 128 samples, 3 bounces, denoised by default).
- **Lightmap UVs** (`lightmap/uv.rs`). Generated at bake time in world space, so they
  follow the object's scale and need nothing from the model: triangles are welded by
  position and grown into charts while their normals stay within 50° of the chart's;
  each chart is projected onto its average plane, rotated to its smallest bounding
  rectangle (convex hull, rotating calipers) and sized at the texel density. Charts are
  packed with a skyline packer with 2-texel padding, one page per object; an object too
  large for a page shrinks by 0.8 until it fits. Vertices are split at chart seams, so each
  lightmapped object is drawn from its own *split mesh*, stored in the lightmap file.
- **Bake** (`lightmap/bake.rs`, `lightmap/trace.rs`). A CPU path tracer on all cores
  (rayon) over a binned-SAH BVH of every bake mesh. Charts are rasterized conservatively
  in UV space into a texel position/normal G-buffer. Per texel: cosine-weighted directions
  (an R2 sequence rotated per texel), next-event estimation of every light as the
  forward shader evaluates it (`lightmap/sources.rs`): the sun and directional lights
  (the primary sun's cookie projected along it), point and spot lights with the shader's
  range falloff, cone, IES profile (same nadir and 0° axes) and spot cookie, and area
  lights sampled at 4 random points of their rectangle or disc per shading point, one- or
  two-sided, in the shader's range window; then emissive hits, the sky, and up to 8
  bounces with Russian roulette after the first. Alpha-tested surfaces
  (`BakeMesh::alpha_mask`: base colour alpha × factor through the material's UV
  transforms, against the cutoff) block rays only where the shader keeps their texels;
  alpha-blended ones let light through, as they cast no shadow at runtime. A texel whose short rays mostly hit back
  faces is inside geometry and is dropped (no light leaking through walls). An edge-aware
  à-trous filter (chart, normal and position guided) removes the noise and the charts are
  dilated into their padding. The sky is read back from the renderer
  (`Renderer::lightmap_sky`: the prefiltered environment at roughness 0.25 into a 128 × 64
  map), so a bake lights with the sky the scene view shows. `BakeControl` reports progress
  and cancels between texel rows; bakes are deterministic.
- **Storage.** One file per scene, `scenes/<name>.lightmap` next to the scene
  (`LightmapData::to_bytes`, magic `EMBRLMAP`): the pages as RGB9E5 irradiance plus an
  RGBA8 dominant direction per texel, and for every baked draw its id
  (`entity << 16 | draw`), its *key* (FNV-1a of the mesh source and the transform to a
  millimetre) and its split mesh with lightmap UVs. Files are written with `atomic_write`
  and ship in exports like every project file.
- **Drawing.** `SceneRenderer` loads the file the scene names when the path or the file
  changes and uploads it (`Renderer::set_lightmaps`): texels in a storage buffer (the
  fragment stage is at its 16-texture limit, so bilinear filtering is done in the shader)
  and UVs in a view-group buffer read by vertex index. A draw of a lightmapped entity whose
  key and index count still match its lightmap uses the split mesh and
  `DrawData::lightmap`; in `ambient_light` the lightmap's irradiance replaces the volumes',
  probes' and sky's diffuse light, shaped by the dominant direction for normal maps
  (`irr × max(n·d + 0.5, 0) / max(n_vertex·d + 0.5, 0.1)`). Specular keeps the reflection
  probes and sky. An entity moved or changed since the bake is *stale*
  (`SceneRenderer::stale_lightmapped`, `stale_lightmapped_in` without a renderer) and
  draws with the volumes' and sky's light until the next bake. The Baked GI show flag hides
  lightmaps with the volumes.
- **Editor.** Scene Settings › Lightmaps (`gui/scene_settings/lightmaps.rs`): the summary
  (objects lightmapped, pages, file size, stale objects), **Bake lightmaps** with a progress
  bar, time left and Cancel, **Clear**, and the quality rows. The Mesh Renderer has
  **Lightmapped** and **Lightmap scale**. The bake (`core/lightmaps.rs`) is started on the
  editor's renderer by `lighting_bake::drive` and runs on worker threads while the editor
  stays usable; the result is saved as one undo step (the file and the setting). Play mode
  and loading another scene cancel it. Commands *Bake Lightmaps* / *Cancel Lightmap Bake*
  (Edit › Rendering, the command palette); RPC `lighting.bake_lightmaps`, `lighting.lightmap_status`,
  `lighting.cancel_lightmap_bake`, `lighting.lightmaps`, `lighting.set_lightmap_settings`,
  `lighting.clear_lightmaps`. View › Render mode › *Lightmap density* checks the texel
  density.
- **Limits.** Only diffuse indirect light is baked (no baked direct light, no specular
  from lightmaps). Area lights are not visible to bounce rays as glowing surfaces (their
  light reaches the bake through the surfaces they light). Vertex colour alpha does not
  cut out texels in the bake. Skinned meshes are never lightmapped. The bake runs on the
  CPU: a level with a few hundred thousand texels at 128 samples takes
  seconds to a minute on a desktop CPU.

### Lighting scenarios

A scene can keep several named lightings ("Day", "Night", "Power cut") over one layout
(`ember_core::lighting_scenarios`, saved in the scene's settings; Unreal's lighting
scenarios and Unity's baking sets serve the same purpose). A scenario records:

- the **environment** (sky, sun disc and time of day, ambient light, exposure and eye
  adaptation, fog, grading and the other post effects, SSAO/SSR/SSGI, the dynamic GI budget,
  and the lightmap file); anti-aliasing (MSAA, FXAA) stays shared, being a quality choice;
- every **light**: its components (colour, intensity, range, cones, shadows…), whether the
  light entity is switched on, and for directional lights the rotation (where the sun or
  moon stands). Where lights stand is layout and shared, like everything else in the scene;
- every irradiance volume's **baked file**.

The scene always shows the active scenario: editing the lighting edits it. Switching
(Scene Settings › Lighting Scenarios, `lighting.scenario_switch` over RPC,
`env.set_lighting_scenario` in scripts) first records the lighting into the scenario being
left, then applies the other one. **New** duplicates the current lighting under a new
name and makes it active, so the usual workflow is: set up the day, add "Day", add
"Night", make the night, switch back and forth. Bakes made while a scenario is active go
to files named after it (`scenes/level.night.7.irradiance`, `scenes/level.night.lightmap`),
so baking the night never overwrites the day's bounce light; the scenario remembers its
files. Every reflection probe recaptures when the scenario changes (static ones too), so
reflections follow. A light added after a scenario was recorded keeps its state when that
scenario is applied, until the scenario is left once (which records it).

Switching costs what loading the other scenario's baked files costs (each volume's file is
read and uploaded once and then cached by path; a lightmap file is reloaded) plus one
recapture of every probe; nothing else is rebaked.

### Particles

The renderer draws particles; it does not simulate them (the runtime does, see *Scene
integration*). A frame carries `FrameDesc::particles`, a flat `&[ParticleInstance]`
(`position`, `size` in metres, linear `color` with alpha, `rotation` in radians, flipbook
`frame`), and `FrameDesc::particle_batches`, ranges of it that share a texture (or none: a
procedural soft round dot), a flipbook grid and a `ParticleBlendMode`.

- **Culling and upload.** Particles with non-finite positions or colours or non-positive
  sizes are skipped and batch ranges are clipped to the slice; each batch is then culled
  against the view frustum by the bounds of its particles. Survivors become 64-byte instances
  (position + size, colour, flipbook UV rect, rotation and a textured flag) in one growable
  vertex buffer; at most 2²⁰ particles are drawn per frame (the rest are dropped with one
  warning).
- **Billboards.** `vs_particle` expands each instance into a quad facing the camera (built
  from the view matrix's right and up rows, rotated in the screen plane), so no geometry is
  uploaded per particle. Flipbook frames are read left to right, top to bottom.
- **Blending and order.** Particles render in their own pass after the forward pass (after
  opaque geometry, the sky and blended meshes), depth-tested against the scene depth without
  writing it. With MSAA they draw into the multisampled colour and depth, so the depth test is
  per sample and a silhouette in front of a particle keeps its anti-aliased edge; the colour
  is resolved after them.
  Additive batches use `One, One` (order independent, never darken; fog fades them out
  instead of tinting them). Alpha batches are premultiplied (`One, OneMinusSrcAlpha`) with fog
  applied like on surfaces, and their particles are sorted back to front by view depth every
  frame. Batches themselves are drawn back to front by the view depth of their bounds' centre,
  so separate effects layer correctly in the common case.
- **Textures.** A batch texture is any `TextureHandle` (sRGB colour); a destroyed handle falls
  back to the soft dot. Bind groups are cached per texture and dropped when the texture is.
  Flipbook lookups are clamped to their frame, inset by half a texel of the coarsest mip the
  sampler may blend, so neighbouring frames do not bleed in under bilinear filtering or
  mipmapping (until a frame is only a few texels wide in the sampled mip, where the mip
  texels themselves mix frames); the sampler clamps at the sheet's outer edges.
  Pipelines are created on first use per blend mode. Particles cast no shadows and are
  skipped by the data debug views (normals, roughness, ...); the overdraw view ignores them.
- **Soft particles.** With `ParticleBatch::soft_distance > 0` (clamped to
  `MAX_SOFT_DISTANCE`), each fragment fades with `smoothstep(0, 1, (scene depth − particle
  depth) / soft_distance)` in view depth, read from an `R32Float` copy of the scene depth
  made right before the pass (with MSAA, the farthest sample of the pixel: the per-sample
  depth test already hides the particle behind a silhouette, so the fade must not also fade
  the whole edge pixel). The pass does not sample its depth attachment, even read-only:
  wgpu records read-only depth attachments with a store operation, which Vulkan's
  synchronisation validation reports as SYNC-HAZARD-WRITE-AFTER-WRITE. Billboards that cut into the floor or a wall lose their hard
  intersection line. Both depths are linearized with the inverse projection, so
  perspective and orthographic views fade alike.
- **Lit particles.** `ParticleBatch::lit` (0–1) blends the particle colour from emissive
  (0, fire and sparks) to lit (1, smoke and dust): the sky's irradiance, the sun with its
  cascaded shadow, the extra directional lights and the local lights (with their range
  window, spot cones and atlas shadows) shade a camera-facing normal with wrapped diffuse
  (wrap 0.5), so a billboard is lit from behind as well, like a thin volume. Local shadows
  take one bilinear comparison per light, offset towards the light (like the volumetric
  fog's injection): a puff has no surface for a filtered penumbra, its own size and its
  neighbours blur the edge, and a 16-tap filter would be paid for every layer of overdraw.
- **Trails.** `FrameDesc::trail_points` holds the centre lines of trails and ribbons (world
  position, width, linear colour with alpha, texture coordinate `u` along the trail),
  `trail_strips` ranges of them (head first) and `trail_batches` ranges of strips that share
  a texture, a `ParticleBlendMode`, a soft distance and a lit amount. Each strip is expanded
  on the CPU (`trails::expand_strip`) into a camera-facing ribbon: at every point the side
  vector is perpendicular to the trail's tangent and to the direction to the eye (to the view
  direction for orthographic cameras), and it never flips sign between neighbours, so a
  strip seen edge-on twists smoothly instead of collapsing into a bow tie. Points that are
  not finite or have a negative width are skipped (strips with fewer than two drawable points
  draw nothing), coincident points are merged, ranges are clipped to their slices and at
  most 2¹⁹ points are expanded per frame (the rest are dropped with one warning). Each batch
  is culled against the frustum by its points' bounds. The strips use the particle pipeline
  layout and shading (`trails.wgsl` with `vs_trail`, `fs_trail_alpha`, `fs_trail_add`): the
  same blend modes, fog, soft fade and lighting as billboards; textures are sampled with a
  repeating sampler (U along the trail, V across), and untextured strips fade softly at their
  edges. Alpha strips are sorted back to front by their centre's view depth and the draws of
  billboards and trails are interleaved by depth, so a trail behind a smoke puff stays
  behind it.

  The expansion is the CPU cost of trails. Each strip gets its slots before expanding (two
  vertices per point, six indices per segment; the unused index slots of skipped points
  become degenerate triangles), so strips expand independently and straight into the
  upload data, on rayon's pool once a frame has more than 4096 points. The output is the
  same on any number of threads. Release numbers (`trail_expansion_cost`, 32-point trails,
  20 threads): 2,048 points 0.104 → 0.053 ms, 32,768 points 1.81 → 0.58 ms, 131,072 points
  8.0 → 3.3 ms, 524,288 points 33.4 → 11.7 ms. The large frames are then bound by writing
  the 152 bytes a point uploads (vertices and indices). Expanding on the GPU would upload
  the 36-byte points instead, but the side direction is chosen point after point along a
  strip, so it would still walk each strip in one invocation, and the culling and
  back-to-front order stay on the CPU. It would save about 0.8 ms of CPU per 32k points
  per frame (expansion plus the upload copy) and nothing measurable at the few thousand
  points that 16-point trails on a few hundred particles make, so it is not done.

- **GPU-simulated emitters.** `FrameDesc::gpu_particles` (`GpuParticleEmitter`) and
  `FrameDesc::gpu_particle_spawns` (`GpuParticleSpawn`) describe emitters whose particles
  live in a storage buffer the renderer keeps between frames (`gpu_particles.rs`,
  `renderer/gpu_particles.rs`). The caller spawns: every new particle arrives once, already
  in its pool slot, with its birth number (`serial`); the renderer keeps per pool the
  emitter clock it advanced to, the clear `generation` and the last birth it wrote, so a
  frame only *describes* the emitter and several renderers of one world (the editor's quad
  view) each keep their own pool in step. Per frame a compute pass (`cs_advance`, 64 per
  workgroup) advances the pool's active slots by the clock's progress (at most 1 s):
  gravity, drag, the turbulence field (a WGSL port of the CPU value noise, same constants)
  and the speed and spin curves, integrated like the CPU step; then `cs_spawn` writes the
  births the pool does not hold yet, so a particle born this frame is not advanced twice.
  Curves and the colour × alpha gradient arrive baked to 32 samples. The draw
  (`vs_gpu_particle` in `gpu_particles.wgsl`) expands every active slot into a billboard
  through the same `particle_billboard()` and fragment shaders as CPU particles (free slots
  are moved outside the clip volume); its pool and parameters share bind group 1 with the
  texture (bindings 9 and 10), which keeps the pipeline within four groups. GPU draws join
  the back-to-front interleaving of batches and trails by their emitter's centre; their
  particles are not sorted among themselves. Pools are keyed by `GpuParticleEmitter::pool`,
  recreated when the capacity changes (at most 2²⁰ slots) and freed after
  `GPU_POOL_GRACE_FRAMES` frames without a mention. `drawn_gpu_particle_slots()` and
  `gpu_particle_pool_count()` report them. The runtime side (slot accounting, which
  emitters qualify) is in `ember-runtime/src/particles.rs`; measured costs in
  [vfx.md](vfx.md#gpu-simulation).

### Skinning and morph targets

A `DrawItem` with `deform: Some(Deform { joint_offset, joint_count, weight_offset,
weight_count })` references ranges of `FrameDesc::joint_matrices` and
`FrameDesc::morph_weights`. Joint matrices are the mesh's palette *relative to the mesh*,
`inverse(mesh_world) · joint_world · inverse_bind`: the bind pose is the identity, so the draw's
`transform` still places the mesh, culling and normal matrices keep working, and the bind pose
renders exactly like the unskinned mesh (a GPU test compares the two). The runtime builds the
palettes from the joint entities each frame (as `ember_animation::joint_palette` does).
Each matrix is a `JointMatrix`: the top three rows of the affine 4×4 matrix (48 bytes; the
bottom row of a palette matrix is always `(0, 0, 0, 1)`), which the shader reads as a
`mat3x4` and applies as `vec4(p, 1) · M`. A crowd's palette is written, read for culling and
uploaded every frame, all bound by memory traffic (the upload by the bus to the GPU: about
4.5 GB/s into the staging memory here), so the dropped row is a quarter less of each.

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
(bindings 3 and 4), so instanced deformed draws of one mesh keep their own palettes. When
`FrameDesc::joint_matrices` fits the joint buffer's binding limit it is uploaded as given and
each draw indexes its own range (no per-draw copy: 5000 skinned characters are 5.8 MB of
palettes a frame); otherwise each draw's range is copied in turn. Ranges outside the slices or
non-finite matrices render the draw undeformed (a warning is logged once); morph weights are
clamped to ±16 and missing ones count as zero. The per-frame buffers stay within the device's
storage binding limit; draws beyond it render undeformed. Material bind groups are keyed by textures and UV
transforms; the cache is cleared when it exceeds 4,096 entries, so animated texture transforms
cannot grow it without bound.

**Culling bounds.** At mesh creation the renderer stores, per joint, the bind-pose box of the
vertices that joint influences, and per morph target its largest displacement. A deformed draw's
mesh-space box is the union of every joint box (grown by `Σ |wᵢ|·max_displacementᵢ`)
transformed by that joint's palette matrix: each skinned vertex is a convex combination of points
inside those boxes, so the box is conservative for any pose. It drives frustum culling, shadow
caster selection and transparent sorting. The boxes, the palette checks and the joints'
mirroring signs read nothing but the frame, so from 256 deformed draws (a crowd) they are
computed at once on rayon's thread pool before the (sequential) batching loop. Fewer deformed
draws, however many rigid ones surround them, are computed on the render thread: waking the
pool cost a level of 1,200 rigid meshes and two characters 0.2 ms a frame.

### Vertex colors and texture transforms

`COLOR_0` (RGB or RGBA, float or normalized integers) multiplies the base color and its alpha
(also in alpha-masked prepass and shadow coverage); meshes without colors are white.
Colors painted onto one instance (`MeshRenderer::vertex_paint`, the editor's Paint Mesh tool)
replace the mesh's own for that instance only: it draws its own copy of each painted part,
cached by the painted list (`render/painted_meshes.rs`); a list that no longer fits its part
(the model changed) is ignored, and skinned or morphed meshes keep their own colors.
`KHR_texture_transform` (offset, rotation, scale) is imported per texture slot and applied in the
fragment shader (`MaterialParams::uv_transforms`, order: base color, metallic-roughness,
normal, occlusion, emissive). A `texCoord` override other than 0 is reported and ignored.

### Node visibility and animation pointers

`KHR_node_visibility` is read at import: a node with `"visible": false` hides its whole
subtree, and the runtime spawns those nodes' meshes with `MeshRenderer::visible` off (scripts
can show them). Animation channels that target a `KHR_animation_pointer` (Godot 4 writes one
for every animated light energy, light range or node visibility) are skipped with a warning,
along with animations left without channels, so such files still load with their node
animations; both extensions may be listed in `extensionsRequired`.

### WebP textures and glTF physics

`EXT_texture_webp` textures are decoded from their WebP image (preferred over a PNG/JPEG
`source` fallback); a texture without a fallback is accepted even when the extension is
required. The decoder (`image_data::decode_rgba8*`) accepts WebP wherever it accepts PNG and
JPEG, with the same size limits.

`OMI_physics_body` and `OMI_physics_shape` (what Godot 4 exports for physics bodies and
collision shapes) are read into `GltfNode::physics` (`gltf_physics.rs`): a node's motion
(static, kinematic or dynamic, mass, initial velocities, centre of mass, gravity factor), its
collider shape and its trigger shape (box, sphere, capsule, cylinder, or the convex hull or
triangles of a mesh by index — collision meshes need not be drawn by any node). Malformed
shapes and references are skipped with a warning in `GltfScene::warnings`. The renderer keeps
no ECS knowledge: the runtime's `instantiate_model` adds the components (`model_physics.rs`).

### Import settings

Textures and models can have *import settings* next to them in `<asset>.import.ron`
(`ember_core::import_settings`). They belong to the project, not the editor: every load reads
them through the `AssetSource` (`ember_runtime::asset_import`), so the editor viewport, asset
previews, the player and exported games (the files are packed with their assets) load the
same thing. A missing file means the defaults (the editor deletes the file when settings return
to them); an unreadable one is reported and the defaults are used. Changing a settings file
hot-reloads the asset like changing the asset itself.

**Textures** (PNG/JPEG; the inspector shows them when an image is clicked in the Assets panel,
over RPC `texture.import_settings` / `texture.set_import_settings`):

| Setting | Values | Effect |
|---|---|---|
| `color_space` | `Auto` (default), `Srgb`, `Linear` | `Auto` follows the use: base colour and emissive slots sample sRGB, normal/metallic-roughness/occlusion slots linear, and an image whose name ends in a data-map word (`rock_normal.png`, `metal_rough.png`, `_nrm`, `_ao`, `_orm`, `_mask`, ...) is linear even in a colour slot. Only the last word counts, after resolution tokens (`_2k`), numbers, `gl`/`dx` and `map`: `rough_plaster_diff_2k.jpg` and `health_mask_color.png` stay sRGB, `rock_nor_gl_4k.png` is a normal map. `Srgb`/`Linear` force it |
| `max_size` | `None` (default) or 32–8192 (powers of two) | Images with a longer edge are downscaled on load, keeping the aspect ratio (colour in linear light with premultiplied alpha, data on its stored values). Big reductions first average whole blocks of texels down to twice the target, so an 8K image loaded at 1K needs a 64 MiB working copy, not 1 GiB |
| `mipmaps` | `true` (default) | Off: one level (pixel art, UI images shown at their size) |
| `compression` | `Auto` (default), `Off` | GPU block compression. `Auto` stores textures with mipmaps as BC7 (colour and data maps) or BC5 (textures in a normal-map slot): 1 byte per texel instead of 4, sampled directly by the GPU. Textures without mipmaps stay RGBA8 (pixel art and UI images keep exact texels). `Off`: always RGBA8 |

Filter and wrap are sampler settings, not image settings: they live on the material
(`filter`, `wrap_u`, `wrap_v`, and `texture_samplers` per slot) and glTF models bring their
own (see *glTF samplers*). Textures embedded in a glTF model (GLB buffers, `data:` URIs) take
their colour space from the material slot and their size and compression from the model's
`texture_max_size` and `texture_compression` (below). Image files referenced by an external
`.gltf` are assets of their own: when one has an `.import.ron`, its `color_space`, `max_size`,
`mipmaps` and `compression` apply inside the model too, and editing it reloads the model;
without one it follows the model like an embedded image.

**Texture compression** (`ember_renderer::texture_compress`, `ember_runtime::texture_cache`).
Compression is on by default because it quarters the video memory of every material (a 2K
texture with mipmaps: 21.3 MiB as RGBA8, 5.3 MiB compressed) and samples faster, at a quality
loss that is hard to see on photographic and painted textures (BC7 keeps all four channels;
BC5 gives each of a normal map's two channels the precision of a BC4 block). Encoding uses the
pure-Rust `texture-compressor` crate (deterministic, so cache and bundle entries are
reproducible; its *Balanced* effort), with mipmaps built on the CPU (colour in linear light with
premultiplied alpha, data as stored): on a 20-thread desktop a 2048² colour texture takes
0.24 s, a 2048² normal map 0.02 s (`cargo test --release -p ember-renderer --lib
compression_timings -- --ignored --nocapture`). Sizes that are not a multiple of four are
resampled to the nearest one first (block formats need whole blocks; UVs are unaffected).

Compressing once is enough: the result is stored in `<project>/.ember/cache/textures/` (one
entry per image and format, keyed by a hash of the image file's bytes, or of the decoded pixels
for embedded images, and of the settings, so a changed image or setting misses; written
atomically, validated on read). A cached texture is not even decoded on later loads. The
editor's live viewport never compresses on the UI thread: a texture without a cache entry is
uploaded as RGBA8 at once and compressed on the import pool, then swapped in (the status bar
shows *Compressing <image>*); asynchronous scene loads and the player compress on their worker
threads. Exports bake the entries into the bundle (`.ember/textures/`): every image for each
use the project's scenes, prefabs and material assets give it (the use picks BC7 or BC5),
unreferenced images for the use their name suggests, and every model's embedded images
(`ExportReport::baked_textures`). A bundle has no cache, so an image without a baked entry (a
texture only a script loads) is loaded as RGBA8 rather than compressed at every start.

Normal maps are read as two channels everywhere: the forward shader, decals and custom shaders
(`unpack_normal_map`) rebuild the third component from the first two, so an RGBA8 normal map
and a BC5 one shade the same. GPUs without BC support (`wgpu::Features::TEXTURE_COMPRESSION_BC`:
some mobile and web adapters; every desktop GPU has it) get RGBA8: the renderer reports it
(`Renderer::block_compression`), loads skip compression, and a compressed entry read by a
worker is replaced by the decoded image at upload. ASTC/ETC2 for such devices are not
implemented.

**glTF samplers.** Each glTF texture's sampler is imported into `GltfMaterial::samplers` (one
per slot) and from there into `MaterialParams::texture_samplers`: the magnification filter
decides between linear and nearest (the minification filter when the sampler has none; a
nearest mag filter with mipmapped minification still reads as pixel art), and `wrapS`/`wrapT`
map to repeat, clamp or mirror. Textures without a sampler use glTF's defaults (linear,
repeat). Materials extracted from a model (`.material.ron`) keep them: the sampler most of the
textured slots share becomes the material's `filter`/`wrap_u`/`wrap_v`, and slots that differ
get an entry in `texture_samplers` (omitted from the file when empty, so older material assets
load and save unchanged). The material inspector shows a *<slot> sampling* switch under the
material's filter and wrap for every textured slot, off by default (the slot follows the
material); on, the slot gets its own filter and wrap rows.

**Models** (`.glb`/`.gltf`; the *Import settings…* dialog of the asset's context menu, over RPC
`model.import_settings` / `model.set_import_settings`).

* **Scale and up axis are part of the asset**, like Unreal's import uniform scale: every load
  bakes them into the model's root nodes and their animation channels
  (`GltfScene::bake_root_transform`, after geometry processing so the cache does not depend on
  them), so every instance (placed before or after, by the editor, `world.spawn_model` or a
  prefab) shows the model at its import size with a root scale of 1. Placed instances keep a
  copy of each node's transform, so saving a new scale or axis in the editor re-bases the root
  nodes of the model's instances in the open scene (one undo step) and in the project's other
  scenes and prefabs on disk (`new × old⁻¹ × current`, so parts moved by hand keep their
  offset). Settings files written before this (`baked: false`, the field is absent) applied the
  transform to each placed instance's root and keep doing so until saved again, which moves
  the transform from the instance roots onto the root nodes.
* **Size check.** glTF is metres by specification, but centimetre and millimetre files are
  common. The import dialog lists each model's size, and the import settings show the size at
  the chosen scale; a model larger than 50 m or smaller than 1 cm gets a one-click suggestion
  (*This model is 154 m long. Import at 0.01 (1.5 m)?*), one over 10 m a gentler one
  (`model.dimensions`).
* **Materials** (`materials`, by glTF material, matched by name) are the model's material
  remap: the extracted (or picked) material asset that replaces each of the model's own
  materials for every instance in every scene. An instance can still override a primitive
  with a slot of its own (`MeshRenderer::material_slots`) or the whole mesh with a material
  asset; precedence: slot, material asset, inline override, remap, the model's own.
* **Shared materials on import.** With *Extract materials*, *Use existing materials* (on by
  default; `asset.import`'s `reuse_materials`) works like Unreal's "use existing": a model
  material named like a material asset the project already has (`Stone` and
  `Stone.material.ron`, case ignored, one in the model's own `<model>_materials` folder
  first) uses that asset, the artist's edits included, instead of a new copy, so a kit of
  wall, floor and door pieces sharing materials imports each once (the import report lists
  them as reused). Exporter default names (`Material.001`, `lambert1`, `Material #25`, an
  empty name) say nothing about the material, so those are shared only with an identical
  material (same values, textures with the same pixels). Textures only reused materials need
  are not written, and a name taken by a different file gets a free one. Untick it to give
  every model copies of its own.
* **Separate parts.** A file holding several separate models at the origin (a vehicle kit)
  can be split into one prefab per top-level part (*Split into separate models* in the import
  settings and the asset's context menu, `model.split`); the prefabs keep using the model's
  meshes and settings.
* `collision` (a box fitted to each mesh's bounds, its convex hull or its exact triangles, on
  every mesh entity except skinned ones) is added when the model is placed.
* `animation_sources` (*Animations from other models*): other models whose clips this one
  plays, retargeted onto its skeleton when its clips load; see
  [animation.md](animation.md#retargeting).

Geometry settings are applied by the glTF importer on every load
(`ParseOptions::processing`, `mesh_process`):

| Setting | Effect |
|---|---|
| `normals: Import \| Smooth \| Flat`, `smoothing_angle` | Smooth: angle-weighted vertex normals where faces meeting at more than the angle (default 60°) keep a hard edge; texture seams keep their own vertices. Flat: faceted. Both regenerate tangents |
| `tangents: Import \| Generate` | Regenerate tangents from normals and UVs (files with wrong tangents) |
| `optimize` | Merge exactly identical vertices (skin and morph data included), drop degenerate triangles, reorder triangles for a 32-entry vertex cache (Forsyth) and number vertices in first-use order |
| `texture_max_size` (`None` or 32–8192), `texture_compression` (`Auto`, `Off`) | Largest edge and block compression of the images embedded in the model (and of external images without settings of their own); see *Texture compression* above |
| `lod_count` (0–4), `lod_reduction` (0.1–0.9) | Generated levels of detail: each level keeps `lod_reduction` of the previous level's triangles (quadric-error edge collapse onto existing vertices, so every attribute, skin weight and morph delta is kept; borders and UV/normal seams only collapse along themselves; collapses that flip a triangle or pinch the surface are refused). They become sibling nodes `<node>_LOD1`... appended after the file's nodes (node indices stay valid), level by level (every node's `_LOD1`, then every `_LOD2`, ...), so a level's node index does not depend on the level count; `instantiate_model` groups them into a `Lod` like hand-made levels (same-named siblings pair up in document order). Nodes that already have `_LOD<n>` siblings keep theirs; the levels of meshes above 1,000,000 triangles reuse the full mesh (warning), so the node layout never depends on triangle counts |

Consumers that only need a model's structure (layouts for placement, clip libraries, physics
mesh colliders) parse with `ModelDetail::Layout`: the same nodes, generated levels pointing at
the original meshes, no processing work.

Processing runs on the import thread pool (`ember_runtime::asset_import::import_pool`, one
thread fewer than the machine has, so a frame's own parallel work never waits behind it):
primitives are processed in parallel, and the levels of detail of a primitive come from one
collapse sequence (each level continues from the previous one) instead of one simplification
per level. On a 20-thread desktop (release build, smooth normals, optimisation, four levels
at half the triangles each) a 126,000-triangle mesh takes 0.3 s (0.7 s before) and a
983,000-triangle one 2.8 s (6.7–7.7 s before); `cargo test --release -p ember-renderer --lib
processing_timings -- --ignored --nocapture` measures it.

Processing is cached: the first load after an import or a settings change processes the
geometry and stores the result in `<project>/.ember/cache/geometry/` (one entry per model,
written atomically; `ember_renderer::geometry_cache`). Later loads (scene opens, play, previews,
the player run from a project folder) read it back while the model's geometry, node structure
and settings are unchanged; the key is a hash of exactly that input, so stale entries are never
used, and a damaged entry is processed again.

**In the editor nothing waits for it.** The viewport's `SceneRenderer` loads models in the
background (`SceneRenderer::set_background_loading`, `render/model_loads.rs`): a model that is
not loaded yet is parsed, processed and its textures decoded on the import pool while frames
keep coming; it draws nothing until it is uploaded (a model being reloaded after a file or
settings change keeps drawing its previous version), and the status bar shows *Processing
<model> (n%)* meanwhile (`SceneRenderer::model_loads`). The UI thread only uploads the result:
the longest frame while a 983,000-triangle model with four levels first appears is about
0.14 s (the GPU upload), where the editor used to stop for the whole processing (3.0 s;
`cargo test --release -p ember-runtime --test import_settings freeze_times -- --ignored
--nocapture`). Offscreen renders (screenshots, `render.screenshot`, lighting bakes) wait for
the models their world uses, so they never miss one. Placing a model needs only its node
layout (`ModelDetail::Layout`, no processing). Asset previews and asynchronous scene loads
also process on the import pool.

**Exported games ship it processed.** A packed bundle has no cache, so the export bakes the
processed geometry of every model whose settings process it into the bundle
(`.ember/geometry/<model>.geom`, the cache entry format: magic, format version, the key of
the input, every length and index checked on read, at most 1 GiB per model; `ExportReport::
baked_models`). The game reads it instead of processing; an entry that does not match the
model and its settings (or is damaged) is ignored and the model is processed as before. A
model that cannot be baked is listed in the export's notes.

Placed instances store their levels in a `Lod` component by node index. Saving a model's
settings in the editor rewrites the `Lod` of its instances in the open scene (one undo step),
keeping their tuned screen sizes and culling; a `Lod` that also lists other meshes is left
alone. The project's other scenes and prefab files get the same rewrite on disk (atomically,
not undoable; the console lists the files), so their instances draw the new levels too.

### Model formats

The renderer loads glTF 2.0 (`.gltf` with its files, `.glb`). Other formats are converted
to `.glb` when they are imported, so the rest of the engine (import settings, LODs,
materials, bundles) only ever sees glTF.

**OBJ** (`obj_import::obj_to_glb`, `tobj` without its unsafe "merging" feature): faces are
triangulated, points and lines are dropped, every `o`/`g` object becomes a node with one
primitive per material (`usemtl`), UVs are flipped to glTF's top-left origin and missing
normals are generated smooth. The `.mtl` library and its textures are read next to the
`.obj` (by the referenced path, then by file name alone). MTL maps onto the metallic-
roughness model like this:

| MTL | glTF material |
|-----|---------------|
| `Kd`, `map_Kd` | base colour |
| `d` / `Tr` | alpha (below 1: alpha blending) |
| `Pr`, else `Ns` | roughness (`sqrt(2 / (Ns + 2))`, the Blinn-Phong equivalent) |
| `Pm` | metalness |
| `Ke`, `map_Ke` | emission |
| `norm`, or a `bump` map that is a normal map | normal map (grey height maps are skipped with a warning) |

PNG and JPEG textures are embedded as they are, other image formats are re-encoded to PNG.
`map_Pr`/`map_Pm`/`map_Ks`/`map_Ns` are not converted (reported as warnings). The editor
writes `<name>.glb` (not the `.obj`) into the project and lists the conversion in
`ImportReport::converted`; sizes are bounded (`MAX_MTL_BYTES`, `MAX_TEXTURE_BYTES`,
`MAX_VERTICES`, 1 GiB per `.obj`).

**FBX is not supported.** The only pure-Rust reader, `fbxcel-dom`, is pre-1.0, reads binary
FBX only, and has not been maintained since 2023; the robust option, `ufbx`, is a C library
that needs a C toolchain and unsafe FFI, which the engine does not take on for an import
format. Export FBX assets to glTF from the modelling tool (Blender: *File → Export → glTF
2.0*), which keeps skins, animations and PBR materials.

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

Filtering is the expensive part of switching skies (uploading the panorama and a few hundred
dispatches: about 5 ms for a 1K HDRI, 10 ms for 2K, 38 ms for 4K and 142 ms for 8K of CPU and
GPU time, release build). `Renderer::filter_environment` filters without switching and
`Renderer::set_filtered_environment` switches to a `FilteredEnvironment` (cheap to clone, the
textures are shared) without GPU work. An `EnvironmentFilter` does the same filtering with
pipelines of its own on any thread of the same device (`filter_and_wait` also waits for the GPU),
so a worker can prepare skies the drawing thread then switches to in well under a millisecond
(the editor's asset previews do, with panoramas scaled down by `RgbaF32Image::downscaled`).

#### Physical sky

`environment.physical_sky` (`ember_core::atmosphere::PhysicalSky`) computes the sky from
the primary sun like Unreal's Sky Atmosphere or Unity HDRP's Physically Based Sky, so moving
the sun changes the time of day. The model is Bruneton's: Rayleigh scattering (sea-level
coefficients 5.8/13.6/33.1 ×10⁻⁶ m⁻¹, 8 km scale height), Mie haze (4 ×10⁻⁶ m⁻¹, 1.2 km
scale height, Cornette-Shanks phase with `haze_anisotropy`), an ozone layer and a cheap
multiple-scattering term, single-scattered along 24 view and 8 sun samples per direction.
`SkyTable` integrates the sky once per sun direction into a 64×32 table whose rows crowd the
horizon; the runtime (`render::physical_sky_image`) expands it to a 512×256 panorama with the
sun disk (limb-darkened, `sun_size` degrees), multiplies it by the sun's colour × intensity
and uploads it like an HDRI, so the IBL, reflections and fog follow the sky. The panorama is
rebuilt only when a setting or the sun's quantized direction changes.

Settings: `air` (Rayleigh density, 0 = space), `haze` (Mie density; 30 is an overcast
whiteout), `haze_anisotropy`, `ground_color` (the ground below the horizon, lit by the sun and
the sky; under a low sun the haze over distant land keeps the horizon's glow for the first
tens of degrees below it, so a sunset seen from a platform is not a black void), `intensity`, `sun_disk`, `sun_size`, `drive_sun`, and the night: `stars`,
`moon`, `moon_intensity`. With `drive_sun` the primary directional light is filtered
through the same air (`PhysicalSky::sun_light`: transmittance normalised so a clear midday sun
keeps its colour, so it turns orange at sunset). The direct light fades out as the disk sets
(`PhysicalSky::sun_visibility`: whole from 0.5° above the horizon, gone 0.8° below it), so a
sun under the horizon never lights a wall. Night begins as the disk sets (`sun.y` under
−0.014, about −0.8°) and is whole at −4° (`PhysicalSky::night`, an ease-out: it rises fastest
just after sunset, where the sky's own light falls fastest), and moonlight fades in with it,
a cool light of `moon_intensity` times the sun's intensity shining from the moon
(`PhysicalSky::moon_direction`: opposite the sun in azimuth, at the sun's depth but never
lower than 25°, so moonlight at dusk comes from high enough to light anything). The Sunset
and Night presets light the ground about equally at the same exposure, and dusk between them
dips by less than two stops at the moment of sunset and stays within a stop of night after
(a test integrates the light on the ground across it); before, the moon came in late and low
and dusk was four stops darker than either. Meanwhile the sky shows stars and the moon over
a moonlit sky: the moon scatters through the same air as the sun, `moon_intensity` times dimmer and
cool, so a night scene has a dark blue sky and the ambient light that keeps its shadows from
going pure black (without the moon only a faint airglow is left).

The editor's Scene Settings › Sky & Ambient Light has a **Sky** row (Physical, Sky colour,
Gradient, HDRI map, Default) and presets (`scene.sky_preset`, `EditorCore::apply_sky_preset`):
Day, Sunset, Night, Overcast and Space set the physical sky, the Sun's elevation and intensity
(creating a Sun when the scene has none, keeping its compass direction) and the exposure in
one undo step; Studio sets a neutral grey gradient with a soft key light. *Sky colour* is a
gradient made from one colour (`SkyGradient::from_sky_color`): the horizon is a paler mix of
it and the ground a neutral grey of the sky's brightness, so a single pick never gives a
coloured floor.

Two settings change the ambient light without touching the visible sky:
`RenderSettings::ibl_tint` multiplies the diffuse and specular IBL (on top of `sky_tint`,
which tints both), and `RenderSettings::ambient_light` adds a constant radiance to the
diffuse and specular ambient of every surface, particle and fog froxel (Bevy's
`AmbientLight`; with `ibl_intensity` 0 it replaces the sky's ambient). Both are two vec4s
of the lights uniform, so they cost nothing per draw.

## Scene integration (runtime `SceneRenderer`)

- Decals: the `decal` component (`ember_core::decal::Decal`: `size`, `color`, `texture`,
  `normal_texture`, `normal_strength`, `max_angle` in degrees, `depth_fade`, `affect_color`,
  `affect_surface`, `roughness`, `metallic`, `surface_texture`, `emission` ×
  `emission_strength`, `emission_texture`, `sort`, `cull_mask`, `material`) of active
  entities becomes a `DecalDesc` (`crate::decals` in the runtime), box = entity transform ×
  `size`, in ascending entity order. A `material` asset replaces the colour (tinted by the
  decal's), maps, roughness, metalness and emission with the material's
  (`Decal::with_material`; one that does not load leaves the decal's own). A decal whose
  colour texture fails to load is skipped (the error is reported) instead of drawing a solid
  box; a failed normal, surface or emission map only drops that map. Created from the editor's Create menu (*Decal*, facing the surface
  it was placed on). Mesh renderers' `decal_layers` (default layer 1) and
  `double_sided_shadows` (default on; off culls back faces in shadow passes, Godot's
  single-sided shadows) become the draw's `decal_layers` and `single_sided_shadows`.
- Custom shaders: a material's `shader` (`builtin:<preset>` or a project `.wgsl`) and
  `shader_params` are compiled by the runtime's `ShaderCache` (`material_shaders.rs`): one GPU
  shader per reference, reloaded when the file changes, a magenta error material plus a
  console error with the line when it does not compile. Material assets' shaders and
  parameters merge like their other fields (inline parameter values win).
- Components: `directional_light`, `point_light` and `spot_light` (angles in degrees) all have
  `use_temperature` + `temperature` (Kelvin) and `cast_shadows`. The component defaults stay
  as scenes stored them, but lights made in the editor (Create menu, Add Component) cast
  shadows, every new light's intensity suits the scene's exposure (`core::light_defaults`, see
  "Light units"), and spot and area lights made from the Create menu hang between
  the camera and what the middle of the view shows, aimed at it (`commands::aimed_light_offset`),
  so they light the visible side of a wall instead of its back; the `camera` component has
  `orthographic`, `ortho_size` (half height), `exposure_compensation` and `override_grading` +
  `grading`. Scene `environment` settings mirror the renderer's (`fog`, `grading`,
  `color_lut` and `color_lut_input` (`Display` or `AcesCct`), `auto_exposure`, `msaa_samples`, `fxaa`, `sky_intensity`, `sky_tint`,
  `ibl_tint`, `flat_ambient_color` × `flat_ambient_intensity` (the renderer's
  `ambient_light`), `ibl_max_radiance` (unset: the HDRI is clamped to 20 when the scene has
  a shadow-casting sun, otherwise not at all; set: that limit, sun or not),
  `hdri_rotation` in degrees, `sky_gradient` (the colours and curves of the procedural sky
  used without an HDRI, Godot's `ProceduralSkyMaterial` formula; the runtime renders it
  with `vertical_gradient_equirect` and uploads it like an HDRI), `physical_sky` (see
  *Physical sky*; wins over `sky_gradient`, loses to `hdri`), `ssao.direct_lighting`, `shadows.local_*`).
- Material assets: a mesh renderer's `material_asset` (`.material.ron`, every `material`
  field optional) replaces its inline material and, for glTF meshes, the model's own
  materials. glTF meshes also have per-primitive `material_slots` (optional material
  assets; editor "Extract materials" and dropping a material on a part fill them). Each slot
  is keyed in `material_slot_names` by its glTF material (`material_slot_key`): the
  material's name when no other material of the model has it, `#<n>` for the n-th unnamed
  material and `#<n>:<name>` for the n-th material of a name several share (document order;
  a generated key that equals a real name gets more leading `#`). So a slot stays on its
  material when a re-export reorders the primitives or meshes, or adds and removes other
  materials; only reordering unnamed (or same-named) materials among themselves moves
  their slots. Slots apply to the coarser LOD levels' primitives with that material,
  including a level's own materials (extra slots past the node's primitives). Slots without
  a key (scenes written before keys existed) go by primitive index, and a LOD level
  uses the slot of the own primitive with the same glTF material
  (`MeshRenderer::material_slot_for`). The model's import settings remember extracted
  materials by key the same way (`ModelImportSettings::extracted_materials`). Precedence per primitive: slot asset, material asset, the inline material with
  `override_asset`, then the glTF's own material. `material_overrides` (`metallic`,
  `roughness`, `emissive`, `emissive_strength`, `normal_scale`, `occlusion_strength`,
  `uv_transform`, each optional) then replace single values of whichever material applies,
  keeping its textures (`lookdev::MaterialOverrides`). With an asset or the model's material
  the inline `base_color` still multiplies (tint), inline `emissive × emissive_strength` adds
  once to the material's own `emissive × emissive_strength` and a non-opaque inline
  `alpha_mode` overrides (fading); `lookdev::layer_material` is the shared rule the editor
  uses to show effective values. (Before material slots, a glTF model's emissive strength
  also multiplied the inline glow; it now adds the same way as on a material asset, so a
  glowing model tinted with an inline glow may look slightly different.) A LOD level drawn
  instead of the mesh renderer's own mesh uses the slot of the own primitive with the same
  glTF material (`ImportedNode::primitive_materials`); primitives whose glTF material the
  own node does not use keep the model's material. Assets are cached and re-read when their modification time changes (polled at most
  every 0.5 s as part of `SceneRenderer::reload_changed_assets`, alongside textures, models and
  the color LUT, or forced with `reload_changed_materials`);
  broken files are reported once through `take_errors` and the inline material is used.
- Material instances: a material asset with `parent` (a project path to another
  `.material.ron`) inherits every field from it except those named in `overrides`
  (`ember_core::material_instance`). The file still stores a full snapshot of its values,
  so tools that ignore `parent` read sensible values, but renderers resolve the chain (up to
  8 parents deep) when loading, so editing the parent updates every instance; the cache
  watches every file of the chain. A missing parent, a cycle or a chain that is too deep
  is reported once and the instance falls back to its own values. An override names a
  field (`roughness`) or, for `shader_params`, `shader_textures`, `layers` and `stylized`,
  one entry (`shader_params.tint`, `layers.clearcoat`), so an instance changing one custom
  shader parameter keeps inheriting the others.
  *Parameters* (Unreal's material parameters): a parent material may list the fields it
  exposes to its instances (`parameters: [(field, name, group)]`), inherited by every
  instance down the chain; without a list, instances show the standard PBR fields and the
  custom shader's parameters. The editor creates instances from the Assets panel's context
  menu, the material inspector's header ("Create material instance"), a material slot's
  "⋯" menu or a primitive's "Make instance for this object" in the entity inspector
  (`material.create_instance`, `material.instance_for`). An instance's inspector lists the
  parameters by group, each with an override checkbox (ticking or editing a value
  overrides it), its name highlighted while overridden and a reset arrow
  (`material.reset_override`); "All fields" edits the rest. A parent material edits its
  list under *Instance parameters* (`material.set_parameters`, `material.parameters`).
  Shared material assets (a slot, the material asset, or the model's extracted
  materials) are edited inline in the entity inspector, which says how many objects
  share the asset; double-clicking the material's header opens it.
- The color LUT asset is re-uploaded only when `environment.color_lut` or the file changes.
- Particles: the runtime simulates every `particle_emitter` on the CPU
  (`ember_runtime::particles`: `ParticleSystem` in the game loop, a preview system in the
  editor), keeping each emitter's live particles in a runtime-only ECS component
  (`ParticleState`) that never reaches scene files. `SceneRenderer` turns them into
  `ParticleInstance`s each frame (size and colour curves applied, local-space particles moved
  by the drawn transform, textures loaded like material textures) in ascending entity order,
  one batch per emitter; inactive entities are skipped. Component fields
  (`particle_emitter`): `play_on_start`, `looping`, `duration` (s, one cycle), `prewarm`,
  `start_delay`, `rate` (per second), `bursts` (`time`, `count`, `cycles`: repetitions per
  cycle, 1–1000 with 0 counting as 1, `interval`: seconds between them, 0 fires them
  together), `max_particles` (hard cap, the pool grows on demand; at most 100 000),
  `lifetime`, `speed`, `size`, `rotation` (degrees) and `angular_velocity` (degrees/s) as
  `{min, max}` ranges, `shape` (`Point`, `Sphere {radius, surface}`, `Cone {angle, radius}`
  around local +Y, `Box {half_extents}`), `direction_randomness` (0–1), `color` and optional
  `color_alt` (random between the two), `intensity` (HDR multiplier), `gravity` (world-space
  m/s²), `drag` (1/s), `size_over_lifetime` (curve keys `{t, value}`, empty = 1),
  `color_over_lifetime` (gradient keys `{t, color}`, empty = white), the multiplier curves
  `speed_over_lifetime` (scales the motion along the velocity), `spin_over_lifetime`,
  `alpha_over_lifetime` (× the gradient's alpha) and `rate_over_time` (× `rate`, over the
  emission cycle; sampled at the middle of each step's emission window), `noise`
  (turbulence: `strength` in m/s², 0 = off, `frequency` per metre, `scroll` per second,
  `octaves` 1–4; deterministic value noise sampled at the particle's position in its
  simulation space, added to the acceleration), `texture` (a project image, or a built-in
  `builtin:soft|smoke|flame|spark|dust` generated by `ember_runtime::particle_textures`,
  uploaded once per renderer and never loaded from disk; `builtin:flame` is a 4×4
  flipbook that loops), `flipbook`
  (`columns`, `rows`, `fps`: 0 = once over the life, `random_start`), `blend` (`Additive` or
  `Alpha`), `space` (`World`: particles stay where emitted; `Local`: they move with the
  entity), `seed` (0 derives one from the entity id) and `unscaled_time`. The entity's scale
  stretches the emission shape; speeds and gravity stay in world units in both spaces, and
  `size` ignores the scale. World-space particles spawn at the drawn (physics-interpolated)
  pose. `prewarm` simulates the longest particle lifetime, so a looping effect starts with
  every particle a steady effect shows. Every value is clamped or replaced when non-finite,
  and one update's work is bounded whatever the settings and the step: births older than
  the longest lifetime are skipped without simulating them, burst repetitions before the
  step are not walked and at most `max_particles` spawns are attempted per emitter and step.
  Looping emitters wrap their cycle clock, so they keep their rate however long they run.
  Unused curves and turbulence are skipped by the update (no per-particle cost).
  The update does not allocate once each emitter's pool has grown
  (`tests/particles_alloc.rs` enforces it). Curves (`size_over_lifetime` and the trail
  curves) have an `interpolation`: `Linear` (the default, and what older scenes load as)
  or `Smooth`, a monotone cubic (Fritsch–Butland tangents, flat at the ends) that eases
  between keys without overshooting them.
- Mesh particles: `particle_emitter.mesh` (`None` by default) draws each particle as a mesh
  instead of a billboard: `mesh` (a `MeshSource`: a primitive or a glTF node), `material`
  (optional `.material.ron`; without it primitives are white and glTF nodes keep their own
  materials), `align` (`Random`: each particle turns about its own random axis by its
  rotation and spin; `Velocity`: the mesh's -Z points along the motion, rolled by the
  rotation) and `cast_shadows`. The size (with `size_over_lifetime`) scales the mesh
  uniformly; the particle colour (start colour × `color_over_lifetime`, clamped to 0–1)
  tints the material's base colour, alpha included (use a `Blend` material to fade meshes
  out), and `intensity` scales the material's emission. Each emitter (per mesh primitive)
  reaches the renderer as one `InstanceBatch` over `FrameDesc::mesh_instances` (a
  `MeshInstance` is a transform and a tint): the renderer resolves its mesh, material and
  pipeline once, writes every instance's draw data in one loop and culls, sorts and
  shadow-casts the batch as one object, so it is one instanced call per pass, lit, shadowed
  and fogged like any mesh (`ember_runtime::particle_meshes` computes the transforms;
  local-space emitters carry them with their drawn position and rotation, not their scale).
  At most `MAX_FRAME_MESH_INSTANCES` (131 072) instances are drawn per frame, fewer when the
  device's storage-binding limit is small; the rest are dropped with one warning.
- Trails: `particle_emitter.trails` (off by default): `enabled`, `mode` (`PerParticle`:
  each particle records its path; `Ribbon`: one strip through the live particles, newest to
  oldest), `max_points` (2–64 per trail), `min_distance` (metres moved before a point is
  recorded), `lifetime` (seconds a point lasts), `width`, `inherit_size` (× the particle's
  size), `width_over_trail` (curve, 0 = head, 1 = tail), `inherit_color` (× the particle's
  colour), `color_over_trail` (gradient), `texture`, `texture_mode` (`Stretch` once over the
  trail or `Tile` every `tile_length` metres) and `show_particles` (off: only the trails
  draw). Per-particle trails live in a ring pool per emitter (`ember_runtime::particle_trails`)
  that reserves room for `max_particles` trails when they are switched on and is capped at
  2²⁰ points, so recording and extraction do not allocate in a steady state either; a
  trail ends with its particle. The emitter's blend mode, soft fade and lit amount apply to
  its trails.
- Particle lights: `particle_emitter.lights` (off by default; Unity's Lights module):
  `enabled`, `ratio` (0–1 share of the particles that carry a light), `max_lights` (per
  emitter, at most `MAX_PARTICLE_LIGHTS_PER_EMITTER` = 64), `range` (m), `size_affects_range`
  (× the particle's current size), `intensity` (like a point light's), `use_particle_color`
  (start colour × `color_over_lifetime`; off uses `color`) and `alpha_affects_intensity`
  (lights fade with their particles). Each selected particle becomes a shadowless
  `PointLightDesc` at its drawn position (`ember_runtime::particles::extract_lights`).
  Which particles carry one is a hash of their birth number (`Particle::serial`), so
  turning lights on does not change the random stream, and the oldest selected particles
  keep their lights while the emitter is over its `max_lights`, so lights do not jump. Across
  emitters at most `MAX_PARTICLE_LIGHTS` (32) are kept per frame, the nearest to the camera,
  and only in the point-light slots the scene's own lights leave free: an effect never
  turns off a placed light. They light meshes, lit particles and volumetric fog like any
  point light.
- Collisions: `particle_emitter.collision` (off by default): `enabled`, `planes` (up to 8
  infinite world-space planes `{point, normal}`; particles stay on the side the normal
  points to, and one spawned behind a plane is pushed out), `colliders` (also hit the
  physics colliders on `layers`, a physics layer mask), `radius` (how far from a surface a
  particle rests), `bounce` (0–1: share of the speed into the surface kept), `friction`
  (0–1: share of the speed along the surface lost per hit), `lifetime_loss` (0–1: share of
  the lifetime lost per impact) and `kill_on_hit`. Each step tests the segment a particle
  travelled (`ember_runtime::particle_collisions`), so fast particles do not tunnel
  through thin walls: planes analytically, colliders with one rapier ray cast per particle
  (deterministic for the same physics world; at most `MAX_COLLISION_QUERIES` = 4096 per
  emitter and step, taken round robin so every particle is tested in turn when there are
  more). The earliest surface wins; the particle is placed `radius` in front of it and its
  velocity reflected. Contacts slower than `MIN_IMPACT_SPEED` (0.5 m/s, e.g. a particle
  resting on the floor) are not impacts: they cost no lifetime and fire no collision
  sub-emitters. The game loop collides with the physics world as the frame's last step
  left it; the editor's preview, script prewarms and other updates without a physics world
  (`ParticleSystem::update`) collide with the planes only. A depth-buffer collision tier
  was not chosen: it would depend on the camera and the GPU, and miss what is off screen.
- Module stack: `particle_emitter.modules` (up to 32 `{module, enabled}` entries;
  `ember_core::particle_modules`) orders and switches the emitter's modules within their
  stages (Emitter, Spawn, Update, Events, Render). Built-in modules (`SpawnRate`, `Shape`,
  `Gravity`, `SizeOverLife`, `Sprite`, ...) are unit variants whose settings are the fields
  above; stackable ones carry theirs (`{"Force": {"acceleration": [0, 2, 0], "local":
  false}}`, `AddVelocity`, `Attractor`, `Vortex`, `TurbulenceLayer` (a `noise`),
  `SpeedLimit`). An empty list is the classic stack (required modules plus every built-in
  in use, in the historical order), so older scenes play unchanged; a built-in in use but
  missing from a saved list runs at the end of its stage. The simulation compiles the stack
  into fixed spawn and update programs each step (`ember_runtime::particle_stack`), so
  custom stacks stay allocation-free; only the classic stack runs on the GPU
  (`ParticleEmitter::has_plain_stack`). Guide: [vfx.md](vfx.md#the-module-stack).
- Sub-emitters: `particle_emitter.sub_emitters` (up to 8): `trigger` (`Birth`, `Death` of
  age or by a hit, `Collision` impacts), `emitter` (the entity whose `particle_emitter`
  spawns, usually a child with `play_on_start` off; the edit-mode preview does not auto-play
  targets either), `count` (particles per event, at most 100), `inherit_velocity` (0–1) and
  `inherit_color` (multiplies the start colour). The target emits from its own shape,
  rotated like its entity, centred on the event, in its own space. Each emitter records at
  most `MAX_SUB_EMITTER_EVENTS` (1024) events per frame; once every emitter has stepped, the
  events are applied emitter by emitter in ascending entity id, so runs stay reproducible.
  Particles a sub-emitter spawns fire their own sub-emitters a frame later (a chain, even
  an emitter targeting itself, advances one hop per frame and is capped by
  `max_particles`). Script bursts fire birth sub-emitters at the next update. Events of
  inactive targets, or targets that never ran, are dropped. Sub-emitter references are
  entity references: prefab instantiation and scene copies remap them like joint targets.
- Editing particles: the inspector's Particle Emitter card edits curves in a graph (drag a
  key, or drag the line to add a key there and move it; click selects a key, whose exact
  age and value are in the row below, and ‹ › in the toolbar step through the keys; double-click adds or
  removes; right-click and Delete remove; the toolbar sets Linear/Smooth and applies presets:
  Constant, Grow, Shrink, Fade in, Fade out, Pulse, Ease in, Ease out) and gradients on a bar
  with draggable key markers (same selection, add and remove gestures, presets such as
  Fire, Smoke, Sparks, Magic and Rainbow). The rate, speed, spin and opacity curves read
  "(off)" until they have keys and have a **Turn off** button; turbulence shows its settings
  once it has a strength; **Built-in** picks a generated texture and sets its flipbook
  layout. The artist guide is [vfx.md](vfx.md). *Mesh particles*, *Trails* and *Collision* each
  start with one checkbox and show their settings once switched on; *Sub-emitters* is a
  list with an entity picker per entry.
- Level of detail: a `lod` component lists coarser meshes for an entity's mesh renderer
  (`levels: [{mesh, screen_size}]`, at most 8; the mesh renderer's own mesh is LOD 0 and its
  material applies to every level), plus `cull_screen_size`, `cull_distance`, `hysteresis`,
  `fade_time` and `force_level`. During extraction `SceneRenderer` measures the bounding sphere of the
  LOD 0 bounds under the drawn transform against the view's camera: its screen size is the
  fraction of the view height the sphere's diameter covers (`r / (d · tan(fov/2))`, or
  `r / half_height` for orthographic cameras). Level `i` is used while the size is below
  `levels[i-1].screen_size` (thresholds are made non-increasing), nothing is drawn below
  `cull_screen_size` or beyond `cull_distance`. To stop popping at a boundary the previous
  frame's choice is kept per entity and per view (the live view of `render` and the
  offscreen captures of `render_to_rgba` remember separately, so a screenshot from another
  camera does not disturb the viewport): a finer level only returns once the
  size exceeds its threshold by `hysteresis` (default 10 %), and a distance-culled object only
  reappears inside `cull_distance / (1 + hysteresis)`. In the live view a switch
  **cross-fades** over `fade_time` seconds (default 0.25, at most 5; 0 switches instantly):
  both levels draw, the new one with `DrawItem::fade = t` and the old one with `-t`, and the
  mesh shader discards each pixel by interleaved gradient noise, so the two cover
  complementary pixels (a screen-door fade: both stay opaque, depth-tested and shadowed,
  with no transparency sorting). Fading draws use the alpha-masked pipelines. A switch back
  mid-fade reverses from where it was. Fades advance by the time between live frames
  (capped at 0.1 s) or a fixed step (`SceneRenderer::set_lod_fade_step`);
  `SceneRenderer::lod_fade(id)` reports one in progress. Screenshots, offscreen captures and
  editor previews switch instantly. Shadows use the chosen mesh too. Reflection probe
  faces, irradiance bakes and dynamic volumes' surface captures choose levels from their
  capture point instead (see *Levels of detail in captures*). A
  coarser glTF level is skinned only when it uses the same skin as LOD 0. Model import groups
  sibling nodes named `<name>_LOD0`, `<name>_LOD1`, ... (case-insensitive; a plain `<name>`
  sibling counts as LOD 0) into one entity with a `lod` component (thresholds 0.5, 0.25, ...);
  the coarser nodes get no entities unless they have children, are skin joints or the model
  is animated. Coarser levels are drawn with LOD 0's transform (the entity's), so their
  nodes should share LOD 0's placement in the model. `SceneRenderer::lod_choice(id)` reports
  what the last frame drew. `force_level` is authored data that ships with the game; the
  editor previews a level with `SceneRenderer::set_lod_overrides` instead (transient, never
  saved).
- Stylised shading and depth of field: a material's `stylized` (`toon_bands`,
  `band_smoothness`, `toon_specular`, `rim_color`, `rim_strength`, `rim_power`,
  `outline_width`, `outline_color`) and a camera's `depth_of_field` (`enabled`,
  `focus_distance`, `f_stop`, `max_blur`, `quality`: `Low`, `Medium`, `High`) map straight
  onto `MaterialParams::stylized` and `CameraDesc::depth_of_field`. Material assets carry
  `stylized` like any other material field. A particle emitter's `soft_distance` (0–100 m)
  and `lit` (0–1) map onto its batch.
- Reflection probes: a `reflection_probe` component (`size`: full box size in local units,
  `box_projection`, `blend_distance` in world units, `intensity`, `resolution`: 32, 64, 128,
  256 or 512, `priority`, `update`: `Static`, `OnChange` or `Realtime`, `faces_per_frame`:
  1–6) on an entity. `SceneRenderer` keeps one capture per probe entity
  (`render_effects::ProbeCache`): a probe is captured from the entity's drawn position when
  it first appears, when it moves (more than 1 mm; at most every 0.3 s while it keeps moving) or its
  resolution changes, and on `bake_reflection_probes()` (the editor's *Bake Reflection
  Probes*, which also reaches the screenshot renderer through `sync_probe_bakes`). A live
  frame (`render`) runs at most one capture (`MAX_CAPTURES_PER_FRAME`), so a bake or a level
  with many probes spreads over frames instead of stalling one; screenshots
  (`render_to_rgba`) capture everything due at once and are never throttled, so they never
  show a stale probe. Captures choose levels of detail from the probe's position (see
  *Levels of detail in captures*). Probes
  should not move during play: a moving probe recaptures every 0.3 s and its lighting jumps.
  The scene's `environment.reflection_probes` sets the budgets: `max_per_frame` probes
  shaded per frame (1–8, default 4; `RenderSettings::max_reflection_probes`) and
  `face_budget` faces of dynamic refreshes per live frame (0–24, default 6; Scene Settings
  → *Reflection Probes*, `env.set_reflection_probes_per_frame` and
  `env.set_probe_face_budget` in scripts).
  `OnChange` and `Realtime` probes are also refreshed a few faces per frame (see
  *Reflection probes*, *Refresh*): `OnChange` when the world's change log shows an edited
  mesh, blockout, decal or point, spot or area light inside the box (grown by the blend
  distance), an edited directional light or a despawned entity; `Realtime` all the time.
  Inactive or removed probes are destroyed. The box follows the entity's rotation and scale.
  A scene without probes or volumes costs no extra activation scan per frame.
- Lighting (`render_lighting`): an `irradiance_volume` component (`size`: full box size,
  `probe_counts`, `bounces`, `resolution`, `blend_distance`, `intensity`, `priority`,
  `auto_normal_bias` / `normal_bias`, `data`: the baked `.irradiance` file, `update`:
  `Static`, `OnLightChange` or `Realtime`) and an
  `area_light` component (`shape`: `Rectangle` or `Disc`, `width`, `height`, `color`,
  `intensity`, `range`, `two_sided`, `use_temperature`, `temperature`, `cast_shadows`;
  the light lies in the entity's XY plane, faces −Z, and the entity's scale sizes it).
  `LightingCache` uploads each
  volume's file once (at most 4 MiB, reloaded when the file changes on disk, a bad file
  reported once) and gathers the active
  volumes and area lights each frame; component queries visit only entities that have them,
  so scenes without them pay nothing. A file no volume refers to any more (a re-bake, an
  edited `data` path, a deleted volume) is released at the next frame, and a `data` path
  that is not a valid project path is reported once, not every frame.
  A dynamic volume (`update` other than `Static`) gets an upload of its own (its file, or
  black probes when unbaked), made again when its file or, unbaked, its probe counts
  change and freed when it becomes static or its entity goes. Live frames
  (`extract_frame`, after the reflection probes) relight them within
  `environment.dynamic_gi` (`probes_per_frame`, 0–65,536, default 1,024, shared evenly
  among the volumes that want probes, the rounding rotating in ascending entity order;
  `captures_per_frame`, 0–64, default 1, shared the same way among the volumes that are
  not captured yet and the `Realtime` ones, which keep capturing their probes again in turn;
  `blend_time`, 0–60 s, default 0.5): a volume captures its probes' surfaces from the frame
  it is first shown, so an `OnLightChange` volume is ready before its lights change, and
  relights nothing until they are all captured (`SceneRenderer::irradiance_relight_warm`);
  then `Realtime` volumes relight all the time (never restarted, so lights that
  change every frame do not starve them), `OnLightChange` volumes from a change until a
  relight that began after it ends (a change during one restarts it; an unbaked volume is
  relit once when first seen). A change is any difference in the extracted directional
  lights, the point, spot and area lights whose range reaches the box (position, colour,
  intensity, range, shadows), or the sky and ambient settings: a script dimming a lamp
  counts. Moving geometry does not (use `Realtime`). Screenshots (`render_to_rgba`) do not
  relight. The volume's bounces and capture size come from its component. The editor's
  bake of a dynamic volume also saves its probes' surface captures next to the volume file
  (`scenes/level.7.surfaces` for `scenes/level.7.irradiance`,
  `ember_core::lighting::irradiance_surfaces_path`; outside the undo history, deleted by a
  bake without them; exports pack it like any project file). A baked dynamic volume loads
  it when first shown and is warm at once, if the file belongs to the same bake (it
  records the fingerprint of the `.irradiance` file, so one left over from an undone bake
  is ignored) and still fits (box, grid and capture size); a broken one is reported once,
  and either way the probes are then captured as usual. The file reloads with the volume
  file when it changes on disk.
  `SceneRenderer::start_irradiance_bake` / `step_irradiance_bake_within(budget)` bake one
  volume entity over frames: the number of cube faces per step follows from the measured
  cost of the previous ones (at least one face). The
  scene's `environment.volumetric_fog` and `environment.ssr` map onto the render settings.
- Post-process volumes: a `post_process_volume` component (`global`, `size`,
  `blend_distance` in world units outside the box, `priority`, `weight`, `grading`,
  `overrides`). `overrides` (`GradingOverrides`) holds one flag per grading field
  (`exposure_compensation`, `temperature`, `tint`, `contrast`, `saturation`, `lift`, `gamma`,
  `gain`, `lut_strength`, `vignette_intensity`, `vignette_smoothness`,
  `chromatic_aberration`, `grain_intensity`; all off by default, e.g. `overrides:
  (temperature: true, vignette_intensity: true)`), like the per-property checkboxes of Unity
  and Unreal volumes. Before each frame the volumes are blended over the scene's grading at
  the camera position, in ascending priority (then entity id): each lerps only its
  overridden fields towards its own by `weight × influence`, where influence is 1 inside the
  box (or everywhere when `global`) and falls linearly to 0 at `blend_distance` outside it;
  the other fields keep the value from the scene and the volumes below, so a vignette-only
  volume layers on the scene's look. A volume without overrides does nothing. In the editor,
  editing a volume's value turns its override on, and a preset or profile applied to a volume
  overrides every field. A camera with `override_grading` keeps
  its own grading. The result is the view's `CameraDesc::grading`, so volumes cost nothing on
  the GPU. Gradings can be saved as `.grading.ron` profiles (one `ColorGradingSettings`,
  written atomically, at most 64 KB, refused from the file size before it is read) and
  reused; built-in presets: Neutral, Warm,
  Cool, Noir, Vibrant, Bleach bypass, Cinematic and Vintage
  (`ember_core::render_features::GradingPreset`).
- `SceneRenderer::set_debug_view` selects the debug view of the following frames (the editor
  RPC `render.screenshot {view}` uses it). `render` passes the real time between frames as
  `delta_time`; `render_to_rgba` adapts instantly.

## Resource lifetime and resizing

- Size-dependent targets (depth, normals, HDR, AO ×2, bloom chain, LDR) are recreated lazily
  when `render` sees a new `width × height` (with a render scale, the scaled size; the
  intermediate render-scale target exists only while the scale is not 1). Render several views of different sizes (an editor
  viewport and a game view) through separate `Renderer` instances to avoid recreating targets
  every frame.
- The shadow map is recreated when `cascades` or `resolution` changes. The local shadow atlas
  is created when a frame first needs a tile, kept while local shadows stay enabled (resized
  when the atlas setting changes) and released when they are disabled. MSAA targets exist only while `msaa_samples > 1`.
- Depth-of-field targets are created when a view first enables it (and with each resize after
  that). The reflection probe atlas is created for the first probe and released when the
  last one is destroyed; each probe keeps only its filtered cubes
  (`reflection_probe_memory` reports the total).
- Volumetric fog and reflection targets are created when a view first enables them
  (`screen_effects_memory` reports them). Irradiance volumes keep one storage buffer each
  (a dynamic one three more and its surface cache, from its first relight request until it
  is destroyed);
  the frame's volume buffer grows with the largest selection. A bake's capture targets and
  harmonic buffers live only while it runs.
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

## Portability

The renderer runs on any adapter that meets the WebGPU default limits, on every wgpu backend:
Vulkan, DirectX 12, Metal and OpenGL / OpenGL ES (the fallback of GPUs without a modern API).
On OpenGL Ember builds a patched wgpu-hal (`third_party/wgpu-hal`, see its README): upstream
cannot sample multisampled textures there (MSAA frames were black), copies only the first layer
of a multi-layer copy and no cube map (reflection probes), binds 3D storage textures one slice
deep (volumetric fog rendered nothing), panics when two devices of one instance are used from
two threads (and stops drawing once another device of the instance is created), and asks desktop drivers for exactly OpenGL 3.3, which NVIDIA's driver returns
without cube-map arrays. The patch fixes all of these; `tests/opengl.rs` checks each fix with a
readback on an OpenGL-only instance, whatever backend the machine prefers.
Optional hardware features only add things: adapter-specific MSAA counts (else 4x),
timestamp queries (else no GPU pass times), 32-bit float colour targets (else the soft-particle
depth copy is `R16Float`). Rules for shaders, all enforced by the check below:

- Depth buffers read with `textureLoad` bind as `texture_2d<f32>` /
  `texture_multisampled_2d<f32>` with an unfilterable-float layout (`DEPTH_AS_FLOAT`), never
  `texture_depth_*`: GLSL cannot load from depth textures. Shadow maps sample with comparison
  and keep the depth type.
- No `textureNumLevels` / `textureNumSamples` (GLSL ES lacks them): mip counts come in
  uniforms, sample counts as pipeline constants (`SAMPLES`, `DEPTH_SAMPLES`), one pipeline per
  count.
- wgpu's OpenGL backend fixes a texture's GL target from its shape when it is created: one
  layer makes a 2D texture, a square texture with a multiple of six layers a cube map (array).
  A texture sampled as a 2D array therefore gets `gpu_util::array_layers` layers (two at least,
  never six square), and a cube array holds at least two cubes.
- Cube maps are written one face at a time, through a 2D storage view of one layer and mip,
  with the face index in a uniform (GL cannot write a cube through a 2D-array image).
- No mip chain is built in place: GL narrows a texture's base/max level to the view it last
  sampled, and drops image writes outside that range. The environment chain reads each level
  from its own staging texture (`ibl_cube_mip.wgsl`).
- Long single dispatches are avoided (they come out black on Mesa's GL and risk the Windows GPU
  watchdog on weak GPUs): the irradiance convolution uses 1024 cosine-weighted samples per
  texel with filtered importance sampling instead of a 16 000-tap grid.

**Adapter selection.** `GpuContext` does not take the first adapter wgpu offers. It lists the
adapters of every enabled backend and skips the ones that cannot run the renderer. An adapter
is skipped when a limit is below the renderer's requirements, when it lacks one of
`REQUIRED_DOWNLEVEL_FLAGS`, or when it cannot present to the window. The downlevel flags are
compute shaders, storage buffers in vertex and fragment shaders, cube-map arrays and
comparison samplers. The remaining adapters are tried in this order:

1. The adapter named by `WGPU_ADAPTER_NAME` (a case-insensitive part of its name).
2. Hardware GPUs. Discrete GPUs come first, or integrated GPUs first with
   `WGPU_POWER_PREF=low`.
3. Virtual and unknown adapters.
4. Software rasterizers.

Within each group, Vulkan, Metal and DirectX 12 come before OpenGL. If device creation fails,
the next adapter is tried. Skipped adapters are logged at `info` level with their reasons. When
none is usable, `RenderError::NoAdapter` lists every adapter and why it was skipped (an OpenGL ES
3.0 driver without compute shaders, say). Desktop OpenGL contexts are requested newest first
(4.6, 4.5, 4.3, then 3.3), so drivers that return exactly the version asked for (NVIDIA's) run
the renderer too.
`WGPU_BACKEND` (for example `vulkan`, `dx12`, `metal` or `gl`) limits the search to those
backends.

**Device lifecycle.** Creating and destroying Vulkan devices from several threads at once is
not safe on every driver. On NVIDIA 580.x (RTX 3080), a thread creating a device while another
tore one down deadlocked (threads parked in `rt_mutex_schedule`) or segfaulted, and wgpu's
EGL adapters panicked when enumerated concurrently. `GpuContext` therefore serialises its
lifecycle through one process-wide lock: adapter enumeration and device creation take it, and
so does teardown. Clones of a context share one owner (`Arc`), whose `Drop` holds the lock
while the instance, adapter, device and queue drop. Using the device never takes it. The
headless instance (`create_instance`) is created once per process and shared, because
instance churn on one thread crashed the Vulkan loader under the validation layer while other
threads named new objects (`vkSetDebugUtilsObjectNameEXT`). wgpu resources keep their device
alive too, so drop renderers and other resource holders before the last context clone (the
renderer borrows the context and stores no device). `tests/device_lifecycle.rs` creates,
renders with and drops contexts from many threads at once. One copy of it crashed in 9 of 11
runs and hung in 4 of 5 without validation; with the lock and the shared instance, 22 of 22
runs passed, including 4 copies in parallel. Threads that use the GPU and exit while
another thread destroys a device are not covered (thread exit cannot take the lock), so tests
that spawn such threads still run in binaries of their own (`ember-runtime/tests/submit.rs`,
`ember-editor/tests/preview_skies.rs`).

**Shader check.** A test machine only compiles shaders for its own backend. In test builds every
module `gpu_util::shader` or `create_custom_shader` creates is also translated with naga to
HLSL shader model 5.1 (DirectX 12 with FXC), MSL 2.1 (macOS 10.14 / iOS 12) and GLSL ES 3.10, with
pipeline overrides resolved, and the test panics naming the shader and backend that fail
(`src/shader_portability.rs`). It is always on in the renderer's unit tests and behind the
`shader-check` feature elsewhere, which the dev-dependencies of the renderer itself (its
integration tests), ember-runtime and ember-editor switch on, so every test run, one crate's
(`cargo test -p ember-renderer`) or the whole workspace's (games, editor, every lazily built
pipeline), checks its shaders. Without a GPU the GPU tests skip, so one unit test
(`shader_portability::without_a_gpu`) renders frames that build every pass (screen-space
outlines, particles, trails, every custom-shader preset, MSAA, an irradiance bake) on
wgpu's noop backend, which validates like a device but draws nothing, and fails when a
shader file under `src/shaders/` was not part of a module it checked.

**Other backends locally.** Mesa's software drivers render on any Linux machine:
`VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json WGPU_BACKEND=vulkan cargo test -p
ember-renderer` (lavapipe Vulkan) and `__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json
WGPU_BACKEND=gl cargo test -p ember-renderer` (llvmpipe OpenGL); `WGPU_BACKEND=gl` alone uses the
GPU vendor's OpenGL driver. Every renderer test passes on all three, and on NVIDIA's OpenGL
driver (580.x), in parallel.

## Testing

- Synchronisation check: run GPU tests on Vulkan with the Khronos validation layer's
  synchronisation validation, e.g. `WGPU_BACKEND=vulkan WGPU_VALIDATION=1
  VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation VK_KHRONOS_VALIDATION_VALIDATE_SYNC=true
  VK_KHRONOS_VALIDATION_DEBUG_ACTION=VK_DBG_LAYER_ACTION_LOG_MSG
  VK_KHRONOS_VALIDATION_LOG_FILENAME=/path/vk.log cargo test -p ember-renderer --tests`, then
  look for `SYNC-HAZARD` in the log (none as of round 6). The layer also reports
  `VUID-StandaloneSpirv-None-10684` for naga's SPIR-V of the shared fullscreen vertex
  shader (an explicit-layout decoration on a function-local struct): a naga code
  generation issue unrelated to any one pass, which drivers accept.
- Look-dev GPU tests (`tests/lookdev.rs`) check the spot cone falloff against the analytic
  value, spot and point shadows on vs off, the shadow budget, extra directional lights, fog at a
  known distance (all modes, height fog, opacity cap) and on the sky, identity and inverting
  LUTs, every grading control and per-camera overrides, eye adaptation (metering, gradual
  adaptation, EV limits), environment rotation/intensity/tint, every debug view's channels,
  overdraw counting and wireframe edges, MSAA edge smoothing (1/2/4/8×, with lines and the
  wireframe overlay), orthographic projection, material samplers, SSAO strength at creases
  versus flat surfaces, and garbage settings in every debug view.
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
  invalid input and NaN/garbage frame values. They share one device per test binary (for speed)
  and skip when no adapter exists.
- Effects GPU tests (`tests/effects.rs`) check that toon bands quantize the lighting into the
  requested number of steps, that the rim light brightens only the silhouette, that outlines
  surround the silhouette with the requested pixel width, that depth of field blurs only out
  of focus objects, that a reflection probe replaces the sky inside its volume (and not
  outside), that box projection moves a reflection to where the wall really is, that the
  probe blend distance fades at the volume edge, and soft and lit particles.
  `tests/effects_regressions.rs` holds a regression test for every review finding: a nested
  probe wins inside its box from any camera position, moderate depth of field widens
  smoothly (no repeated copies), depth-of-field targets are allocated on first use, open
  meshes, masked materials and data views get no hulls (and open, masked and blended
  surfaces get screen-space outlines that respect cut-outs and nearer geometry), MSAA silhouettes in front of
  particles keep their fringe, MSAA outlines reach the resolved depth, captures keep every
  direction in place, and probes keep only their filtered maps and release the atlas. The
  runtime's `tests/render_effects.rs` covers probe entities (capture at load, bake,
  deactivation, one capture per live frame, unthrottled screenshots), stylised materials
  with camera depth of field and post-process volume blending through `SceneRenderer`.
- Particle GPU tests (`tests/particles.rs`) check the additive soft dot, alpha blending and
  back-to-front sorting, depth testing against geometry, textures and flipbook frames (and a
  destroyed texture's fallback), MSAA and the data debug views, and garbage input (NaN
  sizes and positions, out-of-range batches, huge counts). The runtime's
  `tests/lod_particles.rs` renders LOD switching (with hysteresis, distance culling and forced
  levels) and particles through `SceneRenderer`.
- Lighting GPU tests (`tests/lighting.rs`) bake a volume in a sunlit room with a window
  and check that the bounce lights the ceiling, that a closed room stays dark under a bright
  sky, that probes inside walls are invalid, bake progress and cancellation, volume
  validation and destruction, that reflections show an object the probe fallback cannot and
  skip rough surfaces, shadowed light shafts in volumetric fog, scattering around a point
  light, area lights lighting only their front side, a small distant area light matching a
  point light, area light shadows (a hard umbra under a small light, a full umbra and a
  penumbra under a medium one, a soft shadow without umbra under a large one, none
  without a shadow budget, and a strip's shadows of a plate and a cube matching ray
  casting along and across the strip), and every feature at once with MSAA and transparency
  (a shadowed area light in volumetric fog included). The runtime's
  `tests/lighting.rs` covers the components end to end (bake through `SceneRenderer`, file
  write, reload, inactive volumes, area light entities, the scene's environment), and
  `tests/lighting_perf.rs` (ignored) measures the costs in *Performance*.
- `cargo run -p ember-renderer --example showcase --release -- out.png` renders the feature
  showcase. `--example generate_sample_assets` regenerates
  `projects/sandbox/assets/models/textured_crate.glb`, `rigged_arm.glb`, `morph_cube.glb` and
  `lod_rock.glb`, and `assets/textures/smoke_flipbook.png`.

## Assets

- `projects/sandbox/assets/hdri/kloofendal_48d_partly_cloudy_puresky_1k.hdr`: CC0, from Poly
  Haven (see `LICENSE.txt` next to it).
- `projects/sandbox/assets/models/textured_crate.glb`, `rigged_arm.glb`, `morph_cube.glb` and
  `lod_rock.glb`, and `projects/sandbox/assets/textures/smoke_flipbook.png`: generated by the
  engine (see `LICENSE.txt` next to them).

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
- One sampler per material (shared by its five textures); glTF sampler settings are not
  imported.
- `KHR_animation_pointer` channels are not played (only node transforms and morph weights
  animate).
- Particles are simulated on the CPU by design (see *Scene integration*: scripts drive and
  count them deterministically, headless runs need no GPU, collisions use the physics
  world). Trails are CPU-built strips; mesh particles are GPU-instanced (one call per
  emitter and pass) but their per-instance draw data is still written on the CPU every
  frame (about 0.1 ms per thousand; at most 50 000 drawn per emitter, keep an emitter at
  10 000 or fewer). Alpha particles are sorted within a
  batch; separate alpha emitters that overlap in depth are ordered per batch. Lit
  particles take one unfiltered tap of local light shadows (see *Particles*).
- Screen-space GI only bounces what is on screen, by design: light from a wall behind the
  camera or around a corner comes from the irradiance volumes, probes or sky (bake a
  volume, or set its Update to Realtime for moving lights), and a lit wall that leaves the
  screen takes its bounce with it over the accumulation's dozen frames. It reads the
  previous frame, so its light lags by a frame, and transparents and particles neither
  receive nor cast it. It is computed at half resolution: thin objects may miss contact
  light, and fast camera motion shows noise in newly revealed areas until it accumulates.
- Screen-space reflections only show what is on screen, by design: where a ray leaves the
  screen, passes behind an object or ends without a hit, the reflection is the reflection
  probes' or the sky's (`ambient_light`, the same lookup surfaces without reflections use),
  and the traced result blends into that fallback over the last 10 % of the screen on each
  side (where the hit is on screen now and where it was in the previous frame's image), over the last fifth of the ray and
  towards `max_roughness`, so leaving the screen never pops. Objects off screen therefore
  appear in reflections only through a probe that captured them.
  They lag the image by one frame. With volumetric fog on they do not show transparents or
  particles (the history is taken before them), and the fog along the reflected path
  itself is not simulated (the froxel grid only follows view rays).
- A static irradiance volume is a bake: it sees the scene as it was, and moving lights or
  objects do not update it. Dynamic volumes (`OnLightChange`, `Realtime`) bake again over
  frames, so their light lags a change by the probes of `bounces` passes divided by the
  probes per frame (a light switched on fades in once the relight ends, not probe by
  probe). They relight from surfaces each probe captured earlier: moving objects bounce
  light only into `Realtime` volumes, as they stood when their probes last captured them
  (a level-sized volume takes thousands of frames to capture every probe again at one per
  frame; particles never show), and a volume relights nothing until every probe captured
  its surfaces once (or loaded them from its bake). Sun shadows in relights use the bake's
  cascades from the box's centre: where a probe's own cascade does not reach a texel from
  there, a coarser one stands in (2.8% on the worst probe of the test room; more on a
  volume much larger than the shadow distance).
  L1
  harmonics hold smooth light only; probes spaced wider than a wall is thick can leak light
  through it (add probes or move the volume's box to the walls).
- Area light shadows come from one depth map per segment centre: the penumbra is
  estimated (PCSS), not integrated over the light, so it spreads around the edge of the
  shadow each centre casts (inwards too, where a real light still shows past the caster),
  and very long strips (more than 8 widths) have segments longer than twice their width,
  whose penumbra along the strip the kernel's stretch has to approximate. Penumbrae are
  clamped to 24 atlas texels per axis (a 16-tap kernel cannot cover more without
  showing its taps), and points more than 75° off the light's normal are left unshadowed
  (one perspective tile cannot reach the horizon). Discs are shaded as octagons of the
  same area and keep one view.
- Volumetric fog ends at `distance` and has the froxel resolution: thin shafts blur at the
  Low preset (and above 1280 × 720 at High, where the capped grid has larger tiles), and
  fast camera turns show brief ghosting from the temporal blend.
- Reflection probes are static captures unless their update mode is `OnChange` or
  `Realtime`; `OnChange` only sees changes inside the probe's box (any despawn counts), and
  every dynamic face costs a render of the scene from the probe (about 1.8 ms of CPU on
  `projects/tps_demo`, with its draws and shadows kept between faces). At most 4 probes shade a frame, and a
  capture sees other probes' areas lit by the sky. Captures choose levels of detail from
  their own position, but cast shadows with the camera's levels.
- Post-process volumes blend only their overridden fields, but the scene's LUT texture is
  shared: only its strength blends.
- Outlines of closed opaque meshes are inverted hulls: corners of meshes with split normals
  show gaps. Open, masked and blended surfaces get screen-space outlines, which outline
  only the outer visible silhouette, are absent from reflection-probe captures, and can
  double for a closed opaque mesh during an LOD cross-fade (hull and screen outline at the
  same width).
- Gathered depth-of-field blur shows slight noise at the edges of large
  out-of-focus highlights (the per-pixel sample rotation trades banding for noise).
- LOD selection is per view: the shadow cascades use the camera's choice, also in
  captures. The levels of a deforming (skinned or morphed) or custom-shaded object are not
  sent to captures: they draw the camera's level. Every level of an object with levels is
  a draw that each capture face walks, so faces cost more CPU (see *Levels of detail in
  captures*).
- When more than 64 point (or spot) lights are visible, the 64 nearest are kept. Local shadow
  tiles all have the same size (no per-light resolution by distance), and shadow budget changes
  between frames can pop a light's shadow on or off when importances cross.
- MSAA: depth and normals for SSAO/lines are resolved from the nearest sample; alpha-tested
  edges are not anti-aliased (no alpha-to-coverage).
- LUT values are clamped to 0–1 (display LUTs); HDR `.cube` LUTs are not supported.
- Decals affect opaque and masked surfaces only (blended surfaces have no prepass depth)
  and take one colour texture plus a normal map (roughness, metalness and emission are
  per-decal constants, not textures). They paint everything in the box on their layers;
  keep moving objects on a layer the decal leaves out.
- Custom shaders cannot declare bindings or read engine data beyond the documented inputs;
  loops run at most 1024 iterations per function call and may not nest through calls.

### Third-party data

The area lights' LTC fit (`src/luts/ltc.bin`, see *Indirect, area and volumetric
lighting*) is from the code of "Real-Time Polygonal-Light Shading with Linearly Transformed
Cosines", Eric Heitz, Jonathan Dupuy, Stephen Hill and David Neubelt, ACM Transactions on
Graphics (Proceedings of ACM SIGGRAPH 2016) 35(4), 2016
(<https://eheitzresearch.wordpress.com/415-2/>, <https://github.com/selfshadow/ltc_code>).
Its licence, reproduced here because the table is compiled into every Ember binary:

```text
Copyright (c) 2017, Eric Heitz, Jonathan Dupuy, Stephen Hill and David Neubelt.
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

* If you use (or adapt) the source code in your own work, please include a
  reference to the paper:

  Real-Time Polygonal-Light Shading with Linearly Transformed Cosines.
  Eric Heitz, Jonathan Dupuy, Stephen Hill and David Neubelt.
  ACM Transactions on Graphics (Proceedings of ACM SIGGRAPH 2016) 35(4), 2016.
  Project page: https://eheitzresearch.wordpress.com/415-2/

* Redistributions of source code must retain the above copyright notice, this
  list of conditions and the following disclaimer.

* Redistributions in binary form must reproduce the above copyright notice,
  this list of conditions and the following disclaimer in the documentation
  and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```
