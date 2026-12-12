# Recording movies

`ember-player --write-movie <dir>` plays a game offscreen and writes every
frame to `<dir>` as `000001.png`, `000002.png`, ... It is Ember's
counterpart of Godot's Movie Maker mode. Use it for trailers, bug reports,
documentation and comparing renders.

```sh
cargo build --release -p ember-runtime --bin ember-player
target/release/ember-player --project projects/starter --write-movie /tmp/frames \
    --movie-frames 600 --movie-size 1280x720
ffmpeg -framerate 60 -i /tmp/frames/%06d.png -c:v libx264 -pix_fmt yuv420p -crf 18 starter.mp4
```

Every frame advances the game by exactly `1 / fps` seconds of game time,
however long it takes to render and encode. The footage never stutters or
drops frames, and a deterministic game gives the same frames on every run.
Rendering uses a headless GPU context, so no window, desktop session or
compositor is needed: it works over SSH and on CI machines with a GPU.
Audio is silent.

| Option | Default | Meaning |
|--------|---------|---------|
| `--write-movie <dir>` | | Folder for the frames (created if missing). Enables movie mode. |
| `--movie-fps <n>` | 60 | Frames per second of game time (1–240). |
| `--movie-frames <n>` | 600 | Frames to write at most (1–36000). Recording also ends when the game calls `game.quit()`. |
| `--movie-size <W>x<H>` | the manifest's window size | Frame size in pixels (at most 8192 each). The HUD is laid out at this size. |
| `--movie-scene <path>` | the startup scene | Start in another scene, e.g. a level or a benchmark scene. |
| `--movie-input <file.ron>` | none | Timed input events, see below. |
| `--movie-sequence <path>` | none | Play this sequence ([sequencer.md](sequencer.md)) from the first frame and stop when it ends; `--movie-frames` then only caps the length. The editor's **File → Render Sequence…** does this for the open scene. |

## Input scripts

Without input the game only plays what it does by itself (attract modes,
demos, benchmarks). To record gameplay, give the player's input as a RON
list of timed events. Each entry names the frame it happens in (0 is the
first frame, and the event applies before that frame is simulated) and
exactly one action:

```ron
[
    (frame: 0, press: "W"),             // keys stay down until released
    (frame: 90, release: "W"),
    (frame: 100, mouse_motion: (120.0, 0.0)),   // relative motion (mouse-look)
    (frame: 120, press: "mouse0"),      // mouse0..mouse4: left, right, middle, back, forward
    (frame: 121, release: "mouse0"),
    (frame: 130, mouse_position: (640.0, 360.0)),   // cursor, logical pixels
    (frame: 150, scroll: (0.0, 1.0)),
]
```

Key names are the ones scripts use (`"Space"`, `"Shift"`, `"A"`, `"Up"`).
Input actions (`input.ron`) see the keys like real presses.
