# Materials and material graphs

Every mesh in Ember is shaded by one PBR model: base colour, metallic, roughness, a
normal map, emission, ambient occlusion and alpha, plus optional clearcoat, sheen and
specular layers. A **material** (`.material.ron`, or a material inline on a mesh
renderer) sets those values and textures. When a look needs logic (a lava crust that
glows in its cracks, moss on top of rocks, a hologram rim, grass in the wind) the
material names a **shader**: one of the built-in looks, a hand-written WGSL file
([custom-shaders.md](custom-shaders.md)) or a **material graph**, described here.

A material graph (`.matgraph`) is the node-based material editor of Ember, the
counterpart of Unreal's Material Editor, Unity's Shader Graph and Blender's shader
nodes: you wire nodes into a **Material Output** and see the result live on a preview
mesh and on every material that uses the graph. The graph compiles to the same WGSL
custom-shader hooks a programmer would write, so it gets everything the engine does for
shaders (every light type, shadows, fog, SSAO, reflections, skinning, morph targets,
the depth prepass and the shadow pass) and the same validation and safety rules.

## Making one

* **Assets → New → Material Graph…** (or **File → New Material Graph…**, or the command
  palette, Ctrl+K "material graph") asks for a name and creates
  `assets/materials/<Name>.matgraph`, a starter graph with a `base_color` and a
  `roughness` parameter wired to the output, and opens it.
* **Create Material** (graph toolbar, or right-click the graph in the Assets panel)
  makes a `.material.ron` that uses the graph, with the graph's parameters exposed to
  material instances and its default textures assigned. Drop that material on a mesh,
  or derive instances from it.
* Any material can switch to a graph: the **Shader** row of the material inspector lists
  the project's graphs (marked *(graph)*) next to the presets and `.wgsl` files.
  **Edit graph** under it opens the node editor.

## The graph editor

The canvas is on the left, the details column on the right: the live preview (sphere,
cube or plane; **Animate** keeps re-rendering it for graphs that use Time), then what is
selected (a node's settings and the constants of its unconnected inputs, a comment's
text and colour), or with nothing selected the graph's settings, its parameters, its
problems (click one to select the node), the materials using it and the generated WGSL.

| Do | How |
|----|-----|
| Add a node | Right-click empty canvas, press **Space**, or **Add node** in the toolbar; type to search (several words narrow the list: "tex coord"), arrows and Enter pick |
| Connect | Drag from an output pin to an input pin (or the other way). An input takes one wire; a new wire replaces the old. Dropping the wire anywhere on a node works too: it connects to the pin on the row under the pointer if that fits, else to the node's first free pin that fits |
| Add a node for a wire | Drag a wire into empty space: the menu lists only nodes that accept it, and connects the one you pick |
| Move a wire | Drag a connected input pin: the wire comes off and follows the pointer |
| Disconnect | **Alt+click** a pin, or the node's right-click menu |
| Select | Click; Shift/Ctrl+click toggles; drag on empty canvas draws a selection box |
| Move | Drag nodes (they snap to an 8-unit grid); dragging a comment's header moves it with the nodes inside |
| Delete | **Delete** / Backspace (the Material Output stays) |
| Copy, cut, paste, duplicate | **Ctrl+C**, **Ctrl+X**, **Ctrl+V** (at the pointer; works across graphs and through the system clipboard as RON text), **Ctrl+D** |
| Comment box | **C** wraps the selection (or makes an empty box at the pointer); drag its corner to resize |
| Pan, zoom, frame | Middle- or right-drag pans, the wheel zooms at the pointer, **F** frames everything |
| Undo | **Ctrl+Z** / **Ctrl+Y**: each finished interaction (a drag, a pick, an edit) is one step |

Edits are saved when an interaction ends. Materials using the graph recompile within a
moment, in the viewport and in a running game alike; the file can also be edited by
hand or over RPC and the open editor reloads it.

