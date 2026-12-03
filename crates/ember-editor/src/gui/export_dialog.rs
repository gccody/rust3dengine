//! The Export Game dialog: pick an operating system, a player built for
//! it, and an output folder; afterwards, see the result and open it.
//!
//! A game ships with an `ember-player` executable compiled for the system
//! it runs on, and Rust cannot produce one for every system from every
//! machine (macOS players need Apple's SDK; Windows players need MinGW on
//! Linux). Editors packaged with `tools/build_dist.py` therefore carry
//! prebuilt release players in `players/<target>/`, found automatically;
//! the dialog shows for the chosen target which player would ship — that
//! folder, cargo's target folder, or one the user chose and the
//! preferences remember — what kind of build it is and how big the game
//! will be (warning before a debug player ships; see
//! `ember_runtime::build_info`), and, when there is no player, the
//! concrete steps to get one on this machine (from
//! [`export_targets::guidance`]).
//!
//! After exporting, the dialog stays open on a result page (where the game
//! is, how big it is, anything left to do before sharing it) with buttons
//! to open the folder and, for this computer's system, to play the game
//! right away — testers otherwise hunted for the folder in a file manager.
//! The page says what to send to friends and makes the zip to send
//! ([`ember_runtime::export_zip`], on a background thread).
//!
//! The dialog opens on this computer's system (a remembered Windows target
//! confused Linux users), and each system gets its own folder,
//! `<project>-build/<system>`: exports for different systems used to land
//! in one folder, mixing a Windows `.exe`, a Linux executable and one shared
//! `.pak` that friends then received together.
//!
//! All decisions live on [`ExportDialog`] so they are unit-tested; the
//! drawing code only reads them. Probing the toolchain spawns `rustup`,
//! which can take seconds, so it runs on a background thread
//! ([`ToolchainProbe`]) when the dialog opens and on "Check again"; the
//! dialog stays responsive and shows the last known answer meanwhile.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use egui::{RichText, Ui};
use ember_runtime::build_info::format_size;
use ember_runtime::export::{ExportReport, ExportTarget};
use ember_runtime::export_targets::{self, TargetStatus, Toolchain, ToolchainProbe};
use ember_runtime::export_zip::{ZipReport, default_zip_path, zip_export};

use super::dialogs::{buttons, modal};
use super::icons;
use super::state::{Dialog, Prefs, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::{EditorCore, export_summary};

/// What a finished export left behind, for the result page.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportOutcome {
    /// One line: target, folder, size.
    pub summary: String,
    /// The folder to open: the output folder (it holds the `.app` for
    /// macOS).
    pub folder: PathBuf,
    /// The game executable.
    pub executable: PathBuf,
    /// The game runs on this computer (exported for its system).
    pub playable_here: bool,
    /// Good to know, nothing to do (what Escape does in the game; the new
    /// save name is only logged to the console, it asks nothing of a
    /// beginner).
    pub info: Vec<String>,
    /// Things to act on before sharing: player warnings, signing and
    /// permission advice.
    pub notes: Vec<String>,
    /// How to share the game, in one sentence.
    pub share: String,
    /// The export, for zipping it.
    pub report: ExportReport,
    /// Where "Create .zip" writes the zip.
    pub zip_path: PathBuf,
    /// The zip being made or made.
    pub zip: Option<ZipJob>,
    /// The finished zip was announced in the console.
    pub zip_reported: bool,
}

/// Zips an export on a background thread (a debug player is hundreds of
/// megabytes; the dialog stays responsive meanwhile).
#[derive(Clone, Debug)]
pub struct ZipJob {
    slot: Arc<OnceLock<Result<ZipReport, String>>>,
}

impl ZipJob {
    /// Starts zipping `report` into `path`. If no thread can be spawned it
    /// runs here.
    pub fn start(report: ExportReport, path: PathBuf) -> ZipJob {
        let slot = Arc::new(OnceLock::new());
        let worker = Arc::clone(&slot);
        let run = move || zip_export(&report, &path).map_err(|e| e.to_string());
        let job = std::thread::Builder::new()
            .name("export-zip".into())
            .spawn(move || {
                let _ = worker.set(run());
            });
        if let Err(e) = job {
            let _ = slot.set(Err(format!("cannot start zipping: {e}")));
        }
        ZipJob { slot }
    }

