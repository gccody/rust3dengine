//! Movie mode: renders a game frame by frame at a fixed rate into numbered
//! PNG files (`ember-player --write-movie <dir>`), like Godot's Movie Maker.
//!
//! Why: trailers, bug reports, documentation and visual regression checks
//! need footage that does not depend on how fast the machine is. Recording
//! the screen drops frames and captures stutter; movie mode instead advances
//! the game by exactly `1 / fps` seconds per frame, however long rendering
//! and encoding take, so every run of a deterministic game produces the same
//! frames. It renders offscreen with a headless GPU context, so it needs no
//! window, desktop session or compositor (CI machines and SSH sessions work).
//!
//! Input comes from an optional script of timed events (a RON list, see
//! [`MovieEvent`]), so footage of gameplay can be reproduced exactly. Audio
//! is silent. Turn the frames into a video with any encoder, e.g.
//! `ffmpeg -framerate 60 -i frames/%06d.png -pix_fmt yuv420p movie.mp4`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;

use ember_core::assets::AssetSource;
use ember_core::glam::Vec2;
use ember_core::input::{Key, MouseButton};
use ember_core::project::ProjectManifest;
use ember_renderer::{GpuContext, wgpu};
use serde::Deserialize;

use crate::Simulation;
use crate::audio::Audio;
use crate::render::{SceneRenderer, game_camera};
use crate::scene_manager::DEFAULT_UPLOAD_BUDGET;

/// Frame rates movie mode accepts.
pub const FPS_RANGE: std::ops::RangeInclusive<u32> = 1..=240;
/// Largest frame width or height in pixels.
pub const MAX_SIZE: u32 = 8192;
/// Most frames one recording may write (10 minutes at 60 fps).
pub const MAX_FRAMES: u32 = 36_000;
/// Largest input script read, in bytes.
pub const MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;

/// Problems that stop a recording.
#[derive(Debug, thiserror::Error)]
pub enum MovieError {
    /// A command-line option is missing its value or has a bad one.
    #[error("{0}")]
    Usage(String),
    /// The input script could not be read or parsed.
    #[error("input script {path}: {reason}")]
    Input {
        /// The script's path.
        path: String,
        /// What is wrong with it.
        reason: String,
    },
    /// No GPU, or the renderer could not be created or failed.
    #[error("rendering: {0}")]
    Render(String),
    /// The startup scene could not be loaded.
    #[error("loading the startup scene: {0}")]
    Scene(String),
    /// A frame could not be written.
    #[error("writing {path}: {reason}")]
    Write {
        /// The file.
        path: PathBuf,
        /// The I/O or encoder error.
        reason: String,
    },
}

/// One timed input event of a movie input script.
///
/// A script is a RON list; each entry names the frame (0 = the first
/// rendered frame) and one action:
///
/// ```ron
/// [
///     (frame: 0, press: "W"),
///     (frame: 90, release: "W"),
///     (frame: 100, mouse_motion: (120.0, 0.0)),
///     (frame: 120, press: "mouse0"),
///     (frame: 121, release: "mouse0"),
///     (frame: 150, scroll: (0.0, 1.0)),
/// ]
/// ```
///
/// Keys use the names scripts use (`"Space"`, `"Shift"`, `"A"`);
/// `"mouse0"` to `"mouse4"` are the mouse buttons (left, right, middle,
/// back, forward). Pressed keys stay down until released.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MovieEvent {
    /// Frame the event happens in (before that frame is simulated).
    pub frame: u32,
    /// Key or mouse button to press.
    pub press: Option<String>,
    /// Key or mouse button to release.
    pub release: Option<String>,
    /// Relative mouse motion in pixels (mouse-look).
    pub mouse_motion: Option<(f32, f32)>,
    /// Cursor position in logical pixels from the top-left corner.
    pub mouse_position: Option<(f32, f32)>,
    /// Wheel movement (positive y scrolls up).
    pub scroll: Option<(f32, f32)>,
}

