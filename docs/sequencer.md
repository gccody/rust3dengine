# Sequencer: cinematics and the timeline

A **sequence** (`.sequence` asset) is a keyframed cinematic, like a Level Sequence in
Unreal's Sequencer or a Timeline asset in Unity. It holds **tracks** over a time span:

| Track | Drives |
|-------|--------|
| **Transform** | An entity's position, rotation (Euler degrees, as the inspector shows them) and scale, one curve per channel. |
| **Property** | Any number, vector or colour of one of the entity's components: a light's intensity or colour, a material parameter, a camera's field of view, a post-process volume's exposure. One curve per channel. |
| **Scene setting** | A number of the Scene Settings (`environment.exposure_ev`, fog density, sun intensity…), which belong to no entity. |
| **Camera cuts** | Which camera the game looks through from each cut on, with an optional **blend** (seconds) from the previous cut's camera. |
| **Animation** | Clip sections played on the entity's animator (start, end, clip offset, speed, loop). |
| **Audio** | Sounds started at given times, positioned at the track's entity (or not positioned when the track has no target). |
| **Events** | Keys that call `on_sequence_event(name)` on the Sequence Player's scripts and, when a function is named, a `pub fn` of the target's scripts. |

Keys interpolate to the next key in one of four ways: **Constant** (a step), **Linear**,
**Ease** (slow out, slow in; the default) and **Bézier** (with in and out handles you drag
in the curve editor).

Tracks name their entity by **path**: the names from a root down the hierarchy
(`"Car/Body"`). A sequence is an asset of its own, so the same cinematic can play in
several scenes, and an empty target means the entity carrying the Sequence Player (a door
sequence on a door prefab animates whichever door plays it).

## Making a sequence

**File → New Sequence…** (or **New → Sequence…** in the Assets panel) asks for a name and a
folder (`assets/sequences` by default), writes a five-second sequence at 30 fps and opens it
in the **timeline** panel. Double-click a `.sequence` in the Assets panel to open it later.

### The timeline panel

The toolbar holds, left to right:

* **Transport**: go to start (Home), previous frame (←), play/pause (Space), next frame (→),
  go to end (End), **Loop** (play the loop range over and over), and the playhead's time and
  frame (drag or type to move it).
* **Key** (K): key the selected entities' position, rotation and scale at the playhead. The
  first key of an entity makes its transform track.
* **+ Track**: add a transform, property (a submenu of the selected entity's numeric fields),
  camera cut, animation, audio or event track, a scene setting, or a camera cut to one of
  the scene's cameras.
* **Camera lock** (camera icon): the viewport looks through the sequence's camera cuts at
  the playhead, blends included. Unlock to get your editor camera back where it was.
* **Preview** (eye): show the sequence in the viewport (on by default).
* **Curves**: the curve editor under the lanes, for the channel picked in the track list.
* **Fit** (F): zoom to the whole sequence.
* **Render…**: File → Render Sequence… for this sequence (below).

Under it, the **track list** (left) has one row per track: a caret expands a transform or
property track into its channels (Position X, …), the eye mutes a track. The **lanes**
(middle) show keys as diamonds, camera cuts and animation or audio sections as bars, events
as flags; the orange bar on the ruler is the loop range. The **details** column (right)
edits what is selected: a key's time, value and interpolation, a cut's camera and blend, a
section's clip, an event's name and function, a track's name and target, and the
sequence's length, frame rate, loop range and description.

| Do | How |
|----|-----|
| Move the playhead | Click or drag the ruler. |
| Select | Click a key or bar; Shift+click adds to the selection. A diamond on a track's own row stands for every channel keyed at that time. |
| Move keys | Drag them; they snap to frames (hold Alt to move freely). |
| Delete | Del or Backspace, or right-click → Delete. |
| Interpolation | Right-click a selected key → Constant, Linear, Ease or Bézier. |
| Add at a time | Right-click a lane → Add key / camera cut / animation section / sound / event here. |
| Loop range | Drag the ends of the orange bar on the ruler, or right-click → Set loop start / end here. |
| Zoom | Ctrl+wheel (around the pointer); F fits the whole sequence. |
| Pan | Middle-drag, Shift+wheel or a horizontal wheel. |

Edits are written to the `.sequence` file when the mouse button is released, and each one
is a step of **Edit → Undo**.

### Keying from the inspector

While a timeline is open, each component card in the inspector that can be keyed gets a
**◆** button in its header, at the playhead of the open timeline:

* on **Transform**, ◆ keys position, rotation and scale (like Key in the timeline);
* on any other component, ◆ opens the list of its numeric fields (an `intensity`, a
  `color (3)`): pick one to key its current value, which makes the property track the first
  time.

So the usual way to animate is: move the playhead, change the entity (gizmo or inspector),
press K or ◆. The **Sequence Player** card has **Open in Timeline** for its sequence.

### What the viewport shows

While the timeline is open, the viewport shows the scene **as the sequence poses it at the
playhead**: keyed transforms and properties, animation poses, scene settings. This preview
lives in a copy of the scene, so scrubbing never changes the scene file. The gizmos and the
inspector still edit the scene itself: the move gizmo sits on the object where the preview
shows it, a drag starts from that pose, the object shows where you put it until the playhead
moves again, and keying it records that position. Closing the timeline, or pressing Play,
shows the scene again.

**Sound.** While the timeline plays (Space), its audio sections play along: the ones the
playhead reaches start on time, and starting playback (or clicking the ruler while it
plays) joins the sections already under the playhead part-way through. Moving the playhead
while stopped plays short *grains*, about 85 ms of each sound under the playhead from that
point, at most one burst every 40 ms, so dragging across a line of dialogue sounds like
scrubbed tape and holding still is silent. Muted tracks stay silent; sounds are not
positioned in the editor. They play on the editor's own mixer (not the game's), and Play
stops them. Scrubbing fires no events; events fire in the game and in renders, and movies
are silent.

