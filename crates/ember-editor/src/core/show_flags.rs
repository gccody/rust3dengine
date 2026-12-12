//! What the editor's scene view renders: the game's look by default, with switches to take
//! parts of it out while working (Unreal's show flags).
//!
//! The edit view rendered with a neutral editor camera, so a game camera's exposure
//! compensation and its own grading never showed until Play: an artist grading a shot saw
//! a different picture in the editor than in the game. The edit view now takes the primary
//! game camera's exposure and grading (WYSIWYG), and its depth of field on request. The
//! other way round, lighting work needs to see one contribution at a time: the switches
//! turn off fog, post-processing (grading, bloom, lens effects), ambient occlusion,
//! screen-space reflections, screen-space GI or the baked GI of irradiance volumes in the
//! edit view only. Nothing here changes the scene; the switches live in the project's
//! `.ember/viewport.ron` with the other view state, and the scene view labels any view
//! that differs from the game's.

use std::borrow::Cow;

use ember_runtime::core::lookdev::ColorGradingSettings;
use ember_runtime::core::scene::SceneSettings;
use ember_runtime::core::{Camera, World};
use ember_runtime::renderer::CameraDesc;
use serde::{Deserialize, Serialize};

use super::EditorCore;

/// The scene view's render switches (all edit-view only).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShowFlags {
    /// The edit view uses the primary game camera's exposure compensation and, when it
    /// overrides the grading, its grading: what the game will show.
    pub game_camera_post: bool,
    /// The edit view blurs like the primary game camera's depth of field (off by default:
    /// the editor camera rarely stands where the game camera focuses).
    pub depth_of_field: bool,
    /// Colour grading, LUT, bloom, vignette, grain, chromatic aberration and lens dirt
    /// (scene, post-process volumes and cameras). Exposure and tone mapping stay.
    pub post_processing: bool,
    /// Distance, height and volumetric fog.
    pub fog: bool,
    /// Screen-space ambient occlusion.
    pub ambient_occlusion: bool,
    /// Screen-space reflections.
    pub reflections: bool,
    /// Screen-space global illumination.
    pub screen_space_gi: bool,
    /// The baked (and dynamic) light of irradiance volumes.
    pub baked_gi: bool,
}

impl Default for ShowFlags {
    fn default() -> Self {
        Self {
            game_camera_post: true,
            depth_of_field: false,
            post_processing: true,
            fog: true,
            ambient_occlusion: true,
            reflections: true,
            screen_space_gi: true,
            baked_gi: true,
        }
    }
}

/// One switch: its name (RPC and session), its menu label and a tooltip.
#[derive(Clone, Copy, Debug)]
pub struct ShowFlag {
    /// Field name (`viewport.show_flags`).
    pub name: &'static str,
    /// Menu label.
    pub label: &'static str,
    /// Menu tooltip.
    pub tip: &'static str,
    get: fn(&ShowFlags) -> bool,
    set: fn(&mut ShowFlags, bool),
}

impl ShowFlag {
    /// The switch's state in `flags`.
    pub fn get(&self, flags: &ShowFlags) -> bool {
        (self.get)(flags)
    }

    /// Sets the switch in `flags`.
    pub fn set(&self, flags: &mut ShowFlags, on: bool) {
        (self.set)(flags, on);
    }
}

/// Every switch, in menu order.
pub const SHOW_FLAGS: [ShowFlag; 8] = [
    ShowFlag {
        name: "game_camera_post",
        label: "Game camera exposure and grading",
        tip: "Show the scene with the primary game camera's exposure compensation and, when it overrides the grading, its grading: what the game will look like",
        get: |f| f.game_camera_post,
        set: |f, v| f.game_camera_post = v,
    },
    ShowFlag {
        name: "depth_of_field",
        label: "Game camera depth of field",
        tip: "Blur the view like the primary game camera's depth of field (focus distance and aperture as the camera sets them)",
        get: |f| f.depth_of_field,
        set: |f, v| f.depth_of_field = v,
    },
    ShowFlag {
        name: "post_processing",
        label: "Post-processing",
        tip: "Colour grading, LUT, bloom, vignette, grain, chromatic aberration and lens dirt (of the scene, post-process volumes and cameras). Exposure and tone mapping stay",
        get: |f| f.post_processing,
        set: |f, v| f.post_processing = v,
    },
    ShowFlag {
        name: "fog",
        label: "Fog",
        tip: "Distance, height and volumetric fog",
        get: |f| f.fog,
        set: |f, v| f.fog = v,
    },
    ShowFlag {
        name: "ambient_occlusion",
        label: "Ambient occlusion",
        tip: "Screen-space ambient occlusion",
        get: |f| f.ambient_occlusion,
        set: |f, v| f.ambient_occlusion = v,
    },
    ShowFlag {
        name: "reflections",
        label: "Screen-space reflections",
        tip: "Screen-space reflections (reflection probes and the sky still reflect)",
        get: |f| f.reflections,
        set: |f, v| f.reflections = v,
    },
    ShowFlag {
        name: "screen_space_gi",
        label: "Screen-space GI",
        tip: "Screen-space global illumination. Turn it off to see the baked GI on its own",
        get: |f| f.screen_space_gi,
        set: |f, v| f.screen_space_gi = v,
    },
    ShowFlag {
        name: "baked_gi",
        label: "Baked GI (irradiance volumes)",
        tip: "The light of irradiance volumes. Turn it off to compare the scene before and after a bake",
        get: |f| f.baked_gi,
        set: |f, v| f.baked_gi = v,
    },
];