/// A key or mouse button named by an input script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Button {
    Key(Key),
    Mouse(MouseButton),
}

fn button(name: &str) -> Option<Button> {
    let lower = name.to_ascii_lowercase();
    if let Some(index) = lower.strip_prefix("mouse") {
        return index
            .parse::<i64>()
            .ok()
            .and_then(MouseButton::from_index)
            .map(Button::Mouse);
    }
    Key::from_name(name).map(Button::Key)
}

/// Parses and validates an input script (see [`MovieEvent`]); events come
/// back sorted by frame (stable, so same-frame events keep their order).
///
/// # Errors
/// A reason when the text is not a list of events, names an unknown key,
/// has an event with no or several actions, or non-finite numbers.
pub fn parse_input(text: &str) -> Result<Vec<MovieEvent>, String> {
    let mut events: Vec<MovieEvent> = ron::Options::default()
        .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
        .from_str(text)
        .map_err(|e| e.to_string())?;
    for (i, e) in events.iter().enumerate() {
        let actions = [
            e.press.is_some(),
            e.release.is_some(),
            e.mouse_motion.is_some(),
            e.mouse_position.is_some(),
            e.scroll.is_some(),
        ];
        let count = actions.iter().filter(|&&a| a).count();
        if count != 1 {
            return Err(format!(
                "event {i} (frame {}) must have exactly one action, it has {count}",
                e.frame
            ));
        }
        for name in [&e.press, &e.release].into_iter().flatten() {
            if button(name).is_none() {
                return Err(format!("event {i}: unknown key or mouse button `{name}`"));
            }
        }
        let numbers = [e.mouse_motion, e.mouse_position, e.scroll];
        if numbers
            .iter()
            .flatten()
            .any(|(x, y)| !x.is_finite() || !y.is_finite())
        {
            return Err(format!("event {i}: numbers must be finite"));
        }
    }
    events.sort_by_key(|e| e.frame);
    Ok(events)
}

/// What to record.
#[derive(Debug, Clone, PartialEq)]
pub struct MovieSettings {
    /// Folder the frames are written to (created if missing).
    pub out_dir: PathBuf,
    /// Frames per second of game time.
    pub fps: u32,
    /// Frames to write at most; recording also ends when the game quits.
    pub frames: u32,
    /// Frame width and height in pixels.
    pub size: (u32, u32),
    /// Scene to start in instead of the project's startup scene.
    pub scene: Option<String>,
    /// Timed input, sorted by frame.
    pub input: Vec<MovieEvent>,
    /// A sequence to play from the first frame (`--movie-sequence`); recording ends with
    /// it, so the frame count only caps it.
    pub sequence: Option<String>,
}

