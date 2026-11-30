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
    let path = dir.join("textured_crate.glb");
    let glb = ember_renderer::samples::crate_glb()?;
    std::fs::write(&path, &glb)?;
    eprintln!("wrote {} ({} bytes)", path.display(), glb.len());
    Ok(())
}