    /// The result once zipping has finished.
    pub fn result(&self) -> Option<&Result<ZipReport, String>> {
        self.slot.get()
    }
}

impl PartialEq for ZipJob {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.slot, &other.slot)
    }
}

/// What to tell people about sharing an export.
pub fn share_text(report: &ExportReport, zip: &Path) -> String {
    let zip_name = zip
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match report.target {
        ExportTarget::MacOs => format!(
            "To share the game, send your friends the app zipped: \"Create .zip\" makes {zip_name}; they unzip it and open the app."
        ),
        t => {
            let exe = report
                .executable
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!(
                "To share the game, send your friends this whole folder, zipped: \"Create .zip\" makes {zip_name}. They unzip it on {} and start {exe}.",
                t.label()
            )
        }
    }
}

impl ExportOutcome {
    /// The result page for `report`, exported into `out_dir`.
    pub fn from_report(report: &ExportReport, out_dir: &Path) -> ExportOutcome {
        let zip_path = default_zip_path(report, out_dir);
        ExportOutcome {
            summary: export_summary(report),
            folder: out_dir.to_path_buf(),
            executable: report.executable.clone(),
            playable_here: Some(report.target) == ExportTarget::host(),
            info: (!report.escape.is_empty())
                .then(|| report.escape.clone())
                .into_iter()
                .collect(),
            notes: report.notes.clone(),
            share: share_text(report, &zip_path),
            report: report.clone(),
            zip_path,
            zip: None,
            zip_reported: false,
        }
    }
}

/// State of the open Export dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportDialog {
    /// Output folder (text field).
    pub out_dir: String,
    /// The folder each system's export goes into a subfolder of
    /// (`<project>-build`).
    pub base_dir: String,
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
    /// Why the last export failed, shown above the buttons.
    pub error: Option<String>,
    /// The finished export: the dialog shows its result page.
    pub result: Option<ExportOutcome>,
}

impl ExportDialog {
    /// Opens the dialog on this computer's system (the target used last
    /// when the editor runs on a system it cannot export for), exporting
    /// into `<base_dir>/<system>` with the player remembered for it, and
    /// starts probing the toolchain in the background (the last known
    /// answer is used until it finishes).
    pub fn open(base_dir: String, prefs: &Prefs) -> Self {
        let known = Toolchain::last_known().unwrap_or_default();
        let mut d = Self::with_toolchain(base_dir, prefs, known);
        d.probe = Some(ToolchainProbe::start());
        d
    }

