# ember-audio: streaming, mixer, voices and 3D

`crates/ember-audio` plays sound through [kira](https://docs.rs/kira) 0.12.
It knows nothing about the ECS: the runtime (`ember-runtime`,
`bindings_audio.rs` and `simulation.rs`) feeds it listener and emitter
positions and physics velocities every frame and translates `AudioSource`
components and the project manifest into its configuration. The Spark API
is documented in [scripting-api.md](scripting-api.md#audio).

```
            kira main track (listener volume)
                       │
                    master ── volume · mute · effects
     ┌────────┬────────┼────────┬────────┐
   music     sfx     voice      ui    project buses (any parent)
     │      ┌─┴──────┐            │
  voices  voices  spatial track ── voice (attenuation × cone gain, panning)
```

## Migrating from the first audio system

* **Distance attenuation is unchanged by default.** Ember used kira's
  default curve — linear in decibels from 1 m (silence, -60 dB, at the
  maximum distance; about -11 dB at 10 m of 50). That curve is the
  `LinearDb` model and the default for `audio.play_at`, for `AudioSource`
  components saved without a `rolloff` and for new sources. The other models
  (`Linear`, `Inverse`, `Exponential`) are opt-in; `Inverse` is markedly
  quieter at mid range (-20 dB at 10 m), so retune levels when switching.
  `crates/ember-runtime/tests/audio_levels.rs` plays the bundled games and
  checks every spatial voice against the original curve.
* `e.play_sound()` behaves as before — it restarts the source's clip — and
  now returns the voice. Overlapping one-shots from one entity use
  `e.play_clip(path)`, an entity's own loop `e.play_clip_looped(path,
  volume)`.
* Sounds past the voice limit used to be silent for good. They are now
  *virtual* and resume when a slot frees up (see below).

## Clips: decoded or streamed

| Mode | Memory | Used for |
|------|--------|----------|
| Static | decoded frames, 8 bytes per frame (~21 MB per stereo minute at 44.1 kHz) | short sounds; start instantly, overlap freely |
| Stream | nothing for file-backed clips (a path), the encoded bytes for packed bundles; plus the per-stream footprint below while playing | music, ambience, long dialogue |

`LoadMode::Auto` streams clips at least `audio.stream_min_seconds` long
(manifest, default 10 s); `AudioSource.stream` and `audio.play_music` force
streaming. In a project directory streams read straight from the file
(`AssetSource::file_path`); exported games read from the `.pak` bytes.

Every streamed clip is **probed and validated once, at load**: format,
sample rate and length are read from the headers (formats without a length,
such as MP3 without a Xing frame, are measured by scanning packet durations —
no decoding) and a packet near the end is decoded, so a truncated or corrupt
file is rejected at load instead of failing mid-game. `Auto` falls back to a
full decode when only the probe fails. Starting a stream then does **no I/O
on the game thread**: Ember's own decoder (`decoder.rs`) opens the file on
kira's decode thread. If the data turns out to end early anyway (the file was
changed while the game runs) the decoder reports an error instead of
spinning; the voice stops and the error appears in the engine log under
`audio`. Playing a stream whose file was deleted is an error.

Each playing stream is one kira decode thread (it polls every millisecond
while its buffer is full) plus a ring buffer and decoder state. Measured
resident memory per stream, enforced as an upper bound by
`crates/ember-audio/tests/stream_resources.rs` against the process's RSS:

| Format | Per stream |
|--------|------------|
| WAV | ≤ 480 KiB |
| MP3, FLAC | ≤ 640 KiB |
| Ogg Vorbis | ≤ 1.8 MiB |

`audio.max_streams` (manifest, default 16, at most 64) caps concurrent
streams; further streams wait virtual like voices past the voice limit, so
crossfade spam or many ambience layers cannot pile up decoder threads.
`audio.state` reports each stream at its format's figure.

The cache is keyed by normalized asset path. `Simulation::load_scene` stops
non-persistent voices and unloads every clip no voice plays and no script
pinned (`audio.keep_loaded`). `audio.unload` refuses clips still playing, and
a decoded clip that is playing is not replaced by a stream, so the memory
report stays truthful.

## Mixer buses

Built-in buses: `master`, `music`, `sfx` (default for game sounds), `voice`,
`ui`. Each bus is a kira sub-track of its parent, so volume, mute and effects
apply to everything below it. Volumes are linear (0..4) or decibels
(-60..+12, -60 = silence); fades interpolate in decibels and run on real
time.

Projects declare buses in `ember.project.ron`:

```ron
audio: (
  max_voices: 128,          // 8..256 real voices
  max_streams: 16,          // 1..64 concurrent streams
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

kira only accepts effects while a track is built, and rebuilding a bus would
cut every sound playing through it. Every bus track therefore gets five
effect *positions* (`high_pass → low_pass → compressor → delay → reverb`).
A position is an empty bypass wrapper until its effect is enabled — an idle
bus costs no effect processing at all (40 idle buses: ~1 % of a core;
`tests/stream_resources.rs` enforces a budget). Enabling an effect, from the
manifest or at runtime, hands a freshly built effect to the audio thread,
which blends it in from dry; playing sounds continue and no stale reverb
tail from an earlier use leaks out. Removing it tweens the mix to dry and
releases it 100 ms later. Parameters, ranges and defaults are listed in
[scripting-api.md](scripting-api.md#bus-effects); finite out-of-range
values are clamped, non-finite ones rejected.

## Voices

* **Real and virtual voices.** At most `max_voices` voices produce sound;
  the others are *virtual*: tracked, positioned and timed (`is_playing` is
  true, `audio.position` advances) but silent and free. A voice turns
  virtual when a more important sound needs its slot, when it is
  inaudible (beyond its maximum distance, muted or faded to silence) or
  when the stream limit is reached. Every frame the most important virtual
  voices are promoted back — resuming at their current position with a
  20 ms fade-in — into free slots, or into slots held by clearly less
  important voices.
* **Ranking.** Voices compare by priority (-1000..1000; music 900), then
  audibility (volume × distance/cone gain × bus gains), then age (older
  loses). A voice that is fading out after a stop is preferred only among
  equal priorities, and is stopped rather than virtualized — a trivial
  sound can never cut a music crossfade. At equal priority a promotion
  needs twice the audibility of the voice it replaces, so voices do not
  trade places every frame.
* **Bounded.** At most 4 × `max_voices` voices exist. A new sound past
  that replaces the weakest virtual voice of the same or lower priority (a
  burst of shots replaces the shots it already silenced), or is refused
  with an error when every voice alive outranks it (a script starting
  sounds every frame, not a busy scene).
* **One-shot pooling.** `max_instances` (per source, or per clip with
  `audio.set_max_instances` / `audio.limit_instances`) caps simultaneous
  voices of a clip; one more either recycles the oldest instance or is
  refused (`refuse_over_limit`, `audio.limit_instances(path, n, true)`;
  the refused play returns voice 0, which never plays).
* **Fades.** Fade in at start (`AudioSource.fade_in`, `audio.play_fade`),
  fade a voice's volume (`audio.fade_to`), stop with a fade
  (`audio.stop_fade`). A fading voice reports `is_playing == false`
  immediately but keeps its slot until silent. A voice that cannot be heard
  fading — paused, virtual, or on a paused bus — stops at once, and voices
  fading out when the game pauses stop at once, so nothing waits forever.
* **Entities.** Every voice an entity starts (`play_sound`, `play_clip`,
  `play_clip_looped`, `play_on_start`) is tracked per entity, follows its
  position, facing and velocity, and is stopped by `stop_sound`. When the
  entity is destroyed its loops fade out (50 ms) and its one-shots finish
  where they are.
* **Music.** `audio.play_music` / `crossfade_music` play one looping,
  persistent voice on `music`; starting a different track crossfades,
  requesting the current track keeps it playing.

## Pause

`Audio::set_game_paused` pauses every *pausable* bus (all built-ins except
`master` and `ui`; project buses unless declared otherwise). A paused kira
track stops processing its sounds, so they keep their playback position and
continue from it. The simulation pauses game audio while the time scale is 0
(`time.set_scale(0)`) or the host paused it (`Simulation::set_paused`, used
by the editor's pause). While the editor is paused it keeps calling
`Simulation::idle_audio`, so `ui` sounds play out and finish. A bus nested
under a pausable bus is paused with it. Leaving play mode in the editor
stops every voice, persistent ones included.

## 3D

Spatial voices live in their own kira spatial track (panning between the
listener's ears) whose volume Ember sets every frame to
`attenuation(distance) × cone(angle)`, with `r = (d - min)/(max - min)`:

| Model | Gain for `min < d < max` (`f` = rolloff factor) |
|-------|-----------------------------------------------|
| `LinearDb` (default) | `10^(-3·f·r)`: -60 dB·f·r |
| `Linear` | `1 - f·r` |
| `Inverse` | `min / (min + f·(d - min))` |
| `Exponential` | `(d / min)^-f` (`f = 2`: inverse square) |

Every model is 1 within `min_distance` and 0 at `max_distance` (the
amplitude models fade linearly over the last 10 % of the range). Cones
(`cone_inner_angle`, `cone_outer_angle`, `cone_outer_volume`, around the
entity's forward −Z axis) blend from full volume to the outer volume.

Doppler (`AudioSource.doppler`, `audio.set_doppler`; 0 = off) uses the ratio
`(c + v_listener) / (c - v_source)` with `c` = 343 m/s, limited to
0.25–4, as a multiplier on the voice's pitch. Velocities come from physics
when the emitter or listener rides a dynamic or velocity-driven rigid body
(its own or an ancestor's), which is exact at any frame rate. Otherwise they
are estimated from motion: displacement over the time since the position
last changed, smoothed over 100 ms, so positions updated by 60 Hz physics
steps and rendered at 144 Hz give a steady estimate; jumps faster than the
speed of sound count as teleports.

## Output device

`Audio::new()` opens the platform's default output device and hands it to
kira by name. Left to choose the default itself, kira checks for a new
default device every 500 ms by opening it again; through ALSA's PipeWire
plugin each check created a PipeWire context (modules loaded with `dlopen`,
two threads), 120 times a minute, without ever finding a change: ALSA's
`default` is one virtual device that PipeWire or PulseAudio route to the
current sink. Switching the output (headphones plugged in, a new default
sink) is still followed: on Linux by the sound server, on Windows by cpal,
which reports the change as an invalidated stream that kira answers by
reopening the default device, and on macOS by CoreAudio's default device
(kira never polled there).

## Headless operation and inspection

`Audio::silent()` (and `Audio::new()` without a device) runs kira's mock
backend: the full track graph exists but nothing is rendered in real time.
Every voice is additionally tracked *logically* — playback position advanced
by real time unless the voice or its bus is paused, fades, spatial gain,
doppler rate — so game logic and tests see the same lifetimes a player
hears. On a device the logical position follows kira's real one and a sound
ends when kira says it stopped; a voice whose position does not move for
5 s while it should play is stopped and logged. `Audio::simulated_device()`
renders the mock in real time and runs these device code paths, so CI tests
them. `Audio::state()` returns the whole model as serializable data; the
editor exposes it as the `audio.state` RPC method and `audio.set_bus`
changes a bus of the running game (see [rpc.md](rpc.md)).
`Audio::record_starts(true)` keeps a record of the last 256 sounds started
(`Audio::started_voices`: clip, bus, 3D, looping, owner, volume) that
outlives their voices; the editor turns it on in play mode so its console
reports a sound that starts and ends within one frame. It is off by
default, so games pay nothing for it.

## Limits

* At most 256 real voices, 1024 voices in total, 64 streams and 40 buses.
* A bus's delay time is fixed when the bus is created (scripts can change
  the delay's feedback and mix).
* Each stream is one OS thread polling every millisecond while its buffer
  is full (kira's design): 16 idle streams cost a few percent of a core.
* Time scales other than 0 do not change audio speed (no slow-motion pitch).
* The audio clock is not clamped after hitches (up to a minute per frame),
  so it stays in step with a device that kept playing.
