# Sound & Effects

This chapter adds sound and particle effects to a game: importing a sound,
playing it from a script, 3D sound, music, and ready-made effects such as
fire and sparkles. It continues the [Getting started](getting-started.md)
tutorial, but works in any project. The full reference is in
[scripting-api.md](scripting-api.md#audio) (scripts) and
[audio.md](audio.md) (how the audio system works).

## 1. Import a sound

Ember plays `.wav`, `.ogg`, `.mp3` and `.flac` files.

1. Drag the file from your file manager into the editor window, or use
   **File → Import…** (**Ctrl+Shift+I**). It is copied into the project; put
   sounds in a `sounds` folder to keep **Assets** tidy.
2. Right-click the sound in **Assets** → **Play preview** to hear it (the
   same entry stops it).

If you hear nothing, check your speakers first: the preview plays at full
volume on your computer's default output.

## 2. Play a sound from a script

`audio.play` plays a sound once, everywhere at the same volume (good for
pick-ups, menu clicks and the like). Make the coins of the tutorial chime:
open `coin.spk` and add one line where the coin is collected:

```spark
fn on_collision(other: entity) {
    if other.has_tag("player") {
        print("picked up " + self.name)
        audio.play("sounds/coin.wav")
        world.destroy(self)
    }
}
```

Press **Play** and collect a coin. Each time the game starts a sound, the
**Console** notes it — `Playing sounds/coin.wav`, even for a click that is
over before the next frame. Those lines are hidden until you turn on the
speaker toggle in the console's toolbar (its number counts them), so a busy
game does not bury everything else. With it on you can tell a sound that did not start (no line: the script line did not run, or the path is
wrong, which is a red error line instead) from one you cannot hear (a line,
but silence: speakers, volume, or a 3D sound too far away).

Sound paths are project paths, exactly as **Assets** shows them. Copy one
with right-click → **Copy path**.

## 3. Sounds that belong to an object

Some sounds come from a place: a humming generator, a crackling fire, a
waterfall. Drag the sound from **Assets** onto the object, in the hierarchy
or in the Scene view: the object gets an **Audio Source** with that clip.
(Dropped onto empty ground, a new object named after the sound is made.)

In the inspector's **Audio Source** section:

* **Loop** plays it over and over, **Play on start** starts it with the game.
* **Spatial (3D)** makes it come from the object: it gets quieter with
  distance and moves from ear to ear as the camera turns. **Max distance**
  is where it fades out completely (default 50 m).
* **Volume** and **Pitch** change how it sounds; **Bus** routes it through
  the mixer (`sfx`, `music`, `voice`, `ui`).

While the game runs, the section shows what the object is playing and how
far into the clip it is (*Playing sounds/hum.wav (3D, looping, 2.4 s)*), or
*Not playing*.

A script plays an object's own Audio Source with `self.play_sound()`, and a
3D one-shot anywhere with `audio.play_at`:

```spark
fn on_collision(other: entity) {
    // A thud where the crate lands.
    audio.play_at("sounds/thud.wav", self.world_position)
}
```

## 4. Music

Music streams from disk, loops, and keeps playing when another scene is
loaded. Start it from any script that runs at the start of the game, for
example the tutorial's `game.spk`:

```spark
fn on_start() {
    audio.play_music("sounds/theme.ogg")
}
```

`audio.crossfade_music(path, 2.0)` changes tracks smoothly and
`audio.stop_music(1.0)` fades it out. Music plays on the `music` bus: a
settings menu can turn it down with `audio.set_bus_volume("music", 0.5)`
without touching the sound effects.

## 5. Particle effects

**Create → Effects** has ready-made effects that look right on a default
scene and play in the Scene view as soon as you make them:

| Effect | What it is |
|--------|------------|
| **Sparkles** | A steady glitter of warm sparks: magic, a collectible, a portal. |
| **Sparkle Burst** | A short burst of sparks that falls: a pick-up, a hit, a win. |
| **Fire** | Flames rising from a point: a torch, a campfire, lava. |
| **Smoke** | Slow grey puffs that grow as they rise: a chimney, a fire's smoke. |
| **Dust** | A puff of dust along the ground every couple of seconds. |

Each is an object with a **Particle Emitter**. Drag it onto another object
in the hierarchy to make it a child that moves with it — a **Fire** on the
tutorial's `Lava`, say. Change it in the inspector: **Rate** (particles per
second), **Lifetime**, **Speed**, **Size**, the colours, gravity and more;
the Scene view shows every change at once. **Add Component → Particle
Emitter** on any object starts from the *Sparkles* look.

Scripts control an emitter on their own object:

```spark
fn on_message(damage: float) {
    // Sparks fly when the player is hit.
    self.burst_particles(25)
}
```

`self.play_particles()` and `self.stop_particles()` start and stop it (an
emitter without **Play on start** waits for `play_particles()`), and
`self.particle_rate` changes how many it emits — a jet that grows with the
throttle. See [scripting-api.md](scripting-api.md#particles) for the rest.

## Troubleshooting

| What happens | Why, and what to do |
|--------------|---------------------|
| No *Playing …* line in the console | The script line never ran (add a `print` next to it), or the game stopped at an error (red line above). |
| A red error about the file | The path is wrong: copy it from **Assets** (right-click → **Copy path**). |
| *Playing … (not heard: no audio output device)* | The game found no sound device (no speakers or headphones connected, or the system's sound is not running) and plays silently; the line still tells you the sound would have played. Plug something in and restart the editor. |
| *Playing … (not heard: … volume is 0 / bus is muted)* | A script or the settings turned the volume down: check `audio.set_master_volume`, `audio.set_bus_volume`, `audio.set_bus_muted` and the volume the sound was played with. |
| *Playing …*, but silence | Speakers or system volume; the Audio Source's **Volume**; a 3D sound beyond its **Max distance** from the camera. |
| A 3D sound is too quiet | It is quieter with distance from the camera (the listener); raise **Max distance** or put an **Audio Listener** on the player. |
| Particles do not show | The emitter is not playing (**Play on start** off), or it is tiny or far away: try a preset from **Create → Effects** next to it to compare. |
