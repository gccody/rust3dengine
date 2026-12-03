//! The Export Game dialog: pick an operating system, a player built for
//! it, and an output folder.
//!
//! A game ships with an `ember-player` executable compiled for the system
//! it runs on, and Rust cannot produce one for every system from every
//! machine (macOS players need Apple's SDK; Windows players need MinGW on
//! Linux). So instead of failing at export time, the dialog shows for the
//! chosen target which player would ship — found next to the editor, in
//! cargo's target folder, or chosen by the user and remembered in the
//! preferences — and, when there is none, the concrete steps to get one on
//! this machine (from [`export_targets::guidance`]).
//!
//! All decisions live on [`ExportDialog`] so they are unit-tested; the
//! drawing code only reads them. Probing the toolchain spawns `rustup`,
//! which can take seconds, so it runs on a background thread
//! ([`ToolchainProbe`]) when the dialog opens and on "Check again"; the
//! dialog stays responsive and shows the last known answer meanwhile.

use std::path::{Path, PathBuf};

use egui::{RichText, Ui};
use ember_runtime::export::ExportTarget;
use ember_runtime::export_targets::{self, TargetStatus, Toolchain, ToolchainProbe};

use super::dialogs::{buttons, modal};
use super::icons;
use super::state::{Dialog, Prefs, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::EditorCore;

/// State of the open Export dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportDialog {
    /// Output folder (text field).
    pub out_dir: String,
    /// The operating system to export for.
    pub target: ExportTarget,
    /// Player path chosen by the user (text field); empty means "find one".
    pub player: String,
    /// What this machine can build (the last probe's answer).
    pub toolchain: Toolchain,
    /// A toolchain probe still running in the background.
    pub probe: Option<ToolchainProbe>,
    /// Readiness of `target` with `player`, refreshed on every change.
    pub status: TargetStatus,
}

impl ExportDialog {
    /// Opens the dialog on the target used last (or this system), with the
    /// player remembered for it, and starts probing the toolchain in the
    /// background (the last known answer is used until it finishes).
    pub fn open(out_dir: String, prefs: &Prefs) -> Self {
        let known = Toolchain::last_known().unwrap_or_default();
        let mut d = Self::with_toolchain(out_dir, prefs, known);
        d.probe = Some(ToolchainProbe::start());
        d
    }

    /// [`ExportDialog::open`] with a given toolchain (tests).
    pub fn with_toolchain(out_dir: String, prefs: &Prefs, toolchain: Toolchain) -> Self {
        let target = prefs
            .export_target
            .as_deref()
            .and_then(ExportTarget::from_name)
            .or_else(ExportTarget::host)
            .unwrap_or(ExportTarget::Windows);
        let player = remembered_player(prefs, target);
        let status = export_targets::target_status(
            target,
            configured(&player).as_deref(),
            ExportTarget::host(),
            &toolchain,
        );
        Self {
            out_dir,
            target,
            player,
            toolchain,
            probe: None,
            status,
        }
    }

    /// Takes the background probe's answer once it is there; returns whether
    /// the toolchain changed hands (the caller repaints).
    pub fn poll_toolchain(&mut self) -> bool {
        let Some(result) = self.probe.as_ref().and_then(|p| p.result().cloned()) else {
            return false;
        };
        self.probe = None;
        self.toolchain = result;
        self.refresh();
        true
    }

    /// Probes the toolchain again in the background ("Check again", after
    /// installing something).
    pub fn check_again(&mut self) {
        self.probe = Some(ToolchainProbe::start());
        self.refresh();
    }

    /// A probe is running.
    pub fn checking_tools(&self) -> bool {
        self.probe.is_some()
    }

    /// The player path the user typed, if any.
    pub fn configured_player(&self) -> Option<PathBuf> {
        configured(&self.player)
    }

    /// Recomputes [`ExportDialog::status`] (cheap: file checks only).
    pub fn refresh(&mut self) {
        self.status = export_targets::target_status(
            self.target,
            self.configured_player().as_deref(),
            ExportTarget::host(),
            &self.toolchain,
        );
    }