## Playing a sequence in the game

Add a **Sequence Player** component (Add Component → Animation) and pick the sequence:

| Field | Meaning |
|-------|---------|
| `sequence` | The `.sequence` asset. |
| `play_on_start` | Start when the game starts or the entity is spawned (default on). |
| `looping` | Play the loop range over and over instead of stopping at the end. |
| `speed` | Playback speed (1 = real time). |
| `hold_last_frame` | At the end, keep looking through the last cut's camera instead of the scene's camera. |

The player runs every frame after the animators and before `on_late_update`, so its keys
override what `on_update` wrote and `on_late_update` still has the last word. While a
sequence with camera cuts plays, the game looks through a runtime camera, "Sequence
Camera", that follows the cuts; the scene's own camera comes back when it stops or ends.

Scripts control it with `play_sequence()`, `pause_sequence()`, `stop_sequence()`,
`seek_sequence(t)`, `set_sequence(path)`, `sequence_time()`, `sequence_duration()` and
`is_sequence_playing()` on the player's entity, and get `on_sequence_event(name)` and
`on_sequence_finished(sequence)`; see [scripting-api.md](scripting-api.md#sequences).
The first frame of a playback shows the sequence at 0 s (keys at 0 apply, events at 0
fire) and time runs from the next frame on, so a render's first image is the sequence's
first frame. Playback is deterministic (the same frames give the same world), and an edited sequence is
reloaded by a running game, so timeline edits show in Play mode.

## Rendering a sequence to a movie

**File → Render Sequence…** (or Render… in the timeline) plays the scene as it is now
(unsaved edits included) with the sequence from its first frame, scripts running, at a fixed
frame rate on a worker thread, and writes `000001.png`, `000002.png`, … into a folder
(`renders/<name>` in the project by default). With **Encode MP4** and `ffmpeg` on the PATH
it also writes `movie.mp4` (H.264). Pick the size (720p, 1080p, 2160p or any) and the frame
rate (the sequence's own by default). A window at the bottom right shows the progress with
Cancel, then Open folder.

From the command line, the player does the same:

```sh
ember-player --project my_game --write-movie out/ --movie-sequence assets/sequences/intro.sequence
```

See [movie.md](movie.md) for the movie writer's options.

## Automation

Every operation is reachable over JSON-RPC (`sequence.create`, `get`, `set`,
`key_transform`, `key_property`, `key_setting`, `add_camera_cut`, `fields`, `sample`,
`preview`, `end_preview`, `render`, `control`); see [rpc.md](rpc.md#sequences).

## File format

A sequence is RON text, small enough to read and merge:

```ron
(
  description: "Lifts the crate and fires two events.",
  duration: 0.5,
  frame_rate: 30.0,
  tracks: [
    (
      name: "Lift",
      target: "Crate",
      kind: Transform((
        position: ([], [(time: 0.0, value: 0.0, interp: Linear), (time: 0.5, value: 1.0)], []),
      )),
    ),
    (
      name: "Cues",
      kind: Event((keys: [(time: 0.1, name: "a"), (time: 0.2, name: "b", function: "open")])),
    ),
  ],
)
```

Files are checked when read: at most 8 MiB, 512 tracks, 20 000 keys per curve and 4096
cuts, sections or events per track, an hour long, 1 to 240 fps, and every number finite.
