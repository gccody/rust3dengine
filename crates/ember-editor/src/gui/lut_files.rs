//! The files a LUT picker offers: `.cube` tables and the images that are LUT
//! strips (`size² × size` pixels, [`super::texture_ui::is_lut_strip`]).
//!
//! The picker used to list every PNG in the project (model textures,
//! flipbooks, UI art), so the one table a user wanted was buried and picking
//! a texture failed only later, with an error. Like Unity's and Unreal's
//! typed asset pickers, it now offers only what can be a LUT. Telling a strip
//! from a texture needs its size, read from the image header (a few bytes,
//! no decoding) once per file and remembered until the project's file list
//! changes.

use std::collections::BTreeMap;
use std::path::Path;

/// Remembered verdicts for one file list.
#[derive(Debug, Default)]
pub struct LutFiles {
    /// The file list the verdicts were made for.
    files: Vec<String>,
    /// The LUT candidates among them.
    luts: Vec<String>,
    /// Per-image verdicts, kept across list changes (keyed by path).
    strips: BTreeMap<String, bool>,
}

/// Whether `path` names an image a LUT strip can be stored in.
fn is_image(path: &str) -> bool {
    let l = path.to_ascii_lowercase();
    l.ends_with(".png") || l.ends_with(".jpg") || l.ends_with(".jpeg")
}

/// Whether the image at `path` is `size² × size` pixels (an unreadable or
/// non-image file is not).
pub fn image_is_lut_strip(path: &Path) -> bool {
    image::ImageReader::open(path)
        .and_then(|r| r.with_guessed_format())
        .ok()
        .and_then(|r| r.into_dimensions().ok())
        .is_some_and(|(w, h)| super::texture_ui::is_lut_strip(w, h))
}

impl LutFiles {
    /// The `.cube` files and LUT strip images among `files` (project
    /// relative, under `root`), in list order.
    pub fn candidates(&mut self, root: &Path, files: &[String]) -> &[String] {
        if self.files != files {
            self.files = files.to_vec();
            self.strips.retain(|p, _| files.contains(p));
            let mut luts = Vec::new();
            for f in files {
                let keep = if f.to_ascii_lowercase().ends_with(".cube") {
                    true
                } else if is_image(f) {
                    *self
                        .strips
                        .entry(f.clone())
                        .or_insert_with(|| image_is_lut_strip(&root.join(f)))
                } else {
                    false
                };
                if keep {
                    luts.push(f.clone());
                }
            }
            self.luts = luts;
        }
        &self.luts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(path: &Path, w: u32, h: u32) {
        image::RgbaImage::new(w, h).save(path).unwrap();
    }

    #[test]
    fn only_tables_and_strips_are_offered() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("t")).unwrap();
        png(&dir.path().join("t/strip.png"), 256, 16);
        png(&dir.path().join("t/albedo.png"), 64, 64);
        png(&dir.path().join("t/wide.png"), 300, 16);
        std::fs::write(dir.path().join("t/warm.CUBE"), "LUT_3D_SIZE 2\n").unwrap();
        std::fs::write(dir.path().join("t/broken.png"), b"not an image").unwrap();
        let files: Vec<String> = [
            "t/albedo.png",
            "t/broken.png",
            "t/strip.png",
            "t/warm.CUBE",
            "t/wide.png",
            "scene.scene.ron",
        ]
        .map(String::from)
        .to_vec();
        let mut luts = LutFiles::default();
        assert_eq!(
            luts.candidates(dir.path(), &files),
            ["t/strip.png", "t/warm.CUBE"]
        );
        // Verdicts are remembered: the list is not re-read while it is unchanged.
        std::fs::remove_file(dir.path().join("t/strip.png")).unwrap();
        assert_eq!(luts.candidates(dir.path(), &files).len(), 2);
        // A changed list drops files that left it.
        let fewer = files[..3].to_vec();
        assert_eq!(luts.candidates(dir.path(), &fewer), ["t/strip.png"]);
    }
}
