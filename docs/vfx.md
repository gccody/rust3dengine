# Visual effects (particles)

Fire, smoke, sparks, dust and magic in Ember are **particle emitters**: a
`particle_emitter` component on an entity. This guide is for authoring them in
the editor. Every field is listed in
[renderer.md](renderer.md#scene-integration-runtime-scenerenderer) (the
"Particles" bullet and the ones after it), and scripts start, stop and burst emitters with the methods in
[scripting-api.md](scripting-api.md#particles).

If you come from Unreal (Niagara/Cascade) or Unity (Shuriken): an emitter is
one Shuriken-style module stack. The modules are the cards of the inspector's
**Particle Emitter** section, the curves are "over lifetime" modules, and
sub-emitters are separate entities that the emitter fires.

## Start from a preset

**Create → Effects** places a ready-made effect in front of the camera:

| Preset | What it is | Built from |
|--------|------------|------------|
| Sparkles | A steady fountain of warm glints (also what **Add Component → Particle Emitter** gives you) | `builtin:spark`, speed over lifetime (shoots out, then floats) |
| Sparkle Burst | A burst of sparks every 1.5 s (pickups, hits) | `builtin:spark`, gravity, drag |
| Fire | A flickering flame (torches, campfires) | `builtin:flame` flipbook at 18 fps from random frames, buoyancy, fine turbulence, a hot-to-red gradient |
| Smoke | Light grey puffs that rise, grow and curl | `builtin:smoke`, broad turbulence, spin slowing over the life |
| Dust | A ring of dust kicked up from the ground (landings) every 2 s | `builtin:smoke`, speed over lifetime (thrown out, then hanging), turbulence |

The presets need no image files: they draw the engine's **built-in
textures** (below), so they look right in a brand-new project. Change
anything afterwards; a preset is only a starting point. Over RPC,
`effects.presets` lists them and `effects.create` places one.

## Built-in textures

The **Rendering → Built-in** combo puts a texture the engine generates on the
emitter (no file in your project; it is stored as `builtin:<id>` in the
`texture` field):

| Choice | Id | Use |
|--------|----|-----|
| Soft glow | `builtin:soft` | Magic, embers, light motes |
| Smoke puff | `builtin:smoke` | Smoke, dust clouds, steam, mist |
| Flame (flipbook) | `builtin:flame` | Fire: a 4×4 flipbook of flame tongues that loops seamlessly |
| Spark | `builtin:spark` | Sparkles, glints, stars |
| Dust speck | `builtin:dust` | Floating dust, debris, snow |

The textures are white with the shape in alpha (and some shading in the
brightness), so the emitter's colour and colour gradient tint them. Picking
the flame sets the flipbook to 4 × 4 and, if it had no frame rate, plays it at
18 frames per second from a random frame per particle. To use your own image
instead, pick a PNG or JPEG in the **Texture** field (white areas take the
particle colour; alpha is the shape).

## Curves over lifetime

Each curve is a multiplier, 1 = unchanged. A section reading **(off)** has no
keys and changes nothing. Open it and pick a shape from **Presets** (Constant,
Grow, Shrink, Fade in, Fade out, Pulse, Ease in, Ease out), or **Add a key**
and drag:

* drag a key to move it (age sideways, value up and down), or drag the line
  between keys to bend it there;
* double-click empty space to add a key, double-click a key (or Delete, or its
  right-click menu) to remove it;
* the selected key's exact age and value are in the row below the graph;
* **Linear/Smooth** switches between straight segments and smooth easing that
  never overshoots;
* **Turn off** removes every key.

| Curve | Section | What it scales | Typical use |
|-------|---------|----------------|-------------|
| Rate over time | Emission | Particles per second, over each emission cycle (0 = start, 1 = end of **Duration**) | A fire that flares up, a fountain that sputters out, a chimney that puffs |
| Size over lifetime | Particles | Size | Smoke that grows, sparks that shrink |
| Speed over lifetime | Particles | How fast particles move along their velocity | Sparks that shoot out and stall, dust that hangs in the air |
| Spin over lifetime | Particles | Spin (degrees per second) | Smoke that turns slower as it spreads |
| Color over lifetime | Colour | Colour and alpha (a gradient) | Fire that cools from yellow to red |
| Opacity over lifetime | Colour | Alpha, on top of the gradient | Fade in and out without touching the colours |

The colour gradient is edited on a bar: drag the markers under it sideways,
click one to edit its colour, double-click the bar to add one; **Presets**
offers Fire, Smoke, Sparks, Magic, Rainbow and more.

## Forces

* **Gravity**: a world-space acceleration in m/s². Negative Y falls (sparks),
  positive Y rises (flames, smoke).
* **Drag**: velocity lost per second (air resistance). High drag makes a
  burst stop quickly and drift.
* **Turbulence**: a smooth random force field the particles move through, so
  smoke curls and dust swirls instead of moving in straight lines. **Turbulence**
  is the strength (m/s², 0 = off); once it is on, **Frequency** sets the size of
  the swirls (swirls per metre: low = broad, high = jitter), **Change speed**
  how fast the field itself changes, and **Detail** how many layers of finer
  swirls are added. The field is deterministic: the same seed and the same
  steps give the same motion, in the editor and in the game.

## Meshes, trails and lights

Three optional cards after **Rendering** change what each particle draws. Each
is off until you tick its first checkbox, which then shows its settings:

* **Mesh particles → Draw as meshes**: a mesh per particle instead of a
  billboard (debris, leaves, shards), lit and shadowed. Pick a primitive or a
  node of an imported model, optionally a material; **Orientation** tumbles
  each one about a random axis or points it along its motion. Meshes cost far
  more than billboards: the card warns above 10 000 particles.
* **Trails → Trails**: a strip behind each particle (**Per particle**: sparks,
  tracers, magic) or one **Ribbon** through all live particles, newest to
  oldest (a sword swing, a comet tail). Width and colour can change along the
  trail, take the particle's size and colour, and use a texture stretched or
  tiled along it. Untick **Show particles** to draw only the trails.
* **Lights → Lights**: some particles carry a point light that follows them,
  takes their colour and fades with them (sparks that light the floor they
  bounce on, embers glowing on a wall, a magic orb). **Ratio** is the share of
  particles with a light, **Max lights** the most this emitter carries at once
  (the oldest lit particles keep theirs, so lights do not jump), **Range ×
  size** lets bigger particles reach further. Lights are the expensive part of
  an effect, so they are budgeted: every emitter together gets at most 32
  particle lights per frame, the nearest to the camera, and only in slots the
  scene's own lights leave free (a placed lamp never goes dark because of an
  effect). The card shows how many lights the emitter can carry.