    /// Switches to `target`, restoring the player remembered for it.
    pub fn set_target(&mut self, target: ExportTarget, prefs: &Prefs) {
        if target == self.target {
            return;
        }
        self.target = target;
        self.player = remembered_player(prefs, target);
        self.refresh();
    }

    /// Export is possible: a usable player and an output folder.
    pub fn can_export(&self) -> bool {
        self.status.ready() && !self.out_dir.trim().is_empty()
    }

    /// Stores the target and its player in the preferences; returns whether
    /// anything changed (so the caller marks the preferences dirty).
    pub fn remember(&self, prefs: &mut Prefs) -> bool {
        let before = (prefs.export_target.clone(), prefs.export_players.clone());
        prefs.export_target = Some(self.target.name().to_string());
        match self.configured_player() {
            Some(p) => {
                prefs
                    .export_players
                    .insert(self.target.name().to_string(), p);
            }
            None => {
                prefs.export_players.remove(self.target.name());
            }
        }
        before != (prefs.export_target.clone(), prefs.export_players.clone())
    }

    /// The player is a debug build (much larger and slower than release).
    pub fn debug_player(&self) -> bool {
        self.status.player.as_deref().is_some_and(is_debug_build)
    }

    /// A warning when the player is a debug build, with the command that
    /// builds a release player for the target (when this machine can).
    pub fn debug_warning(&self) -> Option<String> {
        if !self.debug_player() {
            return None;
        }
        let build = export_targets::guidance(self.target, ExportTarget::host(), &self.toolchain)
            .build_command
            .map(|c| format!(" with `{c}`"))
            .unwrap_or_default();
        Some(format!(
            "This is a debug build of the player: the game will be much larger and slower. Build a release player{build} for distribution; `python3 tools/build_dist.py` also keeps the build machine's paths out of the binaries."
        ))
    }
}

fn configured(text: &str) -> Option<PathBuf> {
    let t = text.trim();
    (!t.is_empty()).then(|| PathBuf::from(t))
}

