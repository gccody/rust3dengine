//! GPU test of the clearcoat, sheen and specular layers of materials (`MaterialLayers`,
//! glTF's `KHR_materials_clearcoat`, `_sheen`, `_specular` and `_ior`): each layer changes
//! the lit floor the way it should, under the sun, an area light and the sky. One test, so
//! the renders never share the GPU with each other; it skips without a GPU adapter.

mod common;

use common::{Image, draw, gray, ground, plain_settings, project, render, setup};
use ember_renderer::glam::{Mat4, Vec3};
use ember_renderer::{
    AreaLightDesc, AreaLightShape, CameraDesc, DirectionalLightDesc, FrameDesc, GpuContext,
    MaterialLayers, MaterialParams, MeshHandle, RenderSettings, Renderer, Tonemapper,
};

/// No sky light, no tonemapping curve: brightness follows the shading directly.
fn dark_settings() -> RenderSettings {
    let mut s = plain_settings();
    s.show_skybox = false;
    s.clear_color = Vec3::ZERO;
    s.ibl_intensity = 0.0;
    s.tonemapper = Tonemapper::None;
    s.fxaa = false;
    s
}

fn layered(roughness: f32, layers: MaterialLayers) -> MaterialParams {
    MaterialParams {
        layers,
        ..gray(0.5, roughness)
    }
}

struct Scene<'a> {
    ctx: &'a GpuContext,
    renderer: &'a mut Renderer,
    floor: MeshHandle,
}

impl Scene<'_> {
    /// The floor in `material`, seen from `camera` under `sun` (direction the light
    /// travels) and `area` lights.
    fn shot(
        &mut self,
        material: MaterialParams,
        camera: CameraDesc,
        settings: &RenderSettings,
        sun: Option<Vec3>,
        area: &[AreaLightDesc],
    ) -> Image {
        let draws = [draw(self.floor, material, Mat4::IDENTITY, false)];
        let frame = FrameDesc {
            draws: &draws,
            sun: sun.map(|direction| DirectionalLightDesc {
                direction,
                intensity: 1.0,
                cast_shadows: false,
                ..DirectionalLightDesc::default()
            }),
            area_lights: area,
            ..FrameDesc::new(camera, settings)
        };
        render(self.renderer, self.ctx, &frame, 96, 96)
    }
}

#[test]
fn material_layers_shade_as_their_extensions_describe() {
    let Some((ctx, mut renderer)) = setup() else {
        return;
    };
    let floor = ground(&mut renderer, &ctx, 30.0);
    let mut scene = Scene {
        ctx: &ctx,
        renderer: &mut renderer,
        floor,
    };
    let dark = dark_settings();
    let plain = MaterialLayers::default();
    let coat = MaterialLayers {
        clearcoat: 1.0,
        clearcoat_roughness: 0.1,
        ..plain
    };
    let no_specular = MaterialLayers {
        specular: 0.0,
        ..plain
    };
    let water = MaterialLayers { ior: 1.33, ..plain };
    let diamond = MaterialLayers { ior: 2.4, ..plain };

    // Straight down at the floor, lit straight down: the highlight is in the middle.
    let top = CameraDesc::look_at(Vec3::new(0.0, 9.0, 0.01), Vec3::ZERO, 0.9, 0.1, 50.0);
    let (cx, cy) = project(&top, 96, 96, Vec3::ZERO);
    let centre = |scene: &mut Scene<'_>, m: MaterialParams, area: &[AreaLightDesc]| {
        let sun = area.is_empty().then_some(Vec3::NEG_Y);
        let img = scene.shot(m, top, &dark, sun, area);
        img.mean_luma(cx, cy, 2)
    };
    let base = centre(&mut scene, layered(0.6, plain), &[]);
    let coated = centre(&mut scene, layered(0.6, coat), &[]);
    let bare = centre(&mut scene, layered(0.5, no_specular), &[]);
    let shiny = centre(&mut scene, layered(0.5, plain), &[]);
    let low_ior = centre(&mut scene, layered(0.5, water), &[]);
    let high_ior = centre(&mut scene, layered(0.5, diamond), &[]);
    assert!(
        coated > base + 40.0,
        "a glossy coat adds a sharp highlight: {coated} vs {base}"
    );
    assert!(
        bare + 10.0 < shiny,
        "specular 0 removes the reflection: {bare} vs {shiny}"
    );
    assert!(
        low_ior < shiny && shiny < high_ior,
        "the IOR sets the reflectance: {low_ior} < {shiny} < {high_ior}"
    );

    // The same under a rectangle light hanging above the floor, shining down.
    let panel = [AreaLightDesc {
        position: Vec3::new(0.0, 3.0, 0.0),
        right: Vec3::X,
        up: Vec3::Z,
        width: 1.0,
        height: 1.0,
        shape: AreaLightShape::Rectangle,
        color: Vec3::ONE,
        intensity: 6.0,
        two_sided: false,
        range: 20.0,
        cast_shadows: false,
    }];
    let base = centre(&mut scene, layered(0.6, plain), &panel);
    let coated = centre(&mut scene, layered(0.6, coat), &panel);
    let bare = centre(&mut scene, layered(0.5, no_specular), &panel);
    let shiny = centre(&mut scene, layered(0.5, plain), &panel);
    assert!(
        coated > base + 20.0,
        "area lights reflect in the coat: {coated} vs {base}"
    );
    assert!(
        bare < shiny,
        "area lights: specular 0 removes the reflection: {bare} vs {shiny}"
    );

    // Sheen glows where light grazes the surface towards a grazing viewer.
    let low = CameraDesc::look_at(Vec3::new(0.0, 0.8, 8.0), Vec3::ZERO, 0.6, 0.1, 50.0);
    let (gx, gy) = project(&low, 96, 96, Vec3::ZERO);
    let grazing = Some(Vec3::new(0.0, -0.15, -1.0));
    let velvet = MaterialLayers {
        sheen_color: Vec3::ONE,
        sheen_roughness: 0.5,
        ..plain
    };
    let cloth = scene.shot(layered(1.0, plain), low, &dark, grazing, &[]);
    let fuzzy = scene.shot(layered(1.0, velvet), low, &dark, grazing, &[]);
    fuzzy.save("material_sheen");
    let (a, b) = (cloth.mean_luma(gx, gy, 2), fuzzy.mean_luma(gx, gy, 2));
    assert!(b > a + 10.0, "sheen brightens grazing light: {b} vs {a}");

    // Under the sky the coat reflects the surroundings sharply; nothing turns non-finite
    // (a NaN would read as black after tonemapping).
    let mut sky = plain_settings();
    sky.fxaa = false;
    let all = MaterialLayers {
        clearcoat: 1.0,
        clearcoat_roughness: 0.0,
        sheen_color: Vec3::new(0.3, 0.2, 0.9),
        sheen_roughness: 0.0,
        specular: 0.5,
        specular_color: Vec3::new(2.0, 1.0, 1.0),
        ior: 1.7,
    };
    let lit = scene.shot(layered(0.8, all), low, &sky, Some(Vec3::NEG_Y), &[]);
    lit.save("material_layers_sky");
    assert!(lit.mean_luma(gx, gy, 2) > 20.0, "the coated floor is lit");
    let rough = scene.shot(layered(0.8, plain), low, &sky, Some(Vec3::NEG_Y), &[]);
    assert!(
        lit.mean_luma(gx, gy, 2) > rough.mean_luma(gx, gy, 2),
        "the coat reflects the sky at a grazing view"
    );
}
