# Visual effects (particles)

Fire, smoke, sparks, dust and magic in Ember are **particle emitters**: a
`particle_emitter` component on an entity. This guide is for authoring them in
the editor. Every field is listed in
[renderer.md](renderer.md#scene-integration-runtime-scenerenderer) (the
"Particles" bullet and the ones after it), and scripts start, stop and burst emitters with the methods in
[scripting-api.md](scripting-api.md#particles).

If you come from Unreal (Niagara/Cascade) or Unity (Shuriken): an emitter is
one Niagara-style **module stack** (see [The module stack](#the-module-stack)):
the inspector's **Particle Emitter** section lists its modules in stages
(Emitter, Particle Spawn, Particle Update, Events, Render) in the order they
run, the curves are "over life" modules, and sub-emitters are separate
entities that the emitter fires.

## Start from a preset

**Create → Effects** places a ready-made effect in front of the camera:

| Preset | What it is | Built from |
|--------|------------|------------|
| Sparkles | A steady fountain of warm glints (also what **Add Component → Particle Emitter** gives you) | `builtin:spark`, speed over lifetime (shoots out, then floats) |
| Sparkle Burst | A burst of sparks every 1.5 s (pickups, hits) | `builtin:spark`, gravity, drag |
| Fire | A flickering flame (torches, campfires) | `builtin:flame` flipbook at 18 fps from random frames, a buoyancy **Force**, fine turbulence, a hot-to-red gradient |
| Smoke | Light grey puffs that rise, grow and curl | `builtin:smoke`, a gentle buoyancy **Force**, broad turbulence, spin slowing over the life |
| Dust | A ring of dust kicked up from the ground (landings) every 2 s | `builtin:smoke`, speed over life (thrown out, then hanging), turbulence |
| Magic Swirl | Glowing motes spiralling up around the entity (portals, spells, pickups) | `builtin:spark`, a **Vortex** whose pull keeps the ring together, an upward **Force**, a **Speed Limit** after them |

The presets need no image files: they draw the engine's **built-in
textures** (below), so they look right in a brand-new project. Change
anything afterwards; a preset is only a starting point. Each preset is a
module stack, so its cards show exactly what it is made of. Over RPC,
`effects.presets` lists them and `effects.create` places one.

## Shared effects

Tune one fire, then use it on every torch: **Save as shared effect** at the
top of the Particle Emitter section writes the emitter to an effect asset
(`effects/<name>.vfx.ron`) and makes the emitter follow it. Any number of
emitters can follow the same effect:

* **Create → Effects** lists the project's effects under *Project effects*
  (a preset saved as an effect becomes a preset of your own); dragging a
  `.vfx.ron` from the Assets panel into the scene places one, and dropping
  it onto an entity gives that entity the effect (adding the emitter if it
  has none). **Use effect…** in the inspector links an existing emitter.
* Changing a setting of a linked emitter makes it an **override**: that
  emitter keeps its own value (one torch a little bigger) and the strip
  lists it with a **Revert** button. Setting the value back to the
  effect's removes the override.
* **Apply to effect** writes the emitter's settings to the asset, and
  every other emitter following it updates at once, keeping its own
  overrides. **Revert all** takes every setting back from the effect,
  **Save as new effect** forks it, **Unlink** keeps the values and stops
  following.
* Editing the `.vfx.ron` file in another program updates the linked
  emitters while the editor runs (one undo step), and opening a scene
  brings its emitters up to date with effects changed while it was closed.

Every one of these is one undo step, including the file it writes. The
scene still stores each emitter's full settings, so games never read the
effect files, and scenes made before shared effects (emitters of their
own) load unchanged. An override covers a whole setting: overriding the
size curve keeps the whole curve, overriding the module stack keeps the
whole stack. Over RPC: `effects.save_asset`, `effects.link`,
`effects.unlink`, `effects.overrides`, `effects.apply`, `effects.revert`,
`effects.assets`, `effects.asset`, and `effects.create` with `asset`.

## The module stack

Under the emitter's own settings (play on start, looping, duration, max
particles, GPU, space, seed) the **Modules** list shows what the effect does,
as small cards grouped by stage, top to bottom in the order they run:

| Stage | Runs | Modules |
|-------|------|---------|
| Emitter | Once per frame for the emitter | Spawn Rate, Spawn Bursts |
| Particle Spawn | Once for each new particle, top to bottom | Shape, Start Speed, Lifetime, Start Size, Start Rotation, Start Color, Add Velocity |
| Particle Update | On every particle every frame, top to bottom; then it moves | Gravity, Turbulence, Drag, Force, Point Attractor, Vortex, Turbulence Layer, Speed Limit, Speed over Life, Spin over Life |
| Events | After the particles moved | Collision, Sub-emitters |
| Render | How particles look and are drawn | Size over Life, Color over Life, Opacity over Life, Sprite Renderer, Mesh Renderer, Trails, Lights |

Each card is one row: a switch, the module's name and its key value (the
rate, the shape, the gravity vector, how many keys a curve has). Click the
name (or the arrow) to open its settings. The arrows move a module up or down
within its stage and the bin removes it; switching a module off keeps its
settings but stops it running (it greys out). Every change is one undo step,
and the live preview plays it at once.

* **Add a module** with **+** on a stage, or **Add module** under the list:
  type a few words (*wind*, *swirl*, *fade*, *bounce*) and press Enter or click
  one. A new module starts with settings that show an effect (Gravity falls at
  9.81 m/s², Color over Life fades in and out, a Force pushes sideways) and its
  card opens.
* **Order matters in a stage.** A Speed Limit holds back only the forces above
  it; Drag before a Force slows the particle before the push, after it slows
  the push too.
* **Required modules** (Shape, Start Speed, Lifetime, Start Size, Start
  Rotation, Start Color, Sprite Renderer) are always there and always on: every
  particle needs them. The Sprite Renderer still steps aside when a Mesh
  Renderer draws the particles.
* **Built-in modules** appear once (their settings are the emitter's own
  fields, which scripts and `component.patch` change). **Stackable** modules
  carry their own settings and can be added as often as you like (two Forces,
  an Attractor and a Vortex, layered turbulence): Add Velocity, Force, Point
  Attractor, Vortex, Turbulence Layer, Speed Limit. A stack holds at most 32
  modules.

**Older effects keep working.** A scene saved before stacks existed (no
`modules` in its `particle_emitter`) gets the classic stack: the required
modules plus every module whose settings are in use, in the order the
simulation always ran them, so it plays exactly as before. The list is only
written to the file once you change the stack. A module that is in use but
missing from a saved list (a script turned gravity on, say) still runs, at the
end of its stage, and removing a built-in resets its settings so it does
nothing.

Over RPC, `particles.modules` lists a stack, `particles.module_catalog`
searches what can be added, and `particles.add_module`, `remove_module`,
`move_module`, `enable_module` and `set_module` edit it (see
[rpc.md](rpc.md#particles-and-level-of-detail)).

## Built-in textures

The **Sprite Renderer → Built-in** combo puts a texture the engine generates on the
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

Each curve is a multiplier, 1 = unchanged, and lives in its own module (add
*Speed over Life*, *Opacity over Life*, ... from the stack; the Spawn Rate
module's **Rate over time** reads **(off)** while it has no keys). Open its
card and pick a shape from **Presets** (Constant, Grow, Shrink, Fade in, Fade
out, Pulse, Ease in, Ease out), or **Add a key** and drag:

* drag a key to move it (age sideways, value up and down), or drag the line
  between keys to bend it there;
* double-click empty space to add a key, double-click a key (or Delete, or its
  right-click menu) to remove it;
* the selected key's exact age and value are in the row below the graph;
* **Linear/Smooth** switches between straight segments and smooth easing that
  never overshoots;
* **Turn off** (Rate over time) removes every key; remove a curve module with
  its bin.

| Curve | Module | What it scales | Typical use |
|-------|--------|----------------|-------------|
| Rate over time | Spawn Rate | Particles per second, over each emission cycle (0 = start, 1 = end of **Duration**) | A fire that flares up, a fountain that sputters out, a chimney that puffs |
| Size over life | Size over Life | Size | Smoke that grows, sparks that shrink |
| Speed over life | Speed over Life | How fast particles move along their velocity | Sparks that shoot out and stall, dust that hangs in the air |
| Spin over life | Spin over Life | Spin (degrees per second) | Smoke that turns slower as it spreads |
| Color over life | Color over Life | Colour and alpha (a gradient) | Fire that cools from yellow to red |
| Opacity over life | Opacity over Life | Alpha, on top of the gradient | Fade in and out without touching the colours |

The colour gradient is edited on a bar: drag the markers under it sideways,
click one to edit its colour, double-click the bar to add one; **Presets**
offers Fire, Smoke, Sparks, Magic, Rainbow and more.

## Forces

The Particle Update modules, run top to bottom on every particle:

* **Gravity**: a world-space acceleration in m/s². Negative Y falls (sparks),
  positive Y rises.
* **Drag**: velocity lost per second (air resistance). High drag makes a
  burst stop quickly and drift.
* **Turbulence**: a smooth random force field the particles move through, so
  smoke curls and dust swirls instead of moving in straight lines. **Strength**
  is in m/s², **Frequency** sets the size of the swirls (swirls per metre: low =
  broad, high = jitter), **Evolution** how fast the field itself changes, and
  **Detail** how many layers of finer swirls are added. The field is
  deterministic: the same seed and the same steps give the same motion, in the
  editor and in the game.
* **Turbulence Layer** (stackable): another turbulence field with its own
  strength and scale, e.g. broad curls plus fine flicker.
* **Force** (stackable): a constant acceleration in world or emitter axes:
  wind, buoyancy (the Fire and Smoke presets rise on one), a push.
* **Point Attractor** (stackable): pulls particles towards a point near the
  emitter (negative strength pushes them away), fading out at **Radius** when
  one is set.
* **Vortex** (stackable): swirls particles around an axis through the emitter;
  **Pull in** keeps the swirl together.
* **Speed Limit** (stackable): caps the speed. It holds back what is above it
  in the stack, so put it under the forces it should tame.
* **Add Velocity** (Particle Spawn, stackable): a fixed velocity added to every
  new particle, in world or emitter axes (a fountain blown sideways).

## Meshes, trails and lights

Three optional Render modules change what each particle draws; add them from
the Render stage's **+**:

* **Mesh Renderer**: a mesh per particle instead of a
  billboard (debris, leaves, shards), lit and shadowed. Pick a primitive or a
  node of an imported model, optionally a material; **Orientation** tumbles
  each one about a random axis or points it along its motion. Meshes cost far
  more than billboards: the card warns above 10 000 particles.
* **Trails**: a strip behind each particle (**Per particle**: sparks,
  tracers, magic) or one **Ribbon** through all live particles, newest to
  oldest (a sword swing, a comet tail). Width and colour can change along the
  trail, take the particle's size and colour, and use a texture stretched or
  tiled along it. Untick **Show particles** to draw only the trails.
* **Lights**: some particles carry a point light that follows them,
  takes their colour and fades with them (sparks that light the floor they
  bounce on, embers glowing on a wall, a magic orb). **Ratio** is the share of
  particles with a light, **Max lights** the most this emitter carries at once
  (the oldest lit particles keep theirs, so lights do not jump), **Range ×
  size** lets bigger particles reach further. Lights are the expensive part of
  an effect, so they are budgeted: every emitter together gets at most 32
  particle lights per frame, the nearest to the camera, and only in slots the
  scene's own lights leave free (a placed lamp never goes dark because of an
  effect). The card shows how many lights the emitter can carry.

## Bright effects and exposure

A particle's **Intensity** is absolute HDR light, like a lamp's. The scene's
exposure then brightens or darkens the whole image, particles included: that
is right for sparks lighting a cave, but a torch flame tuned in daylight blows
out to a white blob once the Night preset (or auto exposure) opens the
exposure by six stops.

**Exposure weight** (Start Color card, next to Intensity) says how much of the
scene's exposure reaches the particles. **1** is physical (the default for
every effect but Fire). **0** looks the same on screen at any exposure (a UI
marker in the world). In between, the particles take only that share of the
exposure: at **0.2**, the Fire preset's value, a night exposure of +6 stops
brightens a flame by about 2.3× instead of 64×, so it still reads as orange
fire with a hot core, and still blooms. Unity's HDRP calls the same control
*exposure weight*; Unreal's *Exposure compensation* on an emissive material
is the same idea. The exposure counted is the one the image is drawn with:
with auto exposure on, what eye adaptation has reached. When a scene's
exposure is two or more stops up and an unlit emitter follows it fully, its
inspector says how much brighter the particles show and points at this
control. Scripts and RPC set it as `exposure_weight` on `particle_emitter`.

## Recipes

* **Campfire:** Fire preset on a log mesh, plus a Smoke preset as a child 0.6 m
  higher with **Rate** 5 and **Lit** 1.
* **Torch flicker on a wall:** Fire preset, **Size** 0.25 – 0.4, **Rate** 25,
  **Space** Local so it follows the torch.
* **Impact sparks:** Sparkle Burst, **Looping** off, **Play on start** off;
  call `burst_particles(30)` from the script on the hit. Add **Lights** with
  **Ratio** 0.2 and **Max lights** 4 so the hit flashes on nearby walls.
* **Chimney that puffs:** Smoke preset, **Rate over time** preset *Pulse* with a
  short **Duration** (1.5 s).
* **Floating dust in a sunbeam:** Soft glow or Dust speck, **Rate** 8, **Speed**
  0.02 – 0.1, no Gravity module, **Turbulence** 0.15 with **Frequency** 0.3,
  **Lit** 1.
* **Leaves caught in a gust:** Dust preset with a mesh leaf (Mesh Renderer),
  a **Force** of 3 m/s² along X under the Gravity, and a **Speed Limit** of 2
  after both so the gust never flings them.
* **Portal:** Magic Swirl with a **Point Attractor** at the centre (offset 0)
  under the Vortex, so the motes spiral inwards as they rise.

## GPU simulation

Tick **Simulate on GPU** (the emitter's settings above the module list) on an emitter with tens of thousands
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
lights**, and a **customised module stack** (a stackable module, a module
switched off, or built-ins moved out of their classic order): the GPU runs the
classic stack only. An emitter that uses one stays on the CPU (the checkbox is
disabled until the module is removed, and a hint says what keeps it there).
The Magic Swirl, Fire and Smoke presets use stackable modules; the other
presets keep the classic stack. Hosts without a window also simulate every emitter on the CPU:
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
switched on, and reordered stacks with every stackable module on some
emitters: the stack is compiled into a fixed list of steps each frame). Unused curves and turbulence cost nothing: the simulation skips
them. Turbulence costs a few noise lookups per particle and step (about 24 per
octave), so keep **Detail** low on emitters with thousands of particles. Past
about 20 000 particles in one emitter, see [GPU simulation](#gpu-simulation).
