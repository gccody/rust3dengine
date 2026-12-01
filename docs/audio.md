# ember-audio: streaming, mixer, voices and 3D

`crates/ember-audio` plays sound through [kira](https://docs.rs/kira) 0.12.
It knows nothing about the ECS: the runtime (`ember-runtime`,
`bindings_audio.rs` and `simulation.rs`) feeds it listener and emitter
positions every frame and translates `AudioSource` components and the
project manifest into its configuration. The Spark API is documented in
[scripting-api.md](scripting-api.md#audio).

```
            kira main track (listener volume)
                       │
                    master ── volume · mute · effects
     ┌────────┬────────┼────────┬────────┐
   music     sfx     voice      ui    project buses (any parent)
     │      ┌─┴──────┐            │
  voices  voices  spatial track ── voice (attenuation × cone gain, panning)
```

## Clips: decoded or streamed

| Mode | Memory | Used for |
|------|--------|----------|
| Static | decoded frames, 8 bytes per frame (~21 MB per stereo minute at 44.1 kHz) | short sounds; start instantly, overlap freely |
| Stream | nothing for file-backed clips (a path), the encoded bytes for packed bundles; plus ~290 KB of decode buffer per playing voice | music, ambience, long dialogue |

`LoadMode::Auto` probes the file header (nothing is decoded) and streams
clips at least `audio.stream_min_seconds` long (manifest, default 10 s).
`AudioSource.stream` and `audio.play_music` force streaming; formats whose
headers lack a frame count (some MP3s) fall back to decoding with a warning.
In a project directory streams read straight from the file
(`AssetSource::file_path`); exported games read from the `.pak` bytes.

The cache is keyed by normalized asset path. `Simulation::load_scene` stops
non-persistent voices and unloads every clip no voice plays and no script
pinned (`audio.keep_loaded`). `audio.unload` refuses clips still playing so
the memory report stays truthful. `audio.state` reports per-clip and total
bytes.

## Mixer buses

Built-in buses: `master`, `music`, `sfx` (default for game sounds), `voice`,
`ui`. Each bus is a kira sub-track of its parent, so volume, mute and effects
apply to everything below it. Volumes are linear (0..4) or decibels
(-60..+12, -60 = silence); fades interpolate in decibels and run on real
time.

Projects declare buses in `ember.project.ron`:

```ron
audio: (
  max_voices: 128,          // 8..256 audible voices
  stream_min_seconds: 10.0,
  buses: [
    (
      name: "ambience",     // 1-32 chars of a-z, 0-9, _
      parent: "sfx",        // default "master"
      volume_db: Some(-3.0),// or volume: 0.7 (linear)
      muted: false,
      pausable: Some(true), // default true for project buses
      delay_time: 0.35,     // echo time of the delay effect, fixed per bus
      effects: [
        (kind: "low_pass", params: {"cutoff": 2500.0}),
        (kind: "reverb", params: {"mix": 0.2}),
      ],
    ),
    (name: "ui", pausable: Some(false)),   // configure a built-in bus
  ],
),
```

Problems (invalid names, unknown parents, cycles, duplicates, unknown
effects or parameters, non-finite volumes, more than 40 buses) are reported
in the engine log under `audio` and skipped or corrected; the game still
runs. Hosts apply the section with `Simulation::configure_audio` (the editor
and `ember-player` do this before `start`).

### Effects

kira only accepts effects while a track is built, so every bus carries the
complete chain `high_pass → low_pass → compressor → delay → reverb` from
the start, fully dry. Adding an effect tweens its `mix` to the configured
wet level, removing it tweens back to dry (20 ms), so effects switch without
clicks and without rebuilding the track (which would cut every sound on the
bus). Parameters, ranges and defaults are listed in
[scripting-api.md](scripting-api.md#bus-effects); finite out-of-range
values are clamped, non-finite ones rejected.

## Voices

* **Priority and stealing.** At most `max_voices` voices are audible. A new
  voice past the limit steals, in order: a voice that is fading out after a
  stop, else the lowest-priority voice, the oldest among equals — but only
  if that victim does not outrank the new sound. Otherwise the new sound is
  *virtual*: silent, but tracked and timed like any voice. `audio.state`
  counts `stolen` and `dropped` voices.
* **One-shot pooling.** `max_instances` (per source, or per clip with
  `audio.set_max_instances`) caps simultaneous voices of a clip; one more
  recycles the oldest instance (`recycled`), so rapid fire never floods the
  mixer with one sound.
* **Fades.** Fade in at start (`AudioSource.fade_in`, `audio.play_fade`),
  fade a voice's volume (`audio.fade_to`), stop with a fade
  (`audio.stop_fade`). A voice that is fading out reports
  `is_playing == false` immediately but keeps its slot until silent.
* **Entities.** Every voice an entity starts (`play_sound`, `play_clip`,
  `play_on_start`) is tracked per entity, follows its position and facing,
  and is stopped by `stop_sound`. When the entity is destroyed its loops
  fade out (50 ms) and its one-shots finish where they are.
* **Music.** `audio.play_music` / `crossfade_music` play one streamed,
  looping, persistent voice on `music` with priority 900; starting new music
  crossfades the old one out.

## Pause

`Audio::set_game_paused` pauses every *pausable* bus (all built-ins except
`master` and `ui`; project buses unless declared otherwise). A paused kira
track stops processing its sounds, so they keep their playback position and
continue from it. The simulation pauses game audio while the time scale is 0
(`time.set_scale(0)`) or the host paused it (`Simulation::set_paused`, used
by the editor's pause). A bus nested under a pausable bus is paused with it.
Leaving play mode in the editor stops every voice, persistent ones included.

## 3D

Spatial voices live in their own kira spatial track (panning between the
listener's ears) whose volume Ember sets every frame to
`attenuation(distance) × cone(angle)`:

| Model | Gain for `min < d < max` (`f` = rolloff factor) |
|-------|-----------------------------------------------|
| `Linear` | `1 - f·(d - min)/(max - min)` |
| `Inverse` (default) | `min / (min + f·(d - min))` |
| `Exponential` | `(d / min)^-f` (`f = 2`: inverse square) |

Every model is 1 within `min_distance` and fades linearly to 0 over the last
10 % of the range, so voices are silent beyond `max_distance`. Cones
(`cone_inner_angle`, `cone_outer_angle`, `cone_outer_volume`, around the
entity's forward −Z axis) blend from full volume to the outer volume.

Doppler (`AudioSource.doppler`, `audio.set_doppler`; 0 = off) uses the
velocities of the emitter and the listener entity, both estimated from
their motion (smoothed over 50 ms; jumps faster than the speed of sound are
treated as teleports). The ratio `(c + v_listener) / (c - v_source)` with
`c` = 343 m/s, limited to 0.25–4, multiplies the voice's pitch.

## Headless operation and inspection

`Audio::silent()` (and `Audio::new()` without a device) runs kira's mock
backend: the full track graph exists but nothing is rendered in real time.
Every voice is additionally tracked *logically* — playback position advanced
by real time unless the voice or its bus is paused, fades, spatial gain,
doppler rate — so game logic and tests see the same lifetimes a player
hears. `Audio::state()` returns that model as serializable data; the editor
exposes it as the `audio.state` RPC method and `audio.set_bus` changes a bus
of the running game (see [rpc.md](rpc.md)).

## Limits

* At most 256 audible voices and 40 buses.
* A bus's delay time is fixed when the bus is created (scripts can change
  the delay's feedback and mix).
* Virtual voices stay silent for their whole life; they are not promoted
  when a slot frees up.
* Time scales other than 0 do not change audio speed (no slow-motion pitch).
