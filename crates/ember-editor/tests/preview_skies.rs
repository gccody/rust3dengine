//! Asset previews filter their skies on the previews' worker thread, keep the results and
//! light materials and models like the open scene.
//!
//! One test in a binary of its own: it uses the GPU from a second thread, and some drivers
//! deadlock when such a thread exits while another test destroys its device.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use ember_editor::asset_preview::{
    self, PREVIEW_SKY_WIDTH, PreviewEnvironment, PreviewJob, PreviewKind, PreviewSkies,
};
use ember_editor::core::EditorCore;
use ember_editor::gui::previews::Previews;
use ember_runtime::core::DirectionalLight;
use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{GpuContext, wgpu};

/// A uniform sky of `rgb` radiance, `w`×`w/2` pixels, as Radiance `.hdr` bytes.
fn uniform_sky(w: usize, rgb: [f32; 3]) -> Vec<u8> {
    let pixels = vec![image::Rgb(rgb); w * w / 2];
    let mut out = Vec::new();
    image::codecs::hdr::HdrEncoder::new(&mut out)
        .encode(&pixels, w, w / 2)
        .unwrap();
    out
}

fn centre(pixels: &[u8], size: u32) -> [u8; 4] {
    let i = ((size / 2 * size + size / 2) * 4) as usize;
    pixels[i..i + 4].try_into().unwrap()
}

#[test]
fn skies_are_filtered_on_the_worker_cached_and_light_previews() {
    let Ok(gpu) = GpuContext::new_headless() else {
        log::warn!("no GPU adapter: skipping the preview sky test");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("red.hdr"),
        uniform_sky(2048, [3.0, 0.1, 0.1]),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("blue.hdr"),
        uniform_sky(64, [0.1, 0.1, 3.0]),
    )
    .unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    core.create_material(
        "white.material.ron",
        Some(serde_json::json!({"base_color": [1.0, 1.0, 1.0, 1.0], "roughness": 0.9})),
        false,
    )
    .unwrap();
    // The scene is lit by the red sky only.
    core.settings.environment.hdri = Some("red.hdr".into());
    for id in core.world.entities() {
        if core.world.get::<DirectionalLight>(id).is_some() {
            core.world.despawn(id).unwrap();
        }
    }

    // Previews are lit by a neutral studio by default; this part checks the
    // "like the open scene" choice.
    core.set_preview_environment(PreviewEnvironment::Scene)
        .unwrap();

    // A worker thread filters (and keeps) the skies; this thread only draws.
    let red_sky = PreviewJob::for_asset(&core, "red.hdr", 32).unwrap();
    let red_big = PreviewJob::for_asset(&core, "red.hdr", 64).unwrap();
    let blue_sky = PreviewJob::for_asset(&core, "blue.hdr", 32).unwrap();
    let material = PreviewJob::for_asset(&core, "white.material.ron", 32).unwrap();
    assert_eq!(material.sky().unwrap().0, "red.hdr", "lit like the scene");
    let assets = core.assets.clone();
    let worker_gpu = gpu.clone();
    let jobs = [red_sky, red_big, blue_sky, material];
    let (prepared, filtered) = std::thread::spawn(move || {
        let mut skies = PreviewSkies::new(worker_gpu);
        let prepared: Vec<_> = jobs
            .iter()
            .map(|job| {
                let p = asset_preview::prepare_with_skies(assets.as_ref(), job, &mut skies);
                (job.clone(), p.unwrap())
            })
            .collect();
        (prepared, skies.filtered())
    })
    .join()
    .unwrap();
    // The red sky twice (its own preview at two sizes: once; lighting the sunless scene
    // without the sun clamp: once more), the blue one once.
    assert_eq!(
        filtered, 3,
        "each sky is filtered once per use, whatever the size"
    );
    for (job, p) in &prepared {
        assert!(p.environment.is_some(), "{} comes with its sky", job.path);
        if job.kind == PreviewKind::Hdri {
            assert!(p.decoded.is_empty(), "nothing left to decode or filter");
        }
    }
    let gpu_bytes = prepared[0].1.environment.as_ref().unwrap().gpu_bytes();
    assert!(
        gpu_bytes < 16 * 1024 * 1024,
        "a 2K sky is previewed at {PREVIEW_SKY_WIDTH} pixels: {gpu_bytes} bytes"
    );

    let mut renderer = SceneRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    let mut pictures = Vec::new();
    for (job, p) in prepared {
        let t = Instant::now();
        let pixels =
            asset_preview::render_prepared(&gpu, &mut renderer, core.assets.as_ref(), &job, p)
                .unwrap();
        log::info!("{} drawn in {:?}", job.path, t.elapsed());
        pictures.push(pixels);
    }
    let top = |pixels: &[u8]| -> [u8; 4] { pixels[(2 * 32 + 16) * 4..][..4].try_into().unwrap() };
    let red = top(&pictures[0]);
    assert!(red[0] > red[2] * 2, "the red sky: {red:?}");
    let blue = top(&pictures[2]);
    assert!(blue[2] > blue[0] * 2, "the blue sky: {blue:?}");
    let lit = centre(&pictures[3], 32);
    assert!(
        lit[0] > lit[1] * 2 && lit[0] > lit[2] * 2,
        "the white sphere reflects the scene's red sky: {lit:?}"
    );

    // The same through the editor's preview queue, in the studio: the worker (with the
    // GPU) prepares, the queue hands the result back for drawing.
    core.set_preview_environment(PreviewEnvironment::Studio)
        .unwrap();
    let ui = egui::Context::default();
    let (woke, wakes) = mpsc::channel();
    ui.set_request_repaint_callback(move |_| {
        let _ = woke.send(());
    });
    let mut previews = Previews::default();
    previews.set_gpu(gpu.clone());
    previews.sync_stage(&core);
    previews.request(&core, "white.material.ron", 32);
    previews.request(&core, "blue.hdr", 32);
    // A finished frame: egui calls the repaint callback only for requests made after it.
    let frame = || {
        let mut out = ui.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
    };
    frame();
    previews.dispatch(&core, &ui);
    let mut done = Vec::new();
    while done.len() < 2 {
        match previews.take_prepared() {
            Some(d) => done.push(d),
            // Blocks until the worker wakes the UI (no sleeps).
            None => {
                wakes.recv_timeout(Duration::from_secs(120)).unwrap();
                frame();
            }
        }
    }
    for (task, prepared) in done {
        let prepared = prepared.unwrap();
        let pixels = asset_preview::render_prepared(
            &gpu,
            &mut renderer,
            core.assets.as_ref(),
            &task.job,
            prepared,
        )
        .unwrap();
        if task.job.kind == PreviewKind::Material {
            let c = centre(&pixels, 32);
            let (r, b) = (i32::from(c[0]), i32::from(c[2]));
            assert!(
                c[0] > 60 && (r - b).abs() < 40,
                "studio light is neutral: {c:?}"
            );
        }
        previews.finish(&ui, task, Ok(pixels));
    }
    assert!(!previews.has_work());
    // Dropping the queue waits for its worker thread (it used the GPU).
    drop(previews);
}