impl MovieSettings {
    /// Reads the movie options from the command line. Returns `None`
    /// without `--write-movie`.
    ///
    /// Options: `--write-movie <dir>`, `--movie-fps <n>` (default 60),
    /// `--movie-frames <n>` (default 600), `--movie-size <W>x<H>` (default:
    /// the manifest's window size), `--movie-scene <path>` and
    /// `--movie-input <file.ron>`, `--movie-sequence <path>` (play a sequence and stop
    /// when it ends; the frame count then defaults to the most allowed).
    ///
    /// # Errors
    /// [`MovieError::Usage`] for missing or out-of-range values,
    /// [`MovieError::Input`] for an unreadable input script.
    pub fn from_args(
        args: &[String],
        manifest: &ProjectManifest,
    ) -> Result<Option<Self>, MovieError> {
        let value = |flag: &str| -> Result<Option<&String>, MovieError> {
            match args.iter().position(|a| a == flag) {
                None => Ok(None),
                Some(i) => args
                    .get(i + 1)
                    .map(Some)
                    .ok_or_else(|| MovieError::Usage(format!("{flag} needs a value"))),
            }
        };
        let Some(out_dir) = value("--write-movie")? else {
            return Ok(None);
        };
        let number =
            |flag: &str, default: u32, range: std::ops::RangeInclusive<u32>| match value(flag)? {
                None => Ok(default),
                Some(v) => v
                    .parse::<u32>()
                    .ok()
                    .filter(|n| range.contains(n))
                    .ok_or_else(|| {
                        MovieError::Usage(format!(
                            "{flag} must be a whole number in {}..={}, not `{v}`",
                            range.start(),
                            range.end()
                        ))
                    }),
            };
        let fps = number("--movie-fps", 60, FPS_RANGE)?;
        let sequence = match value("--movie-sequence")? {
            None => None,
            Some(p) => Some(
                ember_core::sequence::sequence_path(p)
                    .map_err(|e| MovieError::Usage(format!("--movie-sequence: {e}")))?,
            ),
        };
        let default_frames = if sequence.is_some() { MAX_FRAMES } else { 600 };
        let frames = number("--movie-frames", default_frames, 1..=MAX_FRAMES)?;
        let size = match value("--movie-size")? {
            None => (
                manifest.window.width.clamp(1, MAX_SIZE),
                manifest.window.height.clamp(1, MAX_SIZE),
            ),
            Some(v) => parse_size(v).ok_or_else(|| {
                MovieError::Usage(format!(
                    "--movie-size must look like 1280x720 (at most {MAX_SIZE} each), not `{v}`"
                ))
            })?,
        };
        let input = match value("--movie-input")? {
            None => Vec::new(),
            Some(path) => {
                let input_error = |reason: String| MovieError::Input {
                    path: path.clone(),
                    reason,
                };
                let bytes = std::fs::read(path).map_err(|e| input_error(e.to_string()))?;
                if bytes.len() > MAX_INPUT_BYTES {
                    return Err(input_error(format!("larger than {MAX_INPUT_BYTES} bytes")));
                }
                let text = String::from_utf8(bytes).map_err(|e| input_error(e.to_string()))?;
                parse_input(&text).map_err(input_error)?
            }
        };
        Ok(Some(Self {
            out_dir: PathBuf::from(out_dir),
            fps,
            frames,
            size,
            scene: value("--movie-scene")?.cloned(),
            input,
            sequence,
        }))
    }
}

fn parse_size(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.split_once(['x', 'X'])?;
    let (w, h) = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
    let ok = |v: u32| (1..=MAX_SIZE).contains(&v);
    (ok(w) && ok(h)).then_some((w, h))
}

/// The result of a recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovieReport {
    /// Frames written.
    pub frames: u32,
    /// The game asked to quit before the frame limit.
    pub quit: bool,
}

/// The file name of frame `index` (`000001.png` is the first).
pub fn frame_file(index: u32) -> String {
    format!("{:06}.png", index + 1)
}

fn apply(sim: &mut Simulation, event: &MovieEvent) {
    let input = &mut sim.state.input;
    if let Some(b) = event.press.as_deref().and_then(button) {
        match b {
            Button::Key(k) => input.press_key(k),
            Button::Mouse(m) => input.press_mouse(m),
        }
    }
    if let Some(b) = event.release.as_deref().and_then(button) {
        match b {
            Button::Key(k) => input.release_key(k),
            Button::Mouse(m) => input.release_mouse(m),
        }
    }
    if let Some((x, y)) = event.mouse_motion {
        input.add_mouse_motion(Vec2::new(x, y));
    }
    if let Some((x, y)) = event.mouse_position {
        input.set_mouse_position(Vec2::new(x, y));
    }
    if let Some((x, y)) = event.scroll {
        input.add_scroll(Vec2::new(x, y));
    }
}

