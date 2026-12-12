//! Runs the editor's irradiance bakes on a host's renderer, a few probes per frame.
//!
//! [`crate::core::lighting`] keeps the queue and the status; this connects it to a
//! [`SceneRenderer`] (the GUI viewport's, or the headless loop's screenshot renderer). Each
//! call is one frame's share of the work: the probe captures (six small renders each) that
//! fit in a time budget, judged by what the previous captures cost, and the result is
//! collected without waiting on the GPU, so a bake runs over many frames while the editor
//! stays responsive. One capture costs about six frames of the scene at a tiny size, so a
//! scene that is slow to draw (many shadowed lights) bakes at least one probe per frame
//! and the editor's frame rate drops while it does.
//!
//! The same call starts a queued lightmap bake on the renderer (it reads the sky back
//! from the GPU, then traces on worker threads) and follows a running one
//! ([`crate::core::lightmaps`]).

use std::time::Duration;

use ember_runtime::render::SceneRenderer;
use ember_runtime::renderer::{BakeStatus, GpuContext};

use crate::core::{BakeStep, EditorCore};

/// Time a GUI frame spends on probe captures while baking. The number of captures per
/// frame follows from the measured cost of the previous ones (at least one per frame).
pub const GUI_FRAME_BUDGET: Duration = Duration::from_millis(8);
/// Time a step of the headless editor's loop spends on probe captures (requests are
/// answered between steps).
pub const HEADLESS_STEP_BUDGET: Duration = Duration::from_millis(50);

/// Advances the editor's irradiance bake on `renderer` by the probe captures that fit in
/// `budget`, and starts or follows its lightmap bake. Returns whether a bake is still
/// queued or running (hosts keep drawing frames while it is).
pub fn drive(
    ctx: &GpuContext,
    renderer: &mut SceneRenderer,
    core: &mut EditorCore,
    budget: Duration,
) -> bool {
    let lightmaps = drive_lightmaps(ctx, renderer, core);
    drive_irradiance(ctx, renderer, core, budget) || lightmaps
}

/// Starts a queued lightmap bake on `renderer` and follows a running one. Returns whether
/// one is queued or running.
fn drive_lightmaps(ctx: &GpuContext, renderer: &mut SceneRenderer, core: &mut EditorCore) -> bool {
    if core.lightmap_bake_wanted() {
        match renderer.start_lightmap_bake(ctx, &core.world, &core.settings, core.assets.as_ref()) {
            Ok(job) => core.begin_lightmap_bake(job),
            Err(e) => core.fail_lightmap_bake(e),
        }
    }
    core.poll_lightmap_bake();
    core.lightmap_bake_state().is_active()
}

/// The irradiance part of [`drive`].
fn drive_irradiance(
    ctx: &GpuContext,
    renderer: &mut SceneRenderer,
    core: &mut EditorCore,
    budget: Duration,
) -> bool {
    match core.bake_step(renderer.irradiance_bake_entity()) {
        BakeStep::Idle => return core.irradiance_bake_state().is_active(),
        BakeStep::Cancel => {
            renderer.cancel_irradiance_bake();
            return core.irradiance_bake_state().is_active();
        }
        BakeStep::Start(id) => {
            match renderer.start_irradiance_bake(ctx, &core.world, &core.settings, id) {
                Ok(progress) => core.report_irradiance_bake(id, progress),
                Err(e) => {
                    core.fail_irradiance_bake(id, e);
                    return core.irradiance_bake_state().is_active();
                }
            }
        }
        BakeStep::Continue(_) => {}
    }
    let Some(id) = renderer.irradiance_bake_entity() else {
        return core.irradiance_bake_state().is_active();
    };
    let status = renderer.step_irradiance_bake_within(
        ctx,
        &core.world,
        &core.settings,
        core.assets.as_ref(),
        budget,
    );
    match status {
        Ok(BakeStatus::Running(progress)) => core.report_irradiance_bake(id, progress),
        Ok(BakeStatus::Finished(data)) => {
            let surfaces = renderer.take_irradiance_bake_surfaces();
            // Errors are recorded in the bake status and the log.
            let _ = core.complete_irradiance_bake(id, &data, surfaces.as_ref());
        }
        Ok(BakeStatus::Idle) => core.fail_irradiance_bake(id, "the bake stopped".into()),
        Err(e) => core.fail_irradiance_bake(id, e),
    }
    core.irradiance_bake_state().is_active()
}

/// Fails a queued bake on a host without a GPU (the headless editor started without
/// one), so clients are not left waiting.
pub fn refuse_without_gpu(core: &mut EditorCore) {
    if let BakeStep::Start(id) = core.bake_step(None) {
        core.fail_irradiance_bake(id, NO_GPU.into());
    }
    if core.lightmap_bake_wanted() {
        core.fail_lightmap_bake(NO_GPU.into());
    }
}

/// Why a bake fails on a host without a GPU.
const NO_GPU: &str = "no GPU is available to bake lighting";