/// Time spent per HDRI preview on the worker (decode, scale, filter) and on the thread that
/// draws: `cargo test --release -p ember-editor --test preview_skies -- --ignored --nocapture`.
#[test]
#[ignore]
#[allow(clippy::print_stdout)]
fn preview_sky_timings() {
    let Ok(gpu) = GpuContext::new_headless() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let projects = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../projects");
    std::fs::copy(
        projects.join("sandbox/assets/hdri/kloofendal_48d_partly_cloudy_puresky_1k.hdr"),
        dir.path().join("a_1k.hdr"),
    )
    .unwrap();
    std::fs::copy(
        projects.join("brackeys3d/assets/hdri/autumn_field_puresky_2k.hdr"),
        dir.path().join("b_2k.hdr"),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("c_4k.hdr"),
        uniform_sky(4096, [1.0, 0.8, 0.6]),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("d_8k.hdr"),
        uniform_sky(8192, [0.6, 0.8, 1.0]),
    )
    .unwrap();
    let core = EditorCore::open(dir.path(), true).unwrap();
    let mut skies = PreviewSkies::new(gpu.clone());
    let mut renderer = SceneRenderer::new(&gpu, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    // Before: the drawing thread filtered the full panorama itself.
    for name in ["a_1k.hdr", "b_2k.hdr", "c_4k.hdr", "d_8k.hdr"] {
        let bytes = std::fs::read(dir.path().join(name)).unwrap();
        let image = ember_runtime::renderer::image_data::decode_hdr(&bytes).unwrap();
        let t = Instant::now();
        renderer
            .renderer
            .set_environment_image(&gpu, &image, &Default::default())
            .unwrap();
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        println!(
            "filtering {name} in full on the drawing thread: {:?}",
            t.elapsed()
        );
    }
    for round in 0..2 {
        for name in ["a_1k.hdr", "b_2k.hdr", "c_4k.hdr", "d_8k.hdr"] {
            let job = PreviewJob::for_asset(&core, name, 128).unwrap();
            let t = Instant::now();
            let p =
                asset_preview::prepare_with_skies(core.assets.as_ref(), &job, &mut skies).unwrap();
            let worker = t.elapsed();
            let t = Instant::now();
            asset_preview::render_prepared(&gpu, &mut renderer, core.assets.as_ref(), &job, p)
                .unwrap();
            println!(
                "round {round} {name}: worker {worker:?}, drawing thread {:?}",
                t.elapsed()
            );
        }
    }
}