fn encode_png(path: &Path, width: u32, height: u32, pixels: &[u8]) -> Result<(), String> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let mut bytes = Vec::with_capacity(pixels.len() / 2);
    PngEncoder::new_with_quality(&mut bytes, CompressionType::Fast, FilterType::Sub)
        .write_image(pixels, width, height, image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    ember_core::fsutil::atomic_write(path, &bytes).map_err(|e| e.to_string())
}

/// Plays the game of `assets` from its startup scene (or
/// [`MovieSettings::scene`]) and writes every frame to
/// [`MovieSettings::out_dir`] as `000001.png`, `000002.png`, ...
///
/// Each frame advances the game by exactly `1 / fps` seconds. Frames are
/// encoded on worker threads while the next one renders.
///
/// # Errors
/// See [`MovieError`]; frames written before the error stay on disk.
pub fn record(
    assets: Arc<dyn AssetSource>,
    manifest: &ProjectManifest,
    settings: &MovieSettings,
) -> Result<MovieReport, MovieError> {
    record_scene(assets, manifest, settings, None, &mut |_| true)
}

/// [`record`] with the scene given in memory (`None`: the settings' scene or the startup
/// scene, read from `assets`), as the editor renders the scene being edited, unsaved
/// changes included. `progress` is told the frames written so far after each frame and
/// cancels the recording by returning `false` (the frames written stay).
///
/// # Errors
/// See [`MovieError`]; frames written before the error stay on disk.
pub fn record_scene(
    assets: Arc<dyn AssetSource>,
    manifest: &ProjectManifest,
    settings: &MovieSettings,
    scene_file: Option<&ember_core::scene::SceneFile>,
    progress: &mut dyn FnMut(u32) -> bool,
) -> Result<MovieReport, MovieError> {
    let ctx = GpuContext::new_headless().map_err(|e| MovieError::Render(e.to_string()))?;
    crate::crash::set_gpu(Some(crate::crash::GpuInfo::from_adapter(
        &ctx.adapter.get_info(),
    )));
    let mut renderer = SceneRenderer::new(&ctx, wgpu::TextureFormat::Rgba8UnormSrgb)
        .map_err(|e| MovieError::Render(e.to_string()))?;
    let scene = settings
        .scene
        .clone()
        .unwrap_or_else(|| manifest.startup_scene.clone());
    let mut sim = match scene_file {
        Some(file) => {
            let mut sim = Simulation::new(file, assets, Audio::silent(), &manifest.simulation)
                .map_err(MovieError::Scene)?;
            sim.set_scene_path(&scene);
            sim
        }
        None => Simulation::from_scene_path(&scene, assets, Audio::silent(), &manifest.simulation)
            .map_err(MovieError::Scene)?,
    };
    // Every simulated frame is rendered: emitters may simulate on the GPU.
    sim.state.particles.set_gpu(true);
    let director = match &settings.sequence {
        Some(path) => Some(attach_sequence(&mut sim, path)?),
        None => None,
    };
    std::fs::create_dir_all(&settings.out_dir).map_err(|e| MovieError::Write {
        path: settings.out_dir.clone(),
        reason: e.to_string(),
    })?;
    let (width, height) = settings.size;
    let size = Vec2::new(width as f32, height as f32);
    let dt = 1.0 / f64::from(settings.fps);

    // PNG encoding takes longer than rendering: a few workers, bounded queue.
    let workers = thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4));
    let (tx, rx) = mpsc::sync_channel::<(PathBuf, Vec<u8>)>(workers * 2);
    let rx = Arc::new(std::sync::Mutex::new(rx));
    let (err_tx, err_rx) = mpsc::channel::<MovieError>();
    let handles: Vec<_> = (0..workers)
        .map(|_| {
            let rx = Arc::clone(&rx);
            let err_tx = err_tx.clone();
            thread::spawn(move || {
                loop {
                    let job = match rx.lock() {
                        Ok(guard) => guard.recv(),
                        Err(_) => return,
                    };
                    let Ok((path, pixels)) = job else { return };
                    if let Err(reason) = encode_png(&path, width, height, &pixels) {
                        let _ = err_tx.send(MovieError::Write { path, reason });
                        return;
                    }
                }
            })
        })
        .collect();
    drop(err_tx);

    let mut next_event = 0;
    let mut written = 0;
    let mut quit = false;
    let mut failure = None;
    for index in 0..settings.frames {
        if let Ok(e) = err_rx.try_recv() {
            failure = Some(e);
            break;
        }
        while let Some(event) = settings.input.get(next_event) {
            if event.frame > index {
                break;
            }
            apply(&mut sim, event);
            next_event += 1;
        }
        sim.state.screen_size = size;
        sim.state.scale_factor = 1.0;
        sim.frame(dt);
        {
            let state = &mut sim.state;
            renderer.upload_pending(
                &ctx,
                state.assets.as_ref(),
                &mut state.asset_uploads,
                DEFAULT_UPLOAD_BUDGET,
            );
        }
        let state = &sim.state;
        // The HUD is laid out at the frame size (scale factor 1).
        let ui = sim.hud_commands();
        let pixels = renderer
            .render_to_rgba(
                &ctx,
                &state.world,
                &state.settings,
                state.assets.as_ref(),
                game_camera(&state.world),
                sim.debug_lines(),
                ui,
                width,
                height,
            )
            .map_err(|e| MovieError::Render(e.to_string()));
        let pixels = match pixels {
            Ok(p) => p,
            Err(e) => {
                failure = Some(e);
                break;
            }
        };
        for e in renderer.take_errors() {
            log::warn!("asset error: {e}");
        }
        if tx
            .send((settings.out_dir.join(frame_file(index)), pixels))
            .is_err()
        {
            break;
        }
        written += 1;
        if !progress(written) {
            break;
        }
        if sim.state.quit_requested {
            quit = true;
            break;
        }
        if let Some(id) = director
            && !crate::sequencer::status(&mut sim.state, id).is_ok_and(|(_, _, playing)| playing)
        {
            // The frame showing the sequence's end was written.
            break;
        }
    }
    drop(tx);
    for h in handles {
        let _ = h.join();
    }
    if let Some(e) = failure.or_else(|| err_rx.try_recv().ok()) {
        return Err(e);
    }
    Ok(MovieReport {
        frames: written,
        quit,
    })
}