    /// [`ExportDialog::open`] with a given toolchain (tests).
    pub fn with_toolchain(base_dir: String, prefs: &Prefs, toolchain: Toolchain) -> Self {
        let target = ExportTarget::host()
            .or_else(|| {
                prefs
                    .export_target
                    .as_deref()
                    .and_then(ExportTarget::from_name)
            })
            .unwrap_or(ExportTarget::Windows);
        let out_dir = target_dir(&base_dir, target);
        let player = remembered_player(prefs, target);
        let status = export_targets::target_status(
            target,
            configured(&player).as_deref(),
            ExportTarget::host(),
            &toolchain,
        );
        Self {
            out_dir,
            base_dir,
            target,
            player,
            toolchain,
            probe: None,
            status,
            error: None,
            result: None,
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

    /// Recomputes [`ExportDialog::status`] (file checks; a player's build
    /// marker is scanned once and cached).
    pub fn refresh(&mut self) {
        self.status = export_targets::target_status(
            self.target,
            self.configured_player().as_deref(),
            ExportTarget::host(),
            &self.toolchain,
        );
    }

    /// Switches to `target`, restoring the player remembered for it. The
    /// output folder follows the target unless the user typed another one.
    pub fn set_target(&mut self, target: ExportTarget, prefs: &Prefs) {
        if target == self.target {
            return;
        }
        if self.out_dir.trim() == target_dir(&self.base_dir, self.target) {
            self.out_dir = target_dir(&self.base_dir, target);
        }
        self.target = target;
        self.player = remembered_player(prefs, target);
        self.error = None;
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

    /// Warnings about the player that would ship: a debug build (with its
    /// size and how to get a release player), or one from another engine
    /// version.
    pub fn warnings(&self) -> &[String] {
        self.status.warnings()
    }

    /// What ships, for the line under the player field: the kind of build
    /// and the player's size, e.g. "release build (dist profile), Ember
    /// 0.1.0 · 31 MB".
    pub fn player_summary(&self) -> Option<String> {
        let details = self.status.details.as_ref()?;
        let size = format_size(details.size_bytes);
        Some(match &details.build {
            Some(b) => format!("{} · {size}", b.describe()),
            None => format!("{size} (no build information in this player)"),
        })
    }

    /// Records a finished export: the dialog switches to its result page.
    pub fn finish(&mut self, report: &ExportReport) {
        self.error = None;
        self.result = Some(ExportOutcome::from_report(
            report,
            Path::new(self.out_dir.trim()),
        ));
    }
}

/// The default output folder for `target`: a subfolder of `base` named
/// after the system (empty when there is no base).
pub fn target_dir(base: &str, target: ExportTarget) -> String {
    let base = base.trim();
    if base.is_empty() {
        return String::new();
    }
    Path::new(base).join(target.name()).display().to_string()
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

/// A warning icon next to wrapped text.
fn warning_line(u: &mut Ui, text: &str) {
    u.horizontal_top(|u| {
        u.label(RichText::new(icons::WARNING).color(PALETTE.warning));
        rich_line(u, text);
    });
}

/// Starts the exported game (this computer's system only), from its own
/// folder so it finds its `.pak`; the editor does not wait for it.
fn play_exported(executable: &Path) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("cannot start {}: {e}", executable.display());
    super::commands::spawn_detached(play_command(executable).map_err(fail)?).map_err(fail)
}

/// The command that plays the game at `executable`. The path is made
/// absolute first: the game runs from its own folder, so a relative path
/// (an output folder typed as `build`) would otherwise be looked up from
/// there and not be found.
fn play_command(executable: &Path) -> std::io::Result<std::process::Command> {
    let executable = std::path::absolute(executable)?;
    let mut cmd = std::process::Command::new(&executable);
    if let Some(dir) = executable.parent() {
        cmd.current_dir(dir);
    }
    Ok(cmd)
}

/// What the result page asked for.
enum ResultAction {
    OpenFolder,
    Play,
    Zip,
    ShowZip,
    Close,
}

/// Draws the result page; returns whether the dialog stays open.
fn show_result(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    outcome: &mut ExportOutcome,
) -> bool {
    report_zip(core, ui, outcome);
    let zip_state = outcome.zip.as_ref().map(|j| j.result().cloned());
    if let Some(None) = zip_state {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    let (action, esc) = modal(
        ctx,
        "export-done",
        "Game Exported",
        icons::CHECK_CIRCLE,
        520.0,
        |u| {
            u.label(RichText::new(&outcome.summary).color(PALETTE.success));
            u.add_space(4.0);
            for line in &outcome.info {
                u.horizontal_top(|u| {
                    u.label(RichText::new(icons::INFO).color(PALETTE.accent));
                    rich_line(u, line);
                });
            }
            for note in &outcome.notes {
                warning_line(u, note);
            }
            u.add_space(6.0);
            u.horizontal_top(|u| {
                u.label(RichText::new(icons::PACKAGE).color(PALETTE.accent));
                rich_line(u, &outcome.share);
            });
            match &zip_state {
                Some(None) => {
                    u.horizontal(|u| {
                        u.spinner();
                        u.label(RichText::new("Creating the zip…").color(PALETTE.text_dim));
                    });
                }
                Some(Some(Ok(z))) => {
                    u.label(
                        RichText::new(format!(
                            "{}  Created {} ({})",
                            icons::CHECK_CIRCLE,
                            z.path.display(),
                            format_size(z.bytes)
                        ))
                        .color(PALETTE.success),
                    );
                }
                Some(Some(Err(e))) => {
                    u.label(
                        RichText::new(format!(
                            "{}  Could not create the zip: {e}",
                            icons::WARNING_CIRCLE
                        ))
                        .color(PALETTE.error),
                    );
                }
                None => {}
            }
            u.add_space(10.0);
            let mut action = None;
            u.horizontal_wrapped(|u| {
                if widgets::icon_text_button(u, icons::FOLDER_OPEN, "Open Folder").clicked() {
                    action = Some(ResultAction::OpenFolder);
                }
                if outcome.playable_here
                    && widgets::icon_text_button(u, icons::PLAY, "Play").clicked()
                {
                    action = Some(ResultAction::Play);
                }
                match &zip_state {
                    Some(Some(Ok(_))) => {
                        if widgets::icon_text_button(u, icons::FOLDER_OPEN, "Show Zip")
                            .on_hover_text(outcome.zip_path.display().to_string())
                            .clicked()
                        {
                            action = Some(ResultAction::ShowZip);
                        }
                    }
                    Some(None) => {}
                    _ => {
                        if widgets::icon_text_button(u, icons::PACKAGE, "Create .zip")
                            .on_hover_text(format!(
                                "Zip the game into {}",
                                outcome.zip_path.display()
                            ))
                            .clicked()
                        {
                            action = Some(ResultAction::Zip);
                        }
                    }
                }
                u.with_layout(egui::Layout::right_to_left(egui::Align::Min), |u| {
                    if widgets::primary_button(u, "Close").clicked() {
                        action = Some(ResultAction::Close);
                    }
                });
            });
            if u.input(|i| i.key_pressed(egui::Key::Enter)) {
                action = Some(ResultAction::Close);
            }
            action
        },
    );
    match action {
        Some(ResultAction::OpenFolder) => {
            if let Err(e) = super::commands::open_external(&outcome.folder.display().to_string()) {
                ui.error(format!("Cannot open {}: {e}", outcome.folder.display()));
            }
            true
        }
        Some(ResultAction::Play) => {
            match play_exported(&outcome.executable) {
                Ok(()) => ui.status(format!("Started {}", outcome.executable.display())),
                Err(e) => ui.error(e),
            }
            true
        }
        Some(ResultAction::Zip) => {
            outcome.zip = Some(ZipJob::start(
                outcome.report.clone(),
                outcome.zip_path.clone(),
            ));
            outcome.zip_reported = false;
            true
        }
        Some(ResultAction::ShowZip) => {
            let dir = outcome
                .zip_path
                .parent()
                .map_or_else(|| outcome.folder.clone(), Path::to_path_buf);
            if let Err(e) = super::commands::open_external(&dir.display().to_string()) {
                ui.error(format!("Cannot open {}: {e}", dir.display()));
            }
            true
        }
        Some(ResultAction::Close) => false,
        None => !esc,
    }
}

/// Tells the console and the status bar when a zip has finished (once).
fn report_zip(core: &mut EditorCore, ui: &mut UiState, outcome: &mut ExportOutcome) {
    if outcome.zip_reported {
        return;
    }
    let Some(result) = outcome.zip.as_ref().and_then(ZipJob::result) else {
        return;
    };
    match result {
        Ok(z) => {
            let msg = format!(
                "Created {} ({}); send this file to share the game",
                z.path.display(),
                format_size(z.bytes)
            );
            core.log.info("editor", msg.clone());
            ui.status(msg);
        }
        Err(e) => {
            core.log.warn("export", format!("zip failed: {e}"));
            ui.error(format!("Could not create the zip: {e}"));
        }
    }
    outcome.zip_reported = true;
}

/// Draws the dialog and runs the export when confirmed.
pub fn show(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, mut d: ExportDialog) {
    if let Some(outcome) = &mut d.result {
        if show_result(ctx, core, ui, outcome) {
            ui.dialog = Some(Dialog::Export(Box::new(d)));
        } else {
            ui.dialog = None;
        }
        return;
    }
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
                if let Some(summary) = d.player_summary() {
                    widgets::hint(u, &summary);
                }
                for warning in d.warnings() {
                    warning_line(u, warning);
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
        if let Some(error) = &d.error {
            u.add_space(4.0);
            u.label(
                RichText::new(format!("{}  {error}", icons::WARNING_CIRCLE))
                    .color(PALETTE.error)
                    .small(),
            );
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
    if d.remember(&mut ui.prefs) {
        ui.prefs_dirty = true;
    }
    if let Some(player) = d.status.player.clone() {
        match core.export(Path::new(d.out_dir.trim()), &player, d.target) {
            Ok(report) => {
                ui.status(export_summary(&report));
                d.finish(&report);
            }
            Err(e) => {
                ui.error(format!("Export failed: {e}"));
                d.error = Some(e.to_string());
            }
        }
    }
    ui.dialog = Some(Dialog::Export(Box::new(d)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_start_from_an_absolute_path_in_their_folder() {
        let cwd = std::env::current_dir().unwrap();
        let cmd = play_command(Path::new("build/space-game")).unwrap();
        let program = Path::new(cmd.get_program());
        assert!(program.is_absolute(), "{}", program.display());
        assert_eq!(program, cwd.join("build/space-game"));
        assert_eq!(cmd.get_current_dir(), Some(cwd.join("build").as_path()));
    }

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
    fn opens_on_this_system_and_remembers_players() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, pe()).unwrap();
        let mut prefs = Prefs {
            export_target: Some("windows".into()),
            ..Prefs::default()
        };
        prefs.export_players.insert("windows".into(), exe.clone());
        let mut d = ExportDialog::with_toolchain("out".into(), &prefs, no_tools());
        // The last export was for Windows, but the dialog starts on this
        // computer's system.
        assert_eq!(
            d.target,
            ExportTarget::host().unwrap_or(ExportTarget::Windows)
        );
        d.set_target(ExportTarget::Windows, &prefs);
        assert_eq!(d.configured_player(), Some(exe.clone()));
        assert!(d.status.ready(), "{:?}", d.status);
        assert_eq!(d.status.player, Some(exe));
        assert!(d.can_export());
        assert!(d.status.guidance.is_none());
        assert!(d.result.is_none() && d.error.is_none());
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
    fn each_system_exports_into_its_own_folder() {
        let base = Path::new("/games/coinrun-build");
        let prefs = Prefs::default();
        let mut d = ExportDialog::with_toolchain(base.display().to_string(), &prefs, no_tools());
        assert_eq!(d.out_dir, base.join(d.target.name()).display().to_string());
        d.set_target(ExportTarget::Windows, &prefs);
        assert_eq!(d.out_dir, base.join("windows").display().to_string());
        d.set_target(ExportTarget::MacOs, &prefs);
        assert_eq!(d.out_dir, base.join("macos").display().to_string());
        // A folder the user typed stays.
        d.out_dir = "/tmp/my-build".into();
        d.set_target(ExportTarget::Linux, &prefs);
        assert_eq!(d.out_dir, "/tmp/my-build");
        assert_eq!(target_dir("  ", ExportTarget::Linux), "");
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
        assert!(
            g.steps[0].contains("players"),
            "the shipped players folder comes first: {:?}",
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
        d.error = Some("old failure".into());
        d.set_target(ExportTarget::MacOs, &prefs);
        assert_eq!(d.player, "/players/mac/ember-player");
        assert_eq!(d.error, None, "a failure for another target is cleared");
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
    fn debug_players_are_warned_about_with_their_size() {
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
        let w = d.warnings();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("debug"), "{w:?}");
        assert!(
            w[0].contains("players/"),
            "names the shipped players: {w:?}"
        );
        assert!(d.can_export(), "a warning, not a block");
        let summary = d.player_summary().unwrap();
        assert!(summary.contains("KB"), "{summary}");
        // A player without a warning.
        let fine = dir.path().join("ember-player.exe");
        std::fs::write(&fine, pe()).unwrap();
        d.player = fine.display().to_string();
        d.refresh();
        assert!(d.warnings().is_empty());
        d.player = dir.path().join("nope").display().to_string();
        d.refresh();
        assert!(d.warnings().is_empty());
        assert_eq!(d.player_summary(), None);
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

    fn report(target: ExportTarget, out: &Path) -> ExportReport {
        ExportReport {
            target,
            package: out.to_path_buf(),
            executable: out.join("space-game.exe"),
            bundle: out.join("space-game.pak"),
            asset_count: 7,
            bundle_bytes: 2 << 20,
            executable_bytes: 30 << 20,
            signed: false,
            notes: vec!["a note".into()],
            identifier_assigned: Some("space-game".into()),
            escape: "Escape opens the built-in pause menu.".into(),
        }
    }

    #[test]
    fn a_finished_export_shows_its_result_page() {
        let mut d = ExportDialog::with_toolchain("/out".into(), &Prefs::default(), no_tools());
        d.out_dir = " /out/game ".into();
        d.error = Some("earlier failure".into());
        d.finish(&report(ExportTarget::Windows, Path::new("/out/game")));
        assert_eq!(d.error, None);
        let r = d.result.clone().unwrap();
        assert_eq!(r.folder, PathBuf::from("/out/game"));
        assert!(
            r.summary.contains("Windows") && r.summary.contains("32 MB"),
            "{}",
            r.summary
        );
        // The new save name is the console's business, not the page's.
        assert_eq!(r.info.len(), 1, "{:?}", r.info);
        assert!(r.info[0].contains("pause menu"), "{:?}", r.info);
        assert_eq!(r.notes, vec!["a note".to_string()]);
        assert_eq!(r.zip_path, PathBuf::from("/out/space-game-windows.zip"));
        assert!(
            r.share.contains("send your friends this whole folder")
                && r.share.contains("space-game-windows.zip")
                && r.share.contains("space-game.exe"),
            "{}",
            r.share
        );
        assert!(r.zip.is_none());
        assert_eq!(
            r.playable_here,
            ExportTarget::host() == Some(ExportTarget::Windows)
        );
        // macOS: the folder to open is the output folder holding the .app.
        let mac = ExportReport {
            package: PathBuf::from("/out/game/space-game.app"),
            ..report(ExportTarget::MacOs, Path::new("/out/game"))
        };
        let r = ExportOutcome::from_report(&mac, Path::new("/out/game"));
        assert_eq!(r.folder, PathBuf::from("/out/game"));
    }

    #[test]
    fn the_result_page_zips_the_game_in_the_background() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("linux");
        std::fs::create_dir_all(&out).unwrap();
        let mut r = report(ExportTarget::Linux, &out);
        r.executable = out.join("space-game");
        std::fs::write(&r.executable, b"player").unwrap();
        std::fs::write(&r.bundle, b"assets").unwrap();
        let outcome = ExportOutcome::from_report(&r, &out);
        assert_eq!(outcome.zip_path, dir.path().join("space-game-linux.zip"));
        assert!(outcome.share.contains("on Linux"), "{}", outcome.share);
        let job = ZipJob::start(r.clone(), outcome.zip_path.clone());
        let start = std::time::Instant::now();
        let done = loop {
            if let Some(res) = job.result() {
                break res.clone();
            }
            assert!(start.elapsed().as_secs() < 60, "zip never finished");
            std::thread::yield_now();
        };
        let z = done.unwrap();
        assert_eq!(z.files, 2);
        assert!(outcome.zip_path.is_file());
        // A failure comes back as a message.
        std::fs::remove_file(&r.bundle).unwrap();
        let job = ZipJob::start(r, dir.path().join("x.zip"));
        let err = loop {
            if let Some(res) = job.result() {
                break res.clone();
            }
            std::thread::yield_now();
        };
        assert!(err.unwrap_err().contains("space-game.pak"));
        let mac = ExportReport {
            package: PathBuf::from("/out/game/space-game.app"),
            ..report(ExportTarget::MacOs, Path::new("/out/game"))
        };
        let text = share_text(&mac, Path::new("/out/space-game-macos.zip"));
        assert!(text.contains("open the app"), "{text}");
    }

    #[test]
    fn playing_a_missing_game_reports_an_error() {
        let err = play_exported(Path::new("/definitely/not/here/game")).unwrap_err();
        assert!(err.contains("cannot start"), "{err}");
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