fn remembered_player(prefs: &Prefs, target: ExportTarget) -> String {
    prefs
        .export_players
        .get(target.name())
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

/// A player built by cargo's `debug` profile: it sits directly in a
/// `debug` folder of cargo's layout (`<target dir>/debug/` or
/// `<target dir>/<triple>/debug/`), recognised by the lock file cargo
/// keeps there ([`export_targets::is_cargo_build_dir`]). A user's own
/// folder called `debug` is not flagged.
pub fn is_debug_build(path: &Path) -> bool {
    path.parent().is_some_and(|dir| {
        dir.file_name().is_some_and(|n| n == "debug") && export_targets::is_cargo_build_dir(dir)
    })
}

/// Splits guidance text into plain and `code` runs (commands are written
/// in backticks), so commands can be drawn in a monospace font.
pub fn code_spans(text: &str) -> Vec<(bool, &str)> {
    text.split('`')
        .enumerate()
        .filter(|(_, s)| !s.is_empty())
        .map(|(i, s)| (i % 2 == 1, s))
        .collect()
}

fn rich_line(u: &mut Ui, text: &str) {
    let mut job = egui::text::LayoutJob::default();
    let style = u.style().clone();
    for (code, part) in code_spans(text) {
        let rt = if code {
            RichText::new(part).code().color(PALETTE.text)
        } else {
            RichText::new(part).color(PALETTE.text_dim)
        };
        rt.append_to(
            &mut job,
            &style,
            egui::FontSelection::Default,
            egui::Align::Center,
        );
    }
    job.wrap.max_width = u.available_width();
    u.add(egui::Label::new(job).wrap());
}

/// Draws the dialog and runs the export when confirmed.
pub fn show(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, mut d: ExportDialog) {
    d.poll_toolchain();
    if d.checking_tools() {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    let mut copy = None;
    let ((ok, cancel), esc) = modal(ctx, "export", "Export Game", icons::EXPORT, 520.0, |u| {
        widgets::row(u, "Target", |u| {
            u.horizontal(|u| {
                for t in ExportTarget::ALL {
                    let label = if Some(t) == ExportTarget::host() {
                        format!("{} (this computer)", t.label())
                    } else {
                        t.label().to_string()
                    };
                    if u.selectable_label(d.target == t, label).clicked() {
                        d.set_target(t, &ui.prefs);
                    }
                }
            });
        });
        widgets::row(u, "Output folder", |u| {
            u.add(egui::TextEdit::singleline(&mut d.out_dir).desired_width(f32::INFINITY))
        });
        let changed = widgets::row(u, "Player", |u| {
            u.add(
                egui::TextEdit::singleline(&mut d.player)
                    .hint_text("found automatically")
                    .desired_width(f32::INFINITY),
            )
            .changed()
        });
        if changed {
            d.refresh();
        }
        widgets::hint(
            u,
            &format!(
                "Creates {} with the game's assets in a .pak. Scripts are checked first; export stops on errors.",
                match d.target {
                    ExportTarget::MacOs => "a .app bundle".to_string(),
                    t => format!("a standalone {} executable", t.label()),
                }
            ),
        );
        u.add_space(6.0);
        if let Some(problem) = &d.status.problem {
            u.label(
                RichText::new(format!("{}  {problem}", icons::WARNING_CIRCLE))
                    .color(PALETTE.error)
                    .small(),
            );
        }
        match (&d.status.player, &d.status.guidance) {
            (Some(p), _) => {
                u.label(
                    RichText::new(format!("{}  Ships {}", icons::CHECK_CIRCLE, p.display()))
                        .color(PALETTE.success)
                        .small(),
                );
                if let Ok(m) = std::fs::metadata(p) {
                    widgets::hint(
                        u,
                        &format!(
                            "Game size: about {:.0} MB + assets",
                            m.len() as f64 / 1_048_576.0
                        ),
                    );
                }
                if let Some(warning) = d.debug_warning() {
                    u.horizontal_top(|u| {
                        u.label(RichText::new(icons::WARNING).color(PALETTE.warning));
                        rich_line(u, &warning);
                    });
                }
            }
            (None, Some(_)) if d.checking_tools() && Toolchain::last_known().is_none() => {
                u.horizontal(|u| {
                    u.spinner();
                    u.label(
                        RichText::new("Checking which build tools are installed…")
                            .color(PALETTE.text_dim),
                    );
                });
            }
            (None, Some(g)) => {
                u.label(
                    RichText::new(format!("{}  {}", icons::INFO, g.summary)).color(PALETTE.warning),
                );
                for (i, step) in g.steps.iter().enumerate() {
                    u.horizontal_top(|u| {
                        u.label(RichText::new(format!("{}.", i + 1)).color(PALETTE.text_faint));
                        rich_line(u, step);
                    });
                }
                if let Some(cmd) = &g.build_command
                    && widgets::icon_text_button(u, icons::COPY, "Copy build command").clicked()
                {
                    copy = Some(cmd.clone());
                }
                if d.checking_tools() {
                    u.horizontal(|u| {
                        u.spinner();
                        u.label(RichText::new("Checking…").color(PALETTE.text_dim).small());
                    });
                } else if u.button("Check again").clicked() {
                    d.check_again();
                }
            }
            (None, None) => {}
        }
        buttons(u, "Export", d.can_export())
    });
    if let Some(cmd) = copy {
        ctx.copy_text(cmd);
        ui.toast(ember_runtime::LogLevel::Info, "Build command copied");
    }
    if cancel || esc {
        ui.dialog = None;
        return;
    }
    if !ok {
        ui.dialog = Some(Dialog::Export(Box::new(d)));
        return;
    }
    ui.dialog = None;
    if d.remember(&mut ui.prefs) {
        ui.prefs_dirty = true;
    }
    let Some(player) = d.status.player.clone() else {
        return;
    };
    let r = core.export(Path::new(d.out_dir.trim()), &player, d.target);
    if let Some(rep) = ui.report(r, |rep| {
        format!(
            "Exported {} for {}",
            rep.package.display(),
            d.target.label()
        )
    }) {
        ui.toast(
            ember_runtime::LogLevel::Info,
            format!("Game exported to {}", rep.package.display()),
        );
        // Signing and permission advice; also in the console.
        for note in &rep.notes {
            ui.toast(ember_runtime::LogLevel::Warn, note.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pe() -> Vec<u8> {
        export_targets::sample_header(export_targets::BinaryFormat::Pe)
    }

    fn elf() -> Vec<u8> {
        export_targets::sample_header(export_targets::BinaryFormat::Elf)
    }

    fn no_tools() -> Toolchain {
        Toolchain {
            cargo: false,
            rust_targets: None,
            mingw: false,
        }
    }

    #[test]
    fn opens_on_the_remembered_target_and_player() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, pe()).unwrap();
        let mut prefs = Prefs {
            export_target: Some("windows".into()),
            ..Prefs::default()
        };
        prefs.export_players.insert("windows".into(), exe.clone());
        let d = ExportDialog::with_toolchain("out".into(), &prefs, no_tools());
        assert_eq!(d.target, ExportTarget::Windows);
        assert_eq!(d.configured_player(), Some(exe.clone()));
        assert!(d.status.ready(), "{:?}", d.status);
        assert_eq!(d.status.player, Some(exe));
        assert!(d.can_export());
        assert!(d.status.guidance.is_none());
    }

    #[test]
    fn defaults_to_this_system() {
        let d = ExportDialog::with_toolchain("out".into(), &Prefs::default(), no_tools());
        assert_eq!(
            Some(d.target),
            ExportTarget::host().or(Some(ExportTarget::Windows))
        );
        assert!(d.player.is_empty());
    }

    #[test]
    fn a_player_for_another_system_is_refused_with_guidance() {
        let dir = tempfile::tempdir().unwrap();
        let linux = dir.path().join("ember-player");
        std::fs::write(&linux, elf()).unwrap();
        let mut d = ExportDialog::with_toolchain("out".into(), &Prefs::default(), no_tools());
        d.set_target(ExportTarget::Windows, &Prefs::default());
        d.player = linux.display().to_string();
        d.refresh();
        assert!(!d.can_export());
        let problem = d.status.problem.clone().unwrap();
        assert!(problem.contains("not a Windows player"), "{problem}");
        let g = d.status.guidance.clone().unwrap();
        assert!(!g.ready_to_build);
        assert!(
            g.steps.iter().any(|s| s.contains("rustup.rs")),
            "{:?}",
            g.steps
        );
    }

    #[test]
    fn missing_player_path_is_explained() {
        let mut d = ExportDialog::with_toolchain("out".into(), &Prefs::default(), no_tools());
        d.set_target(ExportTarget::MacOs, &Prefs::default());
        d.player = "/definitely/not/here/ember-player".into();
        d.refresh();
        assert!(!d.can_export());
        assert!(
            d.status
                .problem
                .as_deref()
                .unwrap()
                .contains("does not exist")
        );
        let g = d.status.guidance.clone().unwrap();
        assert!(g.summary.contains("Mac"), "{}", g.summary);
        assert!(g.build_command.is_none());
    }

    #[test]
    fn switching_targets_restores_each_remembered_player() {
        let mut prefs = Prefs::default();
        prefs.export_players.insert(
            "windows".into(),
            PathBuf::from("/players/win/ember-player.exe"),
        );
        prefs
            .export_players
            .insert("macos".into(), PathBuf::from("/players/mac/ember-player"));
        let mut d = ExportDialog::with_toolchain("out".into(), &prefs, no_tools());
        d.set_target(ExportTarget::Windows, &prefs);
        assert_eq!(d.player, "/players/win/ember-player.exe");
        d.set_target(ExportTarget::MacOs, &prefs);
        assert_eq!(d.player, "/players/mac/ember-player");
        d.set_target(ExportTarget::Linux, &prefs);
        assert_eq!(d.player, "");
    }

    #[test]
    fn remember_stores_and_clears_the_player() {
        let mut prefs = Prefs::default();
        let mut d = ExportDialog::with_toolchain("out".into(), &prefs, no_tools());
        d.set_target(ExportTarget::Windows, &prefs);
        d.player = "  /p/ember-player.exe ".into();
        assert!(d.remember(&mut prefs));
        assert_eq!(prefs.export_target.as_deref(), Some("windows"));
        assert_eq!(
            prefs.export_players.get("windows"),
            Some(&PathBuf::from("/p/ember-player.exe"))
        );
        assert!(!d.remember(&mut prefs), "nothing changed");
        d.player.clear();
        assert!(d.remember(&mut prefs));
        assert!(prefs.export_players.is_empty());
    }

    #[test]
    fn empty_output_folder_blocks_export() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("ember-player.exe");
        std::fs::write(&exe, pe()).unwrap();
        let mut d = ExportDialog::with_toolchain("  ".into(), &Prefs::default(), no_tools());
        d.set_target(ExportTarget::Windows, &Prefs::default());
        d.player = exe.display().to_string();
        d.refresh();
        assert!(d.status.ready());
        assert!(!d.can_export());
    }

    #[test]
    fn debug_warning_names_the_release_build_for_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let debug = dir.path().join("debug");
        std::fs::create_dir_all(&debug).unwrap();
        std::fs::write(debug.join(".cargo-lock"), b"").unwrap();
        let exe = debug.join("ember-player.exe");
        std::fs::write(&exe, pe()).unwrap();
        let mut d = ExportDialog::with_toolchain("out".into(), &Prefs::default(), no_tools());
        d.set_target(ExportTarget::Windows, &Prefs::default());
        d.player = exe.display().to_string();
        d.refresh();
        let w = d.debug_warning().unwrap();
        assert!(w.contains("debug build"), "{w}");
        if ExportTarget::host() != Some(ExportTarget::Windows) {
            assert!(w.contains("--target x86_64-pc-windows-gnu"), "{w}");
        }
        d.player = dir.path().join("nope").display().to_string();
        d.refresh();
        assert_eq!(d.debug_warning(), None);
    }

    #[test]
    fn debug_players_are_flagged() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        for profile in ["debug", "release", "x86_64-pc-windows-gnu/debug"] {
            std::fs::create_dir_all(target.join(profile)).unwrap();
            std::fs::write(target.join(profile).join(".cargo-lock"), b"").unwrap();
        }
        assert!(is_debug_build(&target.join("debug/ember-player")));
        assert!(is_debug_build(
            &target.join("x86_64-pc-windows-gnu/debug/ember-player.exe")
        ));
        assert!(!is_debug_build(&target.join("release/ember-player")));
        // Not cargo's layout: a user's folder named `debug`, or a player
        // below a debug folder.
        let own = dir.path().join("players/debug");
        std::fs::create_dir_all(&own).unwrap();
        assert!(!is_debug_build(&own.join("ember-player")));
        assert!(!is_debug_build(&target.join("debug/deps/ember-player")));
        assert!(!is_debug_build(Path::new("/r/debugger/ember-player")));
    }

    #[test]
    fn toolchain_probe_results_update_the_guidance() {
        let mut d = ExportDialog::with_toolchain("out".into(), &Prefs::default(), no_tools());
        d.set_target(ExportTarget::Windows, &Prefs::default());
        assert!(!d.checking_tools());
        assert!(!d.poll_toolchain(), "nothing to take");
        let ready = Toolchain {
            cargo: true,
            rust_targets: Some(vec!["x86_64-pc-windows-gnu".into()]),
            mingw: true,
        };
        d.probe = Some(ToolchainProbe::finished(ready.clone()));
        assert!(d.checking_tools());
        assert!(d.poll_toolchain());
        assert!(!d.checking_tools());
        assert_eq!(d.toolchain, ready);
        if ExportTarget::host() != Some(ExportTarget::Windows) {
            assert!(d.status.guidance.as_ref().unwrap().ready_to_build);
        }
    }

    #[test]
    fn a_folder_chosen_as_player_is_explained() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = ExportDialog::with_toolchain("out".into(), &Prefs::default(), no_tools());
        d.set_target(ExportTarget::Linux, &Prefs::default());
        d.player = dir.path().display().to_string();
        d.refresh();
        let problem = d.status.problem.clone().unwrap();
        assert!(problem.contains("is a folder"), "{problem}");
    }

    #[test]
    fn commands_in_backticks_become_code_spans() {
        assert_eq!(
            code_spans("Run `cargo build` now."),
            vec![(false, "Run "), (true, "cargo build"), (false, " now.")]
        );
        assert_eq!(code_spans("`x`"), vec![(true, "x")]);
        assert_eq!(code_spans("plain"), vec![(false, "plain")]);
    }
}