## Recipes

* **Campfire:** Fire preset on a log mesh, plus a Smoke preset as a child 0.6 m
  higher with **Rate** 5 and **Lit** 1.
* **Torch flicker on a wall:** Fire preset, **Size** 0.25 – 0.4, **Rate** 25,
  **Space** Local so it follows the torch.
* **Impact sparks:** Sparkle Burst, **Looping** off, **Play on start** off;
  call `burst_particles(30)` from the script on the hit. Tick **Lights** with
  **Ratio** 0.2 and **Max lights** 4 so the hit flashes on nearby walls.
* **Chimney that puffs:** Smoke preset, **Rate over time** preset *Pulse* with a
  short **Duration** (1.5 s).
* **Floating dust in a sunbeam:** Soft glow or Dust speck, **Rate** 8, **Speed**
  0.02 – 0.1, gravity 0, **Turbulence** 0.15 with **Frequency** 0.3, **Lit** 1.

## GPU simulation

Tick **Simulate on GPU** (Emission card) on an emitter with tens of thousands
of particles or more: a compute shader then moves them, and **Max particles**
goes up to 1 048 576 (100 000 on the CPU). Use it for dense dust, snow, rain,
swarms of sparks and magic clouds; keep small or scripted effects on the CPU,
where they cost less than the GPU's fixed overhead.

What stays the same: emission (rate, bursts, shapes, random ranges, the seed)
is still decided on the CPU, so the same seed emits the same particles on
either path, live counts are exact (`particle_count()`, the inspector's status
line, `particles.info`) and play, stop, burst and clear work as before. Gravity,
drag, turbulence, the speed, spin, size, colour and alpha curves, flipbooks,
textures, both blend modes, soft particles and lighting all run on the GPU.

What needs the CPU: **mesh particles, trails, collisions, sub-emitters and
lights**. An emitter that uses one stays on the CPU (the checkbox is disabled
until the module is switched off, and a hint says which module keeps it
there). Hosts without a window also simulate every emitter on the CPU:
headless editor sessions (`--headless`, `ember-ctl`) and tests. The player, the editor's viewport (edit-mode preview and
play mode) and movie recording (`--write-movie`) simulate on the GPU.

Differences to keep in mind:

* Alpha-blended GPU emitters are not sorted per particle (the effect as a
  whole still sorts against other effects). Additive effects are order
  independent; for smoke, the CPU path sorts.
* The particles live in the renderer: a second view of the same world (the
  quad view) shows the particles born since it opened, and a view that stops
  drawing for longer than a second (a hidden pane) catches up at most one
  second of motion when it draws again.
* `particles.info` and the inspector report `gpu`; scripts cannot read single
  particles of either path.

Measured on an RTX 3080 with an i9-10900KF (`cargo test --release -p
ember-runtime --test gpu_particles -- --ignored --nocapture`): one emitter,
tiny billboards in a 640×360 frame, simulation update on the CPU thread and
the whole rendered frame (prepare, compute, draw, read back) minus an empty
frame (0.28 ms):

| Live particles | Path | Update (CPU) | Frame cost |
|---------------:|------|-------------:|-----------:|
| 10 000 | CPU | 0.14 ms | 0.44 ms |
| 10 000 | GPU | 0.02 ms | 0.09 ms |
| 100 000 | CPU | 1.58 ms | 4.63 ms |
| 100 000 | GPU | 0.20 ms | 0.28 ms |
| 1 000 000 | GPU | 0.55 ms | 1.32 ms |

The GPU path's CPU update is the emission itself (each new particle's random
values and its pool slot) and the last 0.1 s of births, kept on the CPU so
every view receives them; it grows with the emission rate, not with the live
count. Large frames are then bound by the billboards' fill: keep huge
emitters' particles small on screen.

## Performance

Particles are simulated on the CPU by default, deterministically, and the
update does not allocate once an emitter's pool has grown
(`tests/particles_alloc.rs` enforces it, with every curve and turbulence
switched on). Unused curves and turbulence cost nothing: the simulation skips
them. Turbulence costs a few noise lookups per particle and step (about 24 per
octave), so keep **Detail** low on emitters with thousands of particles. Past
about 20 000 particles in one emitter, see [GPU simulation](#gpu-simulation).