Wires are coloured by type (float grey, vec2 green, vec3 yellow, vec4 pink, texture
orange); a wire that runs backwards (into a node left of its source) loops under the two
nodes rather than cutting behind them. A node with a problem is outlined in red with the message under it, the
toolbar counts the errors, and the materials using the graph render magenta until it
compiles again, exactly like a broken WGSL shader.

## Types

Pins carry `float`, `vec2`, `vec3`, `vec4` or `texture` values. Generic nodes (Add,
Multiply, Lerp, Sine, …) take the type of their widest input. Connections convert
along fixed rules, and only these:

* a `float` widens to any vector by repeating it (`0.5` → `(0.5, 0.5, 0.5)`);
* a vector narrows by dropping trailing components (`vec4` → `xyz`, any vector → `x`);
* a `vec3` widens to a `vec4` with `1` as the fourth component (an opaque colour);
* a `vec2` does not widen: where would the third component come from? Build the vector
  you mean with **Combine**;
* textures connect only to texture inputs (Texture Sample, Triplanar);
* `attributes` (a whole set of material attributes, see
  [Material layers](#material-layers)) connect only to attributes inputs.

Two vectors of different sizes in one generic node (a `vec2` plus a `vec3`) are an
error on that node: narrow one with Split/Combine first.

## Nodes

| Category | Nodes |
|----------|-------|
| Inputs | Texture Coordinate (UV), World Position, Object Position (relative to the object's origin), World Normal, View Direction (towards the camera), Time (seconds), Vertex Color, Camera Distance (metres) |
| Constants | Scalar, Vector 2, Vector 3, Vector 4, Color |
| Parameters | Scalar Parameter (with slider range), Vector Parameter, Color Parameter, Texture Parameter (colour, linear data or normal map, with a default texture); each has a name and a group |
| Textures | Texture Sample (texture + UV → RGBA, RGB, R, G, B, A), Material Texture (the material's own base colour, metallic/roughness, normal, occlusion or emissive texture), Triplanar (projects a texture along the world axes: no UVs, no stretching) |
| Math | Add, Subtract, Multiply, Divide, Min, Max, Power, Lerp, Clamp, Saturate, Smoothstep, Step, Remap, Dot, Cross, Normalize, Length, Distance, One Minus, Negate, Sine, Cosine, Abs, Frac, Floor, Ceil, Square Root, Split (vector → X, Y, Z, W), Combine (X, Y, Z, W → vectors) |
| Noise | Value Noise, Gradient Noise (Perlin-style), Voronoi (cell distance and cell id); all take a position and a scale and are deterministic: the same input gives the same value on every GPU and every run |
| Shading | Fresnel (exponent and base reflectance, for rims), Normal Blend (combines two tangent-space normals, a detail normal over a base one, with whiteout blending) |
| UV | Panner (UV + speed × time), Rotator (spins UVs about a centre, speed × time; feed Time a constant for a fixed angle) |
| Functions | Function Input, Function Output (inside a material function), and one **Function · name** entry per project material function (see [Material functions](#material-functions)) |
| Layers | Make Attributes, Break Attributes, Layer Blend, and one **Layer · name** entry per project material layer (see [Material layers](#material-layers)) |

Unconnected inputs read the constant shown next to them on the node (edited in the
details column) or a sensible input: UV pins read the mesh UVs, position pins the
world position, normal pins the world normal, time pins the time.

View Direction, Camera Distance and Fresnel exist per pixel only; using them for World
Position Offset is an error that says so.

## Material Output

| Pin | Type | Effect |
|-----|------|--------|
| Material Attributes | attributes | A whole material (a layer or a blend of layers): fills every surface pin below that is not connected on its own (Base Color, Metallic, Roughness, Normal, Emissive, Ambient Occlusion) |
| Base Color | vec3 | Albedo (linear) |
| Metallic | float | 0 dielectric … 1 metal |
| Roughness | float | Perceptual roughness |
| Normal | vec3 | A **tangent-space** normal (a normal map's output, Normal Blend); converted to world space for you |
| Emissive | vec3 | Emitted light, HDR (values above 1 bloom) |
| Ambient Occlusion | float | 1 = none |
| Opacity | float | Alpha of blended materials (materials made from the graph get the Blend alpha mode) |
| Opacity Mask | float | Cuts holes below 0.5 even in opaque materials, in the shadow pass too (dissolves, foliage cut-outs) |
| Clearcoat | float | Strength of a lacquer layer on top (car paint, varnish) |
| Clearcoat Roughness | float | The lacquer's roughness |
| Sheen | vec3 | Sheen colour (cloth, velvet) |
| World Position Offset | vec3 | Moves vertices (wind, waves, pulsing), in every pass so shadows follow; set **Bounds** in the graph settings to the furthest offset so moving geometry is not culled at the screen edge |

Unconnected outputs keep the material's own value (its base colour factor and textures,
its roughness and so on), so a graph can change just one aspect of a material.

## Material functions

A **material function** (`.matfunc`) is a reusable piece of graph, like Unreal's
Material Functions or Shader Graph's Sub Graphs: build "triplanar rock", "wet surface"
or "tiling detail normal" once and use it in any number of graphs. Editing the function
updates every graph that calls it.

* **Assets → New → Material Function…** (or **File → New Material Function…**, or the
  command palette) asks for a name and whether to start from a plain function or a
  material layer, and creates `assets/functions/<Name>.matfunc`. It opens in the same
  graph editor.
* Inside, **Function Input** nodes are the function's inputs and **Function Output**
  nodes its outputs (at most 8 of each, in the order of the nodes). Each has a name and
  a type (`float`, `vec2`, `vec3`, `vec4`, `texture` or `attributes`); a number input
  also has a default used when a call leaves it unconnected: a constant, or the mesh
  UVs, the world position, the world normal or the time (texture and attributes inputs
  must be connected). The input's default also drives the
  function's own preview, which shows the first output (a colour output as base colour,
  an attributes output as a whole material).
* In any graph, the add-node menu lists the project's functions under **Functions** as
  **Function · name** (layers under **Layers**); search by name ("wet rock" finds
  `wet_rock`). The node shows the
  function's own input and output names and converts wires like any pin of that type.
  **Open function** in its details opens the function; a function's details list the
  **Graphs using it**.
* Graphs always compile against the function as it is now. When a function's inputs or
  outputs change (renamed, retyped, added, removed), a graph opened in the editor
  updates its call nodes (an undoable "Update function pins" step): wires to pins that
  no longer exist come off, and a wire whose type no longer fits is reported on the
  call node.

Calls are inlined when the graph compiles, so a function costs nothing at run time
beyond its nodes. Functions may call other functions up to 8 deep; a function that calls
itself (directly or through another) is an error, as is a graph that expands to more
than 4096 nodes. A problem inside a function is shown on the call node, prefixed with
the function's name and the node it happened in ("inside, Multiply (b): …"). Materials
using a graph recompile when a function it calls changes, in the editor and in a running
game alike.

## Material layers

Layered materials (rock with moss, metal with rust, wet and dry ground) are built from
**material attributes**: one `attributes` wire that carries a whole surface (base
colour, metallic, roughness, normal, emissive, ambient occlusion), the way Unreal's
Material Attributes and Material Layers work.

* **Make Attributes** packs separate values into attributes (unconnected pins use the
  constants shown, a flat normal and no occlusion); **Break Attributes** unpacks them.
* **Layer Blend** mixes a **Layer** over a **Base** by **Alpha** (0 = base only,
  1 = layer only; clamped), per attribute. Feed alpha a mask: a texture channel, the
  world normal's Y for "moss on top", vertex colour painted with Tools → Paint Mesh
  ([editor-reference.md](editor-reference.md#mesh-painting)), a painted mask texture, noise.
* A **material layer** is a material function with an `attributes` output: create one
  with **New Material Function…** and the *Material layer* choice (it starts with Tint
  and Roughness inputs wired into Make Attributes). Layers appear in the add-node menu
  under **Layers**.
* Wire the final attributes into the Material Output's **Material Attributes** pin.
  Surface pins connected on their own still win, so a layered material can, say, keep
  a separate emissive.

A typical layered graph: two layer calls (Rock, Moss), a **Layer Blend** with the
world normal's Y (through Smoothstep) as alpha, into **Material Attributes**.

## Parameters and material instances

Parameter nodes become the material's tweakable values: in the material inspector they
show as sliders, colour pickers and texture pickers under the Shader row, grouped by
their group name; scripts set them with `set_shader_param`, `set_shader_vector` and
`set_shader_texture` ([scripting-api.md](scripting-api.md#custom-material-shaders)).
A material made with **Create Material** exposes every parameter to material instances
(`material.create_instance`), so instances override exactly those values, the way
Unreal's Material Instances do.

Two parameter nodes with the same name are one parameter (they must agree on its kind;
a texture and a number cannot share a name). Names must be identifiers (`glow_color`,
not `glow color`). New parameter nodes get a free name.

## Limits

The graph compiles to one custom shader, so the custom-shader budget applies: at most
**16 numbers** of parameters (a float counts 1, a colour 3, a vector 4; the graph
details show the count) and **4 texture parameters**. A graph file holds at most 512
nodes, 2048 links, 128 comments and 1 MiB. Very large graphs compile into large shaders:
noise and Voronoi nodes are the expensive ones (Voronoi samples 27 cells).

## File format

A `.matgraph` is RON text, readable and diff-friendly:

```ron
(
  description: "Cooling lava",
  preview: Sphere,
  bounds: 0.0,
  nodes: [
    (id: 1, pos: (360.0, 0.0), kind: Output),
    (id: 2, pos: (40.0, 0.0), kind: ColorParameter(name: "base_color", default: (0.8, 0.8, 0.8), group: "Surface")),
    (id: 3, pos: (40.0, 120.0), kind: Noise(Voronoi), values: {"scale": (4.0, 0.0, 0.0, 0.0)}),
  ],
  links: [
    (from: 2, output: "rgb", to: 1, input: "base_color"),
    (from: 3, output: "distance", to: 1, input: "roughness"),
  ],
  comments: [],
)
```

`values` holds the constants of unconnected inputs.

A `.matfunc` has the same format. Its interface nodes and calls look like this:

```ron
(id: 2, pos: (0.0, 0.0), kind: FunctionInput(name: "Tint", ty: Vec3, default: Value((0.8, 0.8, 0.8, 0.0)))),
(id: 3, pos: (0.0, 120.0), kind: FunctionInput(name: "Coords", ty: Vec2, default: Uv)),
(id: 4, pos: (480.0, 0.0), kind: FunctionOutput(name: "Layer", ty: Attributes)),
// In a graph that uses it: the call remembers the interface it last saw.
(id: 7, pos: (0.0, 0.0), kind: Function((path: "assets/functions/moss.matfunc", inputs: [...], outputs: [...]))),
```

A call's pins are named `in1`, `in2`, … and `out1`, `out2`, … in the function's order
(links use those names); the editor shows the function's own names. The generated WGSL is shown in the
graph details (and returned by `matgraph.check`), handy for learning the hook API or
for turning a graph into a hand-written shader.

## Automation

`matgraph.create`, `matgraph.get`, `matgraph.set`, `matgraph.check`, `matgraph.nodes`
(the catalog with every node's JSON), `matgraph.add_node`, `matgraph.set_node`,
`matgraph.connect`, `matgraph.disconnect`, `matgraph.remove_nodes`,
`matgraph.create_material` and `matgraph.users` build and inspect graphs over JSON-RPC
(they accept `.matfunc` paths too); `matfunc.create`, `matfunc.list`, `matfunc.users`
and `matgraph.add_function` create, list and call material functions;
see [rpc.md](rpc.md#material-graphs).
