//! Writes the procedurally generated sample assets into the sandbox project.
//!
//! ```text
//! cargo run -p ember-renderer --example generate_sample_assets
//! ```

use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox/assets/models");
    std::fs::create_dir_all(&dir)?;
    let assets = [
        ("textured_crate.glb", ember_renderer::samples::crate_glb()?),
        ("rigged_arm.glb", ember_renderer::samples::rigged_arm_glb()?),
        ("morph_cube.glb", ember_renderer::samples::morph_cube_glb()?),
        ("lod_rock.glb", ember_renderer::samples::lod_rock_glb()?),
    ];
    for (name, glb) in assets {
        let path = dir.join(name);
        std::fs::write(&path, &glb)?;
        eprintln!("wrote {} ({} bytes)", path.display(), glb.len());
    }
    let textures =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../projects/sandbox/assets/textures");
    std::fs::create_dir_all(&textures)?;
    let path = textures.join("smoke_flipbook.png");
    let png = ember_renderer::samples::smoke_flipbook_png()?;
    std::fs::write(&path, &png)?;
    eprintln!("wrote {} ({} bytes)", path.display(), png.len());
    Ok(())
}