impl ShowFlags {
    /// The labels of the switches that differ from the game's view, for the scene view's
    /// indicator ("Fog off", "Depth of field on"); empty when the view shows the game's
    /// look.
    pub fn differences(&self) -> Vec<String> {
        let game = ShowFlags::default();
        SHOW_FLAGS
            .iter()
            .filter(|f| f.get(self) != f.get(&game))
            .map(|f| {
                let short = match f.name {
                    "game_camera_post" => "Game camera look",
                    "depth_of_field" => "Depth of field",
                    "baked_gi" => "Baked GI",
                    _ => f.label,
                };
                format!("{short} {}", if f.get(self) { "on" } else { "off" })
            })
            .collect()
    }

    /// `settings` with the switched-off features off (borrowed when nothing is off).
    pub fn apply_settings<'a>(&self, settings: &'a SceneSettings) -> Cow<'a, SceneSettings> {
        if self.post_processing
            && self.fog
            && self.ambient_occlusion
            && self.reflections
            && self.screen_space_gi
        {
            return Cow::Borrowed(settings);
        }
        let mut s = settings.clone();
        let env = &mut s.environment;
        if !self.post_processing {
            env.grading = neutral_grading(&env.grading);
            env.color_lut = None;
            env.bloom.enabled = false;
            env.bloom_lens_dirt = None;
        }
        if !self.fog {
            env.fog.enabled = false;
            env.volumetric_fog.enabled = false;
        }
        if !self.ambient_occlusion {
            env.ssao.enabled = false;
        }
        if !self.reflections {
            env.ssr.enabled = false;
        }
        if !self.screen_space_gi {
            env.ssgi.enabled = false;
        }
        Cow::Owned(s)
    }

    /// The editor camera `camera` as the switches show it in `world`: with the primary
    /// game camera's exposure, grading and depth of field when they are on, and with a
    /// neutral grading (no post-process volumes either) when post-processing is off.
    pub fn apply_camera(
        &self,
        camera: CameraDesc,
        world: &World,
        settings: &SceneSettings,
    ) -> CameraDesc {
        let mut camera = camera;
        let game = ember_runtime::simulation::active_camera(world)
            .and_then(|id| world.get::<Camera>(id).map(|c| *c));
        if let Some(game) = game {
            if self.game_camera_post {
                camera.exposure_compensation = game.exposure_compensation;
                if game.override_grading {
                    camera.grading = Some(ember_runtime::render::grading(&game.grading));
                }
            }
            if self.depth_of_field {
                camera.depth_of_field =
                    ember_runtime::render_effects::depth_of_field(&game.depth_of_field);
            }
        }
        if !self.post_processing {
            // An explicit neutral grading also keeps post-process volumes out.
            let base = match &camera.grading {
                Some(g) => g.exposure_compensation,
                None => settings.environment.grading.exposure_compensation,
            };
            let neutral = ColorGradingSettings {
                exposure_compensation: base,
                ..ColorGradingSettings::default()
            };
            camera.grading = Some(ember_runtime::render::grading(&neutral));
        }
        camera
    }
}

/// `g` without its look: default grading with the same exposure compensation.
fn neutral_grading(g: &ColorGradingSettings) -> ColorGradingSettings {
    ColorGradingSettings {
        exposure_compensation: g.exposure_compensation,
        ..ColorGradingSettings::default()
    }
}

impl EditorCore {
    /// The scene view's render switches.
    pub fn show_flags(&self) -> ShowFlags {
        self.viewport.show
    }

    /// Changes the scene view's render switches (saved with the project's view state).
    pub fn set_show_flags(&mut self, flags: ShowFlags) {
        if self.viewport.show != flags {
            self.viewport.show = flags;
            self.persist_viewport_state();
        }
    }