/// Makes `sim` play sequence `path` from its first frame: an existing Sequence Player of
/// that sequence, else a new "Movie Sequence" entity. Returns the player.
fn attach_sequence(sim: &mut Simulation, path: &str) -> Result<ember_core::EntityId, MovieError> {
    let state = &mut sim.state;
    // Read it now so a missing or broken sequence fails before any frame is written.
    let text = state
        .assets
        .read_string(path)
        .map_err(|e| MovieError::Scene(format!("{path}: {e}")))?;
    ember_core::sequence::parse_sequence(&text)
        .map_err(|e| MovieError::Scene(format!("{path}: {e}")))?;
    let existing = state
        .world
        .ecs()
        .query::<(&ember_core::world::Uid, &ember_core::SequencePlayer)>()
        .iter()
        .filter(|(_, p)| p.sequence == path)
        .map(|(u, _)| u.0)
        .min();
    let id = existing.unwrap_or_else(|| state.world.spawn_named("Movie Sequence"));
    let mut player = state
        .world
        .get::<ember_core::SequencePlayer>(id)
        .map(|p| (*p).clone())
        .unwrap_or_default();
    player.sequence = path.to_string();
    player.play_on_start = true;
    player.looping = false;
    state
        .world
        .insert(id, player)
        .map_err(|e| MovieError::Scene(e.to_string()))?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        std::iter::once("ember-player")
            .chain(list.iter().copied())
            .map(String::from)
            .collect()
    }

    fn manifest() -> ProjectManifest {
        ProjectManifest::from_ron("(name: \"T\", startup_scene: \"scenes/main.scene.ron\")")
            .unwrap()
    }

    #[test]
    fn options_have_defaults_and_bounds() {
        let m = manifest();
        assert_eq!(MovieSettings::from_args(&args(&[]), &m).unwrap(), None);
        let s = MovieSettings::from_args(&args(&["--write-movie", "out"]), &m)
            .unwrap()
            .unwrap();
        assert_eq!(s.out_dir, PathBuf::from("out"));
        assert_eq!((s.fps, s.frames), (60, 600));
        assert_eq!(s.size, (m.window.width, m.window.height));
        assert_eq!(s.sequence, None);
        // A sequence ends the recording itself: the frame count only caps it.
        let s = MovieSettings::from_args(
            &args(&[
                "--write-movie",
                "o",
                "--movie-sequence",
                "cine/intro.sequence",
            ]),
            &m,
        )
        .unwrap()
        .unwrap();
        assert_eq!(s.sequence.as_deref(), Some("cine/intro.sequence"));
        assert_eq!(s.frames, MAX_FRAMES);
        for bad in ["../x.sequence", "cine/intro.ron"] {
            let e = MovieSettings::from_args(
                &args(&["--write-movie", "o", "--movie-sequence", bad]),
                &m,
            );
            assert!(matches!(e, Err(MovieError::Usage(_))), "{bad}: {e:?}");
        }
        let s = MovieSettings::from_args(
            &args(&[
                "--write-movie",
                "o",
                "--movie-fps",
                "30",
                "--movie-frames",
                "90",
                "--movie-size",
                "640x360",
                "--movie-scene",
                "scenes/b.scene.ron",
            ]),
            &m,
        )
        .unwrap()
        .unwrap();
        assert_eq!((s.fps, s.frames, s.size), (30, 90, (640, 360)));
        assert_eq!(s.scene.as_deref(), Some("scenes/b.scene.ron"));
        for bad in [
            &["--write-movie"][..],
            &["--write-movie", "o", "--movie-fps", "0"],
            &["--write-movie", "o", "--movie-fps", "x"],
            &["--write-movie", "o", "--movie-frames", "36001"],
            &["--write-movie", "o", "--movie-size", "640"],
            &["--write-movie", "o", "--movie-size", "0x10"],
            &["--write-movie", "o", "--movie-size", "9000x10"],
            &["--write-movie", "o", "--movie-input", "/no/such/file.ron"],
        ] {
            assert!(
                MovieSettings::from_args(&args(bad), &m).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn input_scripts_are_validated_and_sorted() {
        let events = parse_input(
            r#"[
                (frame: 30, release: "W"),
                (frame: 0, press: "w"),
                (frame: 5, mouse_motion: (10.0, -2.5)),
                (frame: 6, press: "mouse1"),
                (frame: 7, scroll: (0.0, 1.0)),
                (frame: 8, mouse_position: (100.0, 50.0)),
            ]"#,
        )
        .unwrap();
        let frames: Vec<u32> = events.iter().map(|e| e.frame).collect();
        assert_eq!(frames, [0, 5, 6, 7, 8, 30]);
        assert_eq!(button("w"), Some(Button::Key(Key::W)));
        assert_eq!(button("Mouse1"), Some(Button::Mouse(MouseButton::Right)));
        for bad in [
            "not ron",
            "[(frame: 0)]",
            r#"[(frame: 0, press: "W", release: "W")]"#,
            r#"[(frame: 0, press: "NoSuchKey")]"#,
            r#"[(frame: 0, press: "mouse9")]"#,
            r#"[(frame: 0, typo: "W")]"#,
            "[(frame: 0, mouse_motion: (inf, 0.0))]",
        ] {
            assert!(parse_input(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn frame_files_sort_in_order() {
        assert_eq!(frame_file(0), "000001.png");
        assert_eq!(frame_file(35_999), "036000.png");
    }
}
