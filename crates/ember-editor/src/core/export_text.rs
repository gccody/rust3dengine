//! What the editor tells people after an export, in plain language.
//!
//! Testers read "save identifier set to `my-game` in the project manifest"
//! as an error they had to do something about. These messages say what
//! happened and why it matters to the person exporting, without internal
//! names; the console, the export dialog's result page and the command line
//! all use them.

use ember_runtime::build_info::format_size;
use ember_runtime::export::ExportReport;

/// The first export fixes the folder name players' saves live under (see
/// `ember_runtime::export`).
pub fn identifier_message(id: &str) -> String {
    format!(
        "Players' saved progress and settings are kept under the name \"{id}\" from now on, so they are not lost if you rename the game later."
    )
}

/// One line about a finished export: what, where and how big, and
/// whether the scripts were compiled to native code.
pub fn export_summary(report: &ExportReport) -> String {
    export_summary_at(report, &report.package.display().to_string())
}

/// [`export_summary`] naming the package folder as `place` (the export
/// dialog shortens a long path and shows the whole one on hover).
pub fn export_summary_at(report: &ExportReport, place: &str) -> String {
    let scripts = report.native_scripts.as_ref().map_or(0, |n| n.bytes);
    let compiled = match &report.native_scripts {
        Some(n) => format!(
            " Scripts compiled to native code ({} functions).",
            n.functions
        ),
        None => String::new(),
    };
    format!(
        "Exported for {} to {} ({} assets; game size {}).{compiled}",
        report.target.label(),
        place,
        report.asset_count,
        format_size(report.executable_bytes + report.bundle_bytes + scripts)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::export::ExportTarget;
    use std::path::PathBuf;

    #[test]
    fn messages_are_plain_language() {
        let m = identifier_message("space-game");
        assert!(m.contains("\"space-game\""), "{m}");
        assert!(m.contains("rename"), "{m}");
        assert!(!m.contains("save identifier set"), "{m}");
        // No file formats or field names for beginners.
        assert!(!m.contains("identifier") && !m.contains(".ron"), "{m}");
        let report = ExportReport {
            target: ExportTarget::Windows,
            package: PathBuf::from("/out/game"),
            executable: PathBuf::from("/out/game/space-game.exe"),
            bundle: PathBuf::from("/out/game/space-game.pak"),
            asset_count: 12,
            baked_models: 0,
            baked_textures: 0,
            bundle_bytes: 3 << 20,
            executable_bytes: 30 << 20,
            signed: false,
            notes: Vec::new(),
            identifier_assigned: None,
            escape: String::new(),
            native_scripts: None,
            icon: String::new(),
        };
        let s = export_summary(&report);
        assert!(s.starts_with("Exported for Windows to "), "{s}");
        assert!(s.contains("12 assets") && s.contains("33 MB"), "{s}");
        assert!(!s.contains("native"), "{s}");
        let native = ExportReport {
            native_scripts: Some(ember_runtime::export::NativeScripts {
                library: PathBuf::from("/out/game/space-game_scripts.dll"),
                modules: 3,
                functions: 41,
                bytes: 1 << 20,
            }),
            ..report
        };
        let s = export_summary(&native);
        assert!(s.contains("34 MB"), "{s}");
        assert!(
            s.ends_with("Scripts compiled to native code (41 functions)."),
            "{s}"
        );
    }
}