    /// The editor camera and scene settings the edit view renders `world` (with
    /// `settings`) with: the editor camera and the scene as [`Self::show_flags`] show them.
    pub fn edit_view<'a>(
        &self,
        world: &World,
        settings: &'a SceneSettings,
    ) -> (CameraDesc, Cow<'a, SceneSettings>) {
        let flags = self.viewport.show;
        let camera = flags.apply_camera(self.editor_camera.desc(), world, settings);
        (camera, flags.apply_settings(settings))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::Transform;
    use ember_runtime::core::render_features::DepthOfField;

    fn scene_with_camera(cam: Camera) -> World {
        let mut w = World::new();
        let id = w.spawn_named("Main Camera");
        w.insert(id, Transform::default()).unwrap();
        w.insert(
            id,
            Camera {
                primary: true,
                ..cam
            },
        )
        .unwrap();
        w.update_global_transforms();
        w
    }

    #[test]
    fn the_edit_view_shows_the_game_cameras_look() {
        let graded = ColorGradingSettings {
            saturation: 0.2,
            ..ColorGradingSettings::default()
        };
        let world = scene_with_camera(Camera {
            exposure_compensation: -1.5,
            override_grading: true,
            grading: graded,
            depth_of_field: DepthOfField {
                enabled: true,
                ..DepthOfField::default()
            },
            ..Camera::default()
        });
        let settings = SceneSettings::default();
        let editor = crate::camera::EditorCamera::default().desc();
        let flags = ShowFlags::default();
        let cam = flags.apply_camera(editor, &world, &settings);
        assert_eq!(cam.exposure_compensation, -1.5);
        assert_eq!(cam.grading.map(|g| g.saturation), Some(0.2));
        assert!(cam.depth_of_field.is_none(), "depth of field is opt-in");
        let with_dof = ShowFlags {
            depth_of_field: true,
            ..flags
        };
        assert!(
            with_dof
                .apply_camera(editor, &world, &settings)
                .depth_of_field
                .is_some()
        );
        // Off: the neutral editor camera, as before.
        let off = ShowFlags {
            game_camera_post: false,
            ..flags
        };
        let cam = off.apply_camera(editor, &world, &settings);
        assert_eq!(cam.exposure_compensation, 0.0);
        assert!(cam.grading.is_none());
        // A scene without a camera keeps the editor camera.
        let cam = flags.apply_camera(editor, &World::new(), &settings);
        assert_eq!(cam.exposure_compensation, 0.0);
    }

    #[test]
    fn switches_take_features_out_of_the_edit_view_only() {
        let mut settings = SceneSettings::default();
        let env = &mut settings.environment;
        env.fog.enabled = true;
        env.volumetric_fog.enabled = true;
        env.ssgi.enabled = true;
        env.ssr.enabled = true;
        env.grading.saturation = 0.5;
        env.grading.vignette_intensity = 0.4;
        env.grading.exposure_compensation = 0.75;
        env.bloom.enabled = true;
        let flags = ShowFlags::default();
        assert!(matches!(flags.apply_settings(&settings), Cow::Borrowed(_)));
        assert!(flags.differences().is_empty());
        let mut off = flags;
        for f in &SHOW_FLAGS[2..7] {
            f.set(&mut off, false);
        }
        let s = off.apply_settings(&settings);
        let e = &s.environment;
        assert!(!e.fog.enabled && !e.volumetric_fog.enabled);
        assert!(!e.ssgi.enabled && !e.ssr.enabled && !e.ssao.enabled);
        assert!(!e.bloom.enabled);
        assert_eq!(e.grading.saturation, 1.0);
        assert_eq!(e.grading.vignette_intensity, 0.0);
        assert_eq!(e.grading.exposure_compensation, 0.75, "exposure stays");
        // The scene itself is untouched.
        assert!(settings.environment.fog.enabled);
        // Post-processing off also keeps volumes and camera gradings out.
        let cam = off.apply_camera(
            crate::camera::EditorCamera::default().desc(),
            &World::new(),
            &settings,
        );
        let g = cam.grading.unwrap();
        assert_eq!((g.saturation, g.exposure_compensation), (1.0, 0.75));
        assert_eq!(off.differences().len(), 5);
        assert!(off.differences().contains(&"Fog off".to_string()));
    }

    #[test]
    fn switches_round_trip_by_name_and_through_the_view_state() {
        let mut flags = ShowFlags::default();
        for f in SHOW_FLAGS {
            let was = f.get(&flags);
            f.set(&mut flags, !was);
            assert_eq!(f.get(&flags), !was, "{}", f.name);
        }
        let dir = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_show_flags(flags);
        let again = EditorCore::open(dir.path(), true).unwrap();
        assert_eq!(
            again.show_flags(),
            flags,
            "saved with the project's view state"
        );
    }
}
