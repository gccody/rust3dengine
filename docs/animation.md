# Animation graphs, retargeting and IK

An **animation graph** (`.animgraph.ron`) is a state machine that decides what a
character's animator plays. Scripts only set the graph's *parameters*
(`speed`, `grounded`, `jump`); the graph picks the clips, blends them, and
crossfades between them. It is Ember's equivalent of Unreal's Animation
Blueprint state machines and Unity's Animator Controller.

Without a graph, scripts play clips directly (`play_animation`,
`crossfade_animation`, blend spaces and layers by hand; see
[scripting-api.md](scripting-api.md#animation)). Both work; a graph keeps the
"which clip when" rules out of the gameplay code and lets an animator tune them
while the game runs.

## Quick start

1. Import an animated model (a glTF/GLB with clips) and place it.
2. Select it. In the inspector's **Animator** section, click **New graph…**
   (or right-click the model in the Assets panel → **Create animation graph…**,
   or **File → New Animation Graph…**). The new graph has one state per clip
   and, when the model has walk and run clips, a **Locomotion** blend space
   driven by a `speed` parameter (idle at 0, walk at 1.5, run at 5).
   **New graph…** also drives `speed` by how the character moves (see
   [Driving parameters](#driving-parameters-without-a-script)), so it walks
   and runs as it moves with no script at all.
3. The graph opens in its panel next to the scene view. Shift+drag from one
   state to another to add a transition, select it, and give it a condition.
   **Preview** in the panel's tool bar plays it on the model right there
   (see [Previewing](#previewing-without-playing)).
4. For anything the drivers do not measure (a jump button, an attack), set the
   parameters from a script:

```spark
fn on_update(dt: float) {
    let v = self.character_velocity
    self.set_anim_float("speed", vec2(v.x, v.z).length())
    if input.action_pressed("jump") {
        self.set_anim_trigger("jump")
    }
}
```

5. Press Play. The panel shows the running graph live (see
   [Debugging](#debugging-in-play-mode)).

## The graph editor panel

Double-click a graph in the Assets panel (or **Open graph editor** in the
Animator section) to open it. The panel has three columns:

| Column | What it does |
|--------|--------------|
| **Parameters** (left) | The values scripts set. **+** adds a float, int, bool or trigger; click a name to rename it (conditions and blend spaces follow the rename); right-click for its type or Delete. The number is the starting value. |
| **Canvas** (centre) | The layer's state machine. **Entry** points at the state the layer starts in (marked with an orange stripe); **Any State** is the source of transitions that can fire from every state. |
| **Details** (right) | What is selected: a state, a transition, or (nothing selected) the graph's model and the layer's settings and problems. |

The tool bar switches layers (**+** adds one), picks the character the panel
debugs or poses when several use the graph, shows the graph's problems, and
frames all nodes.

### Canvas controls

| Input | Action |
|-------|--------|
| Drag a node | Move it (snaps to a 10-unit grid; hold Alt for free placement) |
| Shift+drag from a node to a state | New transition (from Entry: set the entry state) |
| Right-click a state → Make Transition, then click the target | Same, without Shift |
| Right-click empty space | Create State: empty, from a clip, Blend Space 1D or 2D |
| Right-click a state | Make Transition, Set as Entry State, Duplicate, Delete |
| Click a node or an arrow | Select it (the Details column edits it) |
| Delete / Backspace | Delete the selected state (with its transitions) or transition |
| Ctrl+D | Duplicate the selected state |
| Wheel / pinch | Zoom around the pointer |
| Drag empty space, or middle-drag | Pan |
| F | Frame all nodes |
| Esc | Cancel Make Transition |

Every edit is written to the file when the interaction ends (the mouse is
released, a text field is left) as one undo step, so **Ctrl+Z** undoes graph
edits like scene edits. The panel reloads the file when it changes on disk.

### States

A state plays a **motion**:

* **Clip**: one of the model's clips.
* **Blend Space 1D**: clips placed on a line and blended by one float
  parameter (idle at 0, walk at 1.5, run at 5 by `speed`).
* **Blend Space 2D**: clips placed on a plane and blended by two float
  parameters (strafing by sideways and forward velocity). The points are
  triangulated; the weights inside a triangle are barycentric.

The **blend space editor** in the Details column shows the clips as dots.
Drag a dot to move it; click or drag elsewhere to move the white preview
point, and every clip's weight there is shown next to it. Tick **Pose the
model** to pose the debugged character at the preview point and the chosen
**Phase** of its cycle (an undoable preview, like the Animator's clip
preview). The list below the plot edits the clips and positions exactly.

A state also has a **Speed** (negative plays backwards), an optional
**Speed × param** (a float parameter the speed is multiplied by: stride
matching), and **Loop** (off: hold the last frame).

### Transitions

A transition crossfades from one state to another over its **Crossfade**
seconds when:

* all of its **conditions** hold (a float `>` / `<` a value, an int `==` /
  `!=` / `>` / `<`, a bool true or false, a trigger set), and
* its **exit time** has passed, if it has one: in loops of the source state
  (1 = the end of the first loop, 0.5 = halfway). On a looping state an exit
  time below 1 fires at that point of any loop.

A transition with neither never fires (the Details column says so).

Each frame, a layer checks the **Any State** transitions first, then the
current state's own, each list in the order shown in the Details column (the
arrows change it). The first that can fire wins. A trigger is **consumed**
when a transition that tests it fires, so one `set_anim_trigger("jump")` makes
one jump. An Any State transition does not restart the state it leads to while
that state plays, unless **Can restart** is ticked.

Drawing the way back of a two-way pair starts with the opposite conditions
(`speed > 4` there, `speed < 4` back), so the pair does not flip every frame.

### Layers

Layer 0 (**Base**) plays on every bone. Further layers sit on top of it:

* **Weight** (0 to 1): how much the layer covers the layers below.
* **Additive**: add the layer's motion, relative to each clip's first frame,
  instead of replacing the pose (aim offsets, breathing, recoil).
* **Bone mask**: the layer moves only these bones and everything under them
  (an upper-body layer masked to the spine waves while the legs keep
  walking). Empty: every bone.

Each layer has its own states, transitions and entry state; all layers read
the same parameters.

### Notifies

Notifies (animation events) are named markers on a clip's timeline. When the
clip plays past one, the character's scripts get
`on_animation_event(name)`: footsteps, sounds, the frame a hit lands. A
selected state with clips shows a **Notifies** timeline: click it to move the
playhead, double-click (or **Add notify at …**) to add a marker there, drag a
marker to move it, and edit the selected marker's name and time below.
Graph notifies apply to every character using the graph; the Animator
section's **Events** timeline (under Preview) edits markers of that one
character.

### Montages

A graph's **Montage slots** (in the details column when nothing is
selected: name, bone mask, Add slot) name the places
scripts play one-shot clips: `self.play_montage("Slash", "UpperBody")` plays
`Slash` once over whatever the state machines play, blending in and out (0.2 s
by default), only on the bones of the slot's mask (empty: the whole body).
The full-body slot `Default` always exists. Slots sit above every layer;
notifies on a montage's clip fire like any other, and the scripts get
`on_montage_ended(clip, slot, interrupted)` when it is over. A full-body
montage drives root motion by its weight (an attack lunge moves the
character). The rest of the API (explicit blend times and speed, stopping,
querying, slots made by scripts) is in
[scripting-api.md](scripting-api.md#montages).

## Retargeting

A character can play another character's animations: a mannequin's walk cycle
on a taller hero, a Mixamo clip on a rig exported from Blender with other bone
names and other bone axes. Open the model's import settings (the Animator's
**More clips: From other models…** button, or the model's Import Settings in
the Assets panel) and under **Animations from other models** pick the model
whose clips to borrow. Its clips then belong to this model like its own: they
are listed by the Animator (marked with a link, "from <model>" on hover), the
graph editor's motion pickers, sequences and scripts (`play_animation("Walk")`).
A clip whose name the model already has keeps the model's own.

How a clip is carried over (once, when the model's clips load; playing a
borrowed clip costs what playing a native one does):

* **Bones match by name.** Equal names first, then a canonical form that
  ignores namespaces (`mixamorig:`), exporter prefixes (`DEF-`, `Bip01`),
  separators, case, the spelling of sides and common synonyms, so
  `mixamorig:LeftUpLeg`, `thigh_l`, `Thigh.L` and `Bip01 L Thigh` are one
  bone. The section shows "12 of 14 bones matched"; open **Bone map** to see
  every bone with the bone driving it and pick a different one (or none) where
  the names are unusual. Picks are marked •, and **Match automatically again**
  forgets them.
* **Rotations transfer relative to the rest poses.** Each bone's change of
  *world* rotation from its rest pose on the source is applied to the matching
  bone's world rest rotation, so bones with different axes, a root turned by a
  Z-up export and extra or missing bones in between all come out right. The
  two rest poses must show the same posture: both in T-pose, or both in
  A-pose.
* **Proportions stay the target's.** Only rotations transfer; bone lengths
  are the target's own.
* **The hips' motion scales with the legs.** The source's root-motion bone
  (the hips) moves by its change from rest times the ratio of the two leg
  lengths (hip height above the lowest bone under it), so a long-legged
  character covers ground in proportion and its feet do not slide. Root
  motion, read from that translation, follows. Root motion is taken across
  the world's up axis, also for rigs whose hips sit under a turned node.
* Cubic-spline clips are sampled at 30 keys a second; scale and morph-weight
  channels are not carried over.

The settings live in the model's `.import.ron` (`animation_sources: [(model:
"models/mannequin.glb", clips: ["Walk"], bone_map: {"spine_01":
"mixamorig:Spine"})]`); `model.set_import_settings` and
`model.retarget_report` (the bone matches) do the same over RPC. Borrowing is
not transitive (a source's own borrowed clips are not followed), so it can
never loop.

### The Retarget Animations window

**Tools → Retarget Animations…** (or the command palette: "retarget") sets the
same thing up while you watch it work, as Unreal's IK Retargeter does. It opens
on the selected object's model (or the model selected in the Assets panel) as
the **Target**; pick the **Source** whose clips to use.

* **Side by side.** The source plays a clip on the left in its own animation,
  the target plays the same clip retargeted on the right, in lockstep. Pick the
  clip, pause, scrub both with the time bar, change the speed, show the bones
  (the bone button), orbit, pan and zoom like the scene view. A clip that moves
  no matched bone of the target is marked "does not retarget".
* **Fix the map.** Below the picture are the import settings' rows: the clips
  taken, "12 of 14 bones matched", the problems and the **Bone map**. Every
  pick re-runs the retarget on the preview at once (nothing is saved yet), so a
  leg left standing or a twisted arm is seen and fixed in one go.
* **Use on <target>** stores the source, with its bone map and clip choice, in
  the target's import settings: from then on every instance of the target plays
  the clips (retargeted each time it loads).
* **Bake clips** writes the retargeted clips to a `.glb` of their own (default
  `<target>_from_<source>.glb` next to the target; type another path in the
  field): the target's skeleton (its nodes and rest pose, no meshes) and the
  clips, as Unreal exports retargeted animations to new sequences. Borrowed
  from, every bone matches by name, so the clips play exactly as previewed
  without the source model, which can then leave the project; models built
  like the target can borrow them too. **Use baked clips on <target>** switches
  the target from the source to the baked file. Baking is one undo step.

Over RPC: `retarget.preview` (open or update the preview, scrub and step it),
`retarget.apply`, `retarget.bake` and `retarget.close`; see
[rpc.md](rpc.md#animation-retargeting).

## Driving parameters without a script

An Animator's **Drive parameters** section sets graph parameters every frame
from how the object moves, the way an Unreal animation blueprint reads the
character's velocity. Each driver maps a parameter to one of:

| Source | Value |
|---|---|
| Horizontal speed | speed over the ground (m/s): walk/run blend spaces |
| Speed | speed in any direction (m/s): swimming, flying |
| Vertical speed | up/down velocity (m/s): jump and fall states |
| Forward speed | velocity along the object's forward axis (−Z; negative backwards) |
| Sideways speed | velocity along its right axis (+X): strafing blend spaces |
| Turn rate | degrees per second of turning (positive to the left) |
| Grounded | 1 on the ground, 0 in the air (a character controller's own ground test; other objects count as grounded while not moving up or down) |

Everything is measured from the object's world position and heading between
frames, so it works for character controllers, physics bodies, navigation
agents, scripts and root motion alike; a teleport reads as standing still.
**Scale** multiplies the value (−1 for a model built facing backwards, 3.6
for km/h) and **Smoothing** (seconds) hides the jitter of physics-driven
movement. While the game runs, each driver shows its live value. Drivers set
their parameters before the graph steps, after the scripts' `on_update`, so a
driven parameter wins over a script setting the same one; scripts keep
setting the others. In files: `drivers: [(parameter: "speed", source:
HorizontalSpeed, scale: 1.0, smoothing: 0.1)]` on the `Animator`
(`animgraph.assign` with `drive: true` adds the locomotion driver over RPC).

## Previewing without playing

**Preview** in the panel's tool bar opens a viewport of its own above the
parameters (like Unreal's Persona): the graph's model (or the model of the
first character using it; pick another in the preview's header) stands on a
floor under a neutral studio light and plays the graph. Nothing in the scene
changes and the game does not start.

* Drag in the viewport to orbit, right or middle drag to pan, the wheel to
  zoom; double-click or F frames the model again. The camera follows the
  model when root motion carries it.
* The Parameters column shows the preview's live values with sliders (their
  range is the span of the blend spaces using them); triggers get a **Fire**
  button. The canvas highlights the playing state, crossfades and the blend
  position exactly as in play mode, and a selected blend state shows its
  weights.
* Play/pause, restart and the playback speed are under the viewport.
  **Plays** switches between the graph and any single clip of the model; a
  clip gets a scrub bar (dragging it pauses).
* **Root motion** moves the model by the animation's root motion (it is put
  back in the middle after a few metres, so a walk can be watched forever);
  off, the clips play in place. **Skeleton** draws the bones.
* Saving an edit to the graph reloads it into the preview, keeping the
  parameters and states.
* While the game runs, the parameters, canvas and blend spaces always show the
  debugged character (**Live** in the tool bar), never the preview's own
  values, and the preview mirrors that character: it plays the same states and
  blends. Stopping the game gives the preview back the values you set by hand.

`animgraph.preview` does the same over RPC.

## Debugging in play mode

While the game runs, the panel shows the debugged character (pick another in
the tool bar):

* the current state of the layer is highlighted, with a bar showing its
  progress through the current loop;
* a running crossfade lights its arrow, with a dot moving along it;
* the Parameters column shows the live values: change them, or press
  **Fire** on a trigger, to test transitions without playing;
* a selected blend state shows where its parameters currently sit.

Edits made while the game runs are written and reloaded into the running
game at once: every character using the graph keeps its current state where
the state still exists. Tune crossfades and conditions live, then keep them
(play mode does not discard file edits).

## The file format

Graphs are RON text (written by the editor, readable by hand and in diffs):

```ron
(
  model: "assets/models/Fox.glb",
  parameters: [
    (name: "speed", kind: Float, default: 0.0),
    (name: "jump", kind: Trigger, default: 0.0),
  ],
  layers: [
    (
      name: "Base",
      entry: "Locomotion",
      states: [
        (
          name: "Locomotion",
          motion: Blend1D(parameter: "speed", points: [
            (clip: "Survey", value: 0.0),
            (clip: "Walk", value: 1.5),
            (clip: "Run", value: 5.0),
          ]),
          position: (0.0, 0.0),
        ),
        (name: "Jump", motion: Clip(clip: "Jump"), looping: false, position: (240.0, 0.0)),
      ],
      transitions: [
        (from: "Any State", to: "Jump", duration: 0.1, conditions: [(parameter: "jump", op: IsTrue)]),
        (from: "Jump", to: "Locomotion", duration: 0.25, exit_time: Some(1.0)),
      ],
    ),
  ],
  events: [(clip: "Walk", name: "footstep", time: 0.35)],
)
```

* `model` is the model the editor lists clips and bones from; any model with
  clips of the same names can use the graph.
* `kind`: `Float`, `Int`, `Bool` or `Trigger`. `op`: `Greater`, `Less`,
  `Equal`, `NotEqual`, `IsTrue`, `IsFalse`.
* `from: "Any State"` (or `""`) makes an any-state transition.
* Layers also take `weight`, `additive` and `mask` (bone names).
* `slots: [(name: "UpperBody", mask: ["Spine"])]` adds montage slots (at most
  8 with `Default`; omitted when there are none).
* `position` fields only place the nodes in the editor.

Limits (a larger file is refused): 64 parameters, 8 layers, 128 states and
512 transitions per layer, 8 conditions per transition, 32 clips per blend
space, 1024 notifies, names up to 64 characters, files up to 4 MiB.

**Problems** (a clip the model does not have, a transition to an unknown
state, a condition on an unknown parameter, a bone mask naming no bone) are
listed in the panel (the tool bar's warning chip, the layer details, a
warning sign on the state) and by `animgraph.check`. The game still plays
what it can and logs each problem once.

## Scripts and automation

* Spark: `animation_graph`, `set_anim_float/int/bool/trigger`,
  `reset_anim_trigger`, `anim_float/int/bool`, `anim_state`,
  `anim_state_time`, `anim_in_transition`, `play_anim_state`, and the
  montages (`play_montage`, `stop_montage`, `on_montage_ended`, ...); see
  [scripting-api.md](scripting-api.md#animation-graphs-state-machines).
* Editor RPC: `animgraph.create`, `get`, `set`, `check`, `clips`, `assign`,
  `users`, `preview_blend`, `state`, `set_parameter`; `model.retarget_report`,
  the `animation_sources` of `model.set_import_settings` and the `retarget.*`
  methods (preview, apply, bake) for [retargeting](#retargeting); see
  [rpc.md](rpc.md).

## Runtime behaviour

Graphs are compiled once per graph and model and shared by every character
using them. Each frame, every character's graph is evaluated on the animation
system's worker threads together with the clip sampling: deterministically
(the same result on any thread count) and without allocating once its states
were entered, so a crowd of graph-driven characters costs about as much as the
same crowd playing clips by hand.

## Inverse kinematics

IK adjusts the animated pose so hands reach things, heads look at things and
feet stand on uneven ground, without code. Like Unity's Animation Rigging
constraints and Godot's `SkeletonIK3D`, three components sit **on the bone they
move** (bones of imported models are entities in the Hierarchy); the chain
above it is the hierarchy, so nothing else has to be named.
**Add Component → Animation** offers them:

| Component | Put it on | What it does |
|-----------|-----------|--------------|
| **Two Bone IK** | a hand or foot | Bends the limb (the bone's parent and grandparent: elbow and shoulder, knee and hip) so the bone reaches **Target**, an entity (or a fixed world **Position**). **Pole**: an entity the elbow or knee points towards (an empty in front of the knee); without one the bend of the animation is kept. **Match rotation** also turns the hand to the target's rotation (hands on a wheel). Bones never stretch: an unreachable target gets the straight limb pointing at it. |
| **Look At IK** | a head, an eye, a turret | Turns the bone's **Aim axis** (+Z for glTF characters) towards the target, at most **Max angle** away from the animation's direction. **Bones** spreads the turn over the bone and its parents (3 = head, neck and chest a third each), which looks natural for large turns. |
| **Foot IK** | each foot | Casts a ray down through the animated foot (from **Step height** above to **Reach down** below it, on **Ground layers**, never hitting the character's own colliders) and moves the foot by how much the ground there differs from the character's floor (the entity with the Animator), so a lifted foot stays lifted by the same amount over a step. **Align to slope** tilts it onto the surface (up to **Max slope**). Give both feet the same **Pelvis** (the hip bone) and the hips lower so the lower foot reaches down. **Speed** smooths steps (0 = at once). |

Every component has a **Weight** (0 = the animation, 1 = fully solved). The
inspector names the chain it found (`Chain: Hips → Knee → Foot`) or warns when
the component is on a bone without a parent and grandparent. With the bone
selected, the viewport draws the chain (yellow), the line to the target and its
marker (cyan), the pole (magenta), the aim direction and the foot's ground ray,
so a rig can be set up before pressing Play.

**When it runs.** In play mode, every frame after the animators wrote their
poses and before `on_late_update`: feet first (they may lower the hips the arms
hang from), then two-bone chains, then look-ats, each in entity order. A
script's `on_late_update` still has the last word. Bones that no clip animates
get their own pose back when the IK lets go (weight 0, no target), so a head
does not stay turned. Scripts drive the components with `set_ik_weight`,
`set_ik_target`, `set_ik_target_entity`, `clear_ik_target`, `set_ik_pole` and
`is_foot_grounded` (see
[scripting-api.md](scripting-api.md#inverse-kinematics)); targets, poles and
pelvises are entity references that prefabs and copies remap like joint
targets. The editor's RPC edits them like any component (`component.set`,
`two_bone_ik`, `look_at_ik`, `foot_ik`).

Clips made for another skeleton play through [retargeting](#retargeting).
