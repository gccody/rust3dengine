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
//! ([`ember_runtime::export_zip`], on a background thread). The zip job
//! belongs to the editor ([`UiState::export_zip`]), not to the page: it
//! keeps running when the page is closed, its result is still reported
//! (status bar and console, [`poll_zip`]), exporting into the folder being
//! zipped waits until it is done (rewriting the executable under the zip
//! would mix old and new bytes), and quitting cancels it and removes its
//! temporary file.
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use egui::{RichText, Ui};
use ember_runtime::build_info::format_size;
use ember_runtime::export::{ExportReport, ExportTarget};
use ember_runtime::export_targets::{self, TargetStatus, Toolchain, ToolchainProbe};
use ember_runtime::export_zip::{ZipReport, default_zip_path, zip_export_cancellable};

use super::dialogs::{buttons, modal};
use super::icons;
use super::state::{Dialog, Prefs, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::{EditorCore, export_summary_at};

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
    /// butler, itch.io's uploader, as found when the page first showed
    /// (`None`: not looked for yet).
    pub butler: Option<crate::core::itch::ButlerStatus>,
    /// The itch.io project typed on the page (`user/game`).
    pub itch_project: String,
    /// The itch.io API key being pasted (never shown in debug output).
    pub itch_key: SecretText,
}

/// Text that must not appear in logs or debug output (a pasted API key).
#[derive(Clone, Default, PartialEq)]
pub struct SecretText(pub String);

impl std::fmt::Debug for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_empty() { "\"\"" } else { "\"…\"" })
    }
}

/// Zips an export on a background thread (a debug player is hundreds of
/// megabytes; the editor stays responsive meanwhile). Kept in
/// [`UiState::export_zip`]; dropping it (a new zip, quitting the editor)
/// cancels the work and waits for the thread, which removes the
/// unfinished zip's temporary file.
#[derive(Debug)]
pub struct ZipJob {
    /// The export folder being zipped.
    pub folder: PathBuf,
    /// The zip being written.
    pub path: PathBuf,
    /// The result was announced (status bar, console).
    pub reported: bool,
    /// It brings the zip of an earlier export up to date (started by the
    /// export, not by "Create .zip").
    pub updating: bool,
    slot: Arc<OnceLock<Result<ZipReport, String>>>,
    cancel: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ZipJob {
    /// Starts zipping `report` (exported into `folder`) into `path`.
    pub fn start(report: ExportReport, folder: PathBuf, path: PathBuf) -> ZipJob {
        let slot = Arc::new(OnceLock::new());
        let cancel = Arc::new(AtomicBool::new(false));
        let (worker, stop, zip) = (Arc::clone(&slot), Arc::clone(&cancel), path.clone());
        let thread = std::thread::Builder::new()
            .name("export-zip".into())
            .spawn(move || {
                let r = zip_export_cancellable(&report, &zip, &stop).map_err(|e| e.to_string());
                let _ = worker.set(r);
            });
        let thread = match thread {
            Ok(t) => Some(t),
            Err(e) => {
                let _ = slot.set(Err(format!("cannot start zipping: {e}")));
                None
            }
        };
        ZipJob {
            folder,
            path,
            reported: false,
            updating: false,
            slot,
            cancel,
            thread,
        }
    }

    /// The result once zipping has finished.
    pub fn result(&self) -> Option<&Result<ZipReport, String>> {
        self.slot.get()
    }

    /// Still zipping.
    pub fn running(&self) -> bool {
        self.result().is_none()
    }

    /// Still zipping the export folder `dir`?
    pub fn busy_with(&self, dir: &Path) -> bool {
        self.running() && same_dir(&self.folder, dir)
    }

    /// Waits for the thread (tests).
    #[cfg(test)]
    pub fn wait(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    /// A job that never finishes (tests).
    #[cfg(test)]
    pub fn pending(folder: PathBuf, path: PathBuf) -> ZipJob {
        ZipJob {
            folder,
            path,
            reported: false,
            updating: false,
            slot: Arc::new(OnceLock::new()),
            cancel: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }
}

impl Drop for ZipJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Drops a zip job that has finished (and was reported): after a new
/// export its zip describes the old files, and the result page must offer
/// "Create .zip" again instead of showing it as made. A running job (for
/// another folder: exporting into its own folder waits) stays.
pub fn forget_finished_zip(job: &mut Option<ZipJob>) {
    if job.as_ref().is_some_and(|j| !j.running()) {
        *job = None;
    }
}

/// After an export: when the zip of an earlier export is next to the
/// folder, zips the new files over it (on the background thread), so the
/// file people send is never the old game. Returns whether it started.
pub fn start_zip_update(ui: &mut UiState, outcome: Option<&ExportOutcome>) -> bool {
    let Some(o) = outcome else {
        return false;
    };
    if !o.zip_path.is_file() || ui.export_zip.as_ref().is_some_and(ZipJob::running) {
        return false;
    }
    let mut job = ZipJob::start(o.report.clone(), o.folder.clone(), o.zip_path.clone());
    job.updating = true;
    ui.export_zip = Some(job);
    true
}

/// Do `a` and `b` name the same folder (typed relative or absolute,
/// with or without a trailing separator)?
fn same_dir(a: &Path, b: &Path) -> bool {
    let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    abs(a).components().eq(abs(b).components())
}

/// What to tell people about sharing an export.
pub fn share_text(report: &ExportReport, zip: &Path) -> String {
    let zip_name = zip
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match report.target {
        ExportTarget::MacOs => format!(
            "To share the game, send your friends one file: \"Create .zip\" packs the app into {zip_name}. They unzip it and open the app."
        ),
        t => {
            let name = |p: &Path| {
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            let exe = name(&report.executable);
            let packed = match &report.native_scripts {
                Some(n) => format!(
                    "{exe}, its assets ({}) and its compiled scripts ({})",
                    name(&report.bundle),
                    name(&n.library)
                ),
                None => format!("{exe} and its assets ({})", name(&report.bundle)),
            };
            format!(
                "To share the game, send your friends one file: \"Create .zip\" packs {packed} into {zip_name}. They unzip it on {} and start {exe}.",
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
            summary: export_summary_at(report, &widgets::short_path(&report.package)),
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
            butler: None,
            itch_project: String::new(),
            itch_key: SecretText::default(),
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

    /// The output folder is being zipped by `zip`: exporting into it now
    /// would rewrite the files the zip is reading.
    pub fn waits_for_zip(&self, zip: Option<&ZipJob>) -> bool {
        zip.is_some_and(|z| z.busy_with(Path::new(self.out_dir.trim())))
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

/// A warning whose technical part ([`ember_runtime::build_info::DEVELOPER_DETAILS`]) is
/// folded away under "Details for developers".
fn warning_with_details(u: &mut Ui, text: &str, salt: (&str, usize)) {
    let (plain, details) = ember_runtime::build_info::split_details(text);
    warning_line(u, plain);
    if let Some(details) = details {
        u.indent(salt, |u| {
            egui::CollapsingHeader::new(
                RichText::new("Details for developers").color(PALETTE.text_dim),
            )
            .id_salt(salt)
            .default_open(false)
            .show(u, |u| rich_line(u, details));
        });
    }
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
    /// Open File → Project Settings (the Escape menu choice).
    ProjectSettings,
    OpenFolder,
    Play,
    Zip,
    ShowZip,
    /// Upload the export to itch.io with butler.
    UploadItch(String),
    /// Save the pasted itch.io API key in the project.
    SaveItchKey(String),
    /// Forget the project's itch.io API key.
    ForgetItchKey,
    Close,
}

/// What the itch.io part of the result page asked for.
enum ItchAction {
    Upload(String),
    SaveKey(String),
    ForgetKey,
}

/// Draws the result page; returns whether the dialog stays open.
fn show_result(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    outcome: &mut ExportOutcome,
) -> bool {
    let typing = ctx.memory(|m| m.focused().is_some());
    if outcome.butler.is_none() {
        // Looked for once per result page (one quick local command).
        outcome.butler = Some(core.itch_status());
        let dir = core.project_dir.display().to_string();
        outcome.itch_project = ui
            .prefs
            .itch_projects
            .get(&dir)
            .cloned()
            .unwrap_or_default();
    }
    let zip_state = ui
        .export_zip
        .as_ref()
        .filter(|j| j.path == outcome.zip_path)
        .map(|j| j.result().cloned());
    let updating = ui
        .export_zip
        .as_ref()
        .is_some_and(|j| j.path == outcome.zip_path && j.updating);
    // Another export's zip is still running: one at a time.
    let other_zip = zip_state.is_none() && ui.export_zip.as_ref().is_some_and(ZipJob::running);
    let (action, esc) = modal(
        ctx,
        "export-done",
        "Game Exported",
        icons::CHECK_CIRCLE,
        520.0,
        |u| {
            u.label(RichText::new(&outcome.summary).color(PALETTE.success))
                .on_hover_text(outcome.report.package.display().to_string());
            u.add_space(4.0);
            for line in &outcome.info {
                u.horizontal_top(|u| {
                    u.label(RichText::new(icons::INFO).color(PALETTE.accent));
                    rich_line(u, line);
                });
            }
            let mut settings = false;
            if !outcome.info.is_empty()
                && u.small_button(format!("{}  Project Settings…", icons::GEAR))
                    .on_hover_text("Choose what Escape does in the exported game")
                    .clicked()
            {
                settings = true;
            }
            for (i, note) in outcome.notes.iter().enumerate() {
                warning_with_details(u, note, ("export-note", i));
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
                        let text = if updating {
                            format!(
                                "Updating {} to this export (it held the previous one)…",
                                widgets::short_path(&outcome.zip_path)
                            )
                        } else {
                            "Creating the zip…".to_string()
                        };
                        u.label(RichText::new(text).color(PALETTE.text_dim));
                    });
                }
                Some(Some(Ok(z))) => {
                    u.label(
                        RichText::new(format!(
                            "{}  {} {} ({})",
                            icons::CHECK_CIRCLE,
                            if updating {
                                "Updated the zip of the earlier export:"
                            } else {
                                "Created"
                            },
                            widgets::short_path(&z.path),
                            format_size(z.bytes)
                        ))
                        .color(PALETTE.success),
                    )
                    .on_hover_text(z.path.display().to_string());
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
            let mut action = settings.then_some(ResultAction::ProjectSettings);
            match itch_section(u, outcome, core.itch_push.as_ref()) {
                Some(ItchAction::Upload(project)) => {
                    action = Some(ResultAction::UploadItch(project));
                }
                Some(ItchAction::SaveKey(key)) => action = Some(ResultAction::SaveItchKey(key)),
                Some(ItchAction::ForgetKey) => action = Some(ResultAction::ForgetItchKey),
                None => {}
            }
            u.add_space(10.0);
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
                        let hover = if other_zip {
                            "Another zip is still being made".to_string()
                        } else {
                            format!("Zip the game into {}", outcome.zip_path.display())
                        };
                        if u.add_enabled_ui(!other_zip, |u| {
                            widgets::icon_text_button(u, icons::PACKAGE, "Create .zip")
                        })
                        .inner
                        .on_hover_text(hover)
                        .on_disabled_hover_text("Another zip is still being made")
                        .clicked()
                        {
                            action = Some(ResultAction::Zip);
                        }
                    }
                }
                u.with_layout(egui::Layout::right_to_left(egui::Align::Min), |u| {
                    if widgets::primary_button(u, "Done")
                        .on_hover_text("Close this page (Enter)")
                        .clicked()
                    {
                        action = Some(ResultAction::Close);
                    }
                });
            });
            // Enter closes the page, except the Enter that ends typing in
            // the itch.io field.
            if !typing && action.is_none() && u.input(|i| i.key_pressed(egui::Key::Enter)) {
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
            ui.export_zip = Some(ZipJob::start(
                outcome.report.clone(),
                outcome.folder.clone(),
                outcome.zip_path.clone(),
            ));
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
        Some(ResultAction::UploadItch(project)) => {
            let dir = core.project_dir.display().to_string();
            ui.prefs.itch_projects.insert(dir, project.clone());
            ui.prefs_dirty = true;
            let folder = outcome.folder.clone();
            let status = outcome.butler.clone();
            match core.start_itch_push(&folder, &project, outcome.report.target, status.as_ref()) {
                Ok(job) => {
                    let msg = format!("Uploading to itch.io ({})…", job.destination);
                    ui.status(msg);
                }
                Err(e) => ui.error(format!("Cannot upload to itch.io: {e}")),
            }
            true
        }
        Some(ResultAction::SaveItchKey(key)) => {
            match core.set_itch_key(Some(&key)) {
                Ok(()) => {
                    outcome.itch_key = SecretText::default();
                    outcome.butler = Some(core.itch_status());
                    ui.status("Saved the itch.io API key for this project");
                }
                Err(e) => ui.error(format!("Cannot save the API key: {e}")),
            }
            true
        }
        Some(ResultAction::ForgetItchKey) => {
            match core.set_itch_key(None) {
                Ok(()) => {
                    outcome.butler = Some(core.itch_status());
                    ui.status("Forgot the project's itch.io API key");
                }
                Err(e) => ui.error(format!("Cannot forget the API key: {e}")),
            }
            true
        }
        Some(ResultAction::Close) => false,
        Some(ResultAction::ProjectSettings) => {
            ui.pending_dialog = Some(Dialog::ProjectSettings(Box::new(
                super::project_settings_ui::ProjectSettingsDraft::new(core.project_settings()),
            )));
            false
        }
        None => !esc,
    }
}

/// The "Upload to itch.io" part of the result page: what to do first, or
/// the project field and the Upload button with the upload's progress.
/// Returns the project to upload to when Upload was clicked.
fn itch_section(
    u: &mut Ui,
    outcome: &mut ExportOutcome,
    job: Option<&crate::core::itch::PushJob>,
) -> Option<ItchAction> {
    let butler = outcome.butler.clone()?;
    u.add_space(6.0);
    u.horizontal_top(|u| {
        u.label(RichText::new(icons::GLOBE_HEMISPHERE_WEST).color(PALETTE.accent));
        rich_line(
            u,
            "To put it online, upload the zip on your game's page at itch.io (Upload new project, Kind: Downloadable).",
        );
    });
    if let Some(advice) = butler.advice() {
        u.horizontal_top(|u| {
            u.label(RichText::new(icons::INFO).color(PALETTE.text_dim));
            rich_line(u, &advice);
        });
        butler.path.as_ref()?;
        // Installed, no login: paste an API key here instead of a terminal.
        let mut save = None;
        u.horizontal(|u| {
            u.label("API key");
            let edit = u.add(
                egui::TextEdit::singleline(&mut outcome.itch_key.0)
                    .password(true)
                    .hint_text("paste your itch.io API key")
                    .desired_width(220.0),
            );
            let checked = crate::core::itch::check_key(&outcome.itch_key.0);
            let entered = edit.lost_focus() && u.input(|i| i.key_pressed(egui::Key::Enter));
            let tip = match &checked {
                Ok(_) => "Kept in this project (.ember/itch_api_key, readable by you only and kept out of version control and exports)".to_string(),
                Err(e) => e.clone(),
            };
            let clicked = u
                .add_enabled(checked.is_ok(), egui::Button::new("Save key"))
                .on_hover_text(tip.clone())
                .on_disabled_hover_text(tip)
                .clicked();
            if (clicked || entered)
                && let Ok(key) = checked
            {
                save = Some(ItchAction::SaveKey(key));
            }
            u.hyperlink_to("Get a key", "https://itch.io/user/settings/api-keys")
                .on_hover_text("itch.io → Settings → API keys → Generate new API key");
        });
        return save;
    }
    let mut forget = false;
    if butler.project_key {
        u.horizontal(|u| {
            u.label(
                RichText::new(format!(
                    "{}  Uploads use the API key saved in this project",
                    icons::KEY
                ))
                .color(PALETTE.text_dim)
                .small(),
            );
            forget = u
                .small_button("Forget key")
                .on_hover_text("Delete the saved key (.ember/itch_api_key)")
                .clicked();
        });
    }
    if forget {
        return Some(ItchAction::ForgetKey);
    }
    let mine = job.filter(|j| same_dir(&j.folder, &outcome.folder));
    let busy = job.is_some_and(|j| j.result().is_none());
    let checked = crate::core::itch::check_project(&outcome.itch_project);
    let mut upload = None;
    u.horizontal(|u| {
        u.label("itch.io project");
        u.add(
            egui::TextEdit::singleline(&mut outcome.itch_project)
                .hint_text("your-name/your-game")
                .desired_width(200.0),
        );
        let channel = crate::core::itch::channel(outcome.report.target);
        let tip = match &checked {
            Ok(p) => format!("butler push {} {p}:{channel}", outcome.folder.display()),
            Err(e) => e.clone(),
        };
        if u.add_enabled(
            checked.is_ok() && !busy,
            egui::Button::new(format!("{}  Upload to itch.io", icons::CLOUD)),
        )
        .on_hover_text(tip.clone())
        .on_disabled_hover_text(if busy {
            "An upload is running".to_string()
        } else {
            tip
        })
        .clicked()
        {
            upload = checked.clone().ok();
        }
    });
    match mine.map(|j| (j.result(), j.progress(), j.fraction(), &j.destination)) {
        Some((None, progress, fraction, dest)) => {
            u.horizontal(|u| {
                u.spinner();
                u.label(RichText::new(format!("Uploading to {dest}…")).color(PALETTE.text_dim));
            });
            if let Some(f) = fraction {
                u.add(
                    egui::ProgressBar::new(f)
                        .show_percentage()
                        .desired_width(u.available_width().min(360.0)),
                );
            } else if let Some(line) = progress {
                u.label(RichText::new(line).color(PALETTE.text_faint).small());
            }
            u.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        Some((Some(Ok(())), _, _, dest)) => {
            u.label(
                RichText::new(format!("{}  Uploaded to {dest}", icons::CHECK_CIRCLE))
                    .color(PALETTE.success),
            );
        }
        Some((Some(Err(e)), _, _, _)) => {
            u.label(
                RichText::new(format!("{}  Upload failed: {e}", icons::WARNING_CIRCLE))
                    .color(PALETTE.error),
            );
        }
        None => {}
    }
    upload.map(ItchAction::Upload)
}

/// Tells the console and the status bar when an itch.io upload finished
/// (once), with the result page open or not.
pub fn poll_itch(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let Some(job) = &mut core.itch_push else {
        return;
    };
    let Some(result) = job.result().cloned() else {
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        return;
    };
    if job.reported {
        return;
    }
    job.reported = true;
    let dest = job.destination.clone();
    match result {
        Ok(()) => {
            let msg = format!("Uploaded the game to itch.io ({dest})");
            core.log.info("editor", msg.clone());
            ui.status(msg);
        }
        Err(e) => {
            core.log
                .warn("export", format!("itch.io upload to {dest} failed: {e}"));
            ui.error(format!("The itch.io upload failed: {e}"));
        }
    }
}

/// Follows the zip job every frame, with the result page open or not:
/// repaints while it runs and tells the console and the status bar when it
/// has finished (once).
pub fn poll_zip(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    let Some(job) = &mut ui.export_zip else {
        return;
    };
    let Some(result) = job.result().cloned() else {
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
        return;
    };
    if job.reported {
        return;
    }
    job.reported = true;
    match result {
        Ok(z) => {
            let msg = format!(
                "{} {} ({}); send this file to share the game",
                if job.updating {
                    "Updated the zip of the earlier export,"
                } else {
                    "Created"
                },
                widgets::short_path(&z.path),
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
}

/// Draws the dialog and runs the export when confirmed.
pub fn show(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState, mut d: ExportDialog) {
    if let Some(outcome) = &mut d.result {
        if show_result(ctx, core, ui, outcome) {
            ui.dialog = Some(Dialog::Export(Box::new(d)));
        } else {
            // The result page can hand over to Project Settings.
            ui.dialog = ui.pending_dialog.take();
        }
        return;
    }
    d.poll_toolchain();
    if d.checking_tools() {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    let mut copy = None;
    let zip_busy = d.waits_for_zip(ui.export_zip.as_ref());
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
                    RichText::new(format!(
                        "{}  Ships {}",
                        icons::CHECK_CIRCLE,
                        widgets::short_path(p)
                    ))
                    .color(PALETTE.success)
                    .small(),
                )
                .on_hover_text(p.display().to_string());
                if let Some(summary) = d.player_summary() {
                    widgets::hint(u, &summary);
                }
                for (i, warning) in d.warnings().iter().enumerate() {
                    warning_with_details(u, warning, ("export-warning", i));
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
                // What it means, for someone who downloaded the editor; the build steps
                // are for people who build Ember themselves.
                rich_line(u, &g.advice);
                egui::CollapsingHeader::new(
                    RichText::new("Details for developers").color(PALETTE.text_dim),
                )
                .id_salt(("export-guidance", d.target.name()))
                .default_open(false)
                .show(u, |u| {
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
                });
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
        if zip_busy {
            u.horizontal(|u| {
                u.spinner();
                u.label(
                    RichText::new(
                        "This folder is being zipped; export into it once the zip is done.",
                    )
                    .color(PALETTE.text_dim)
                    .small(),
                );
            });
        }
        if let Some(error) = &d.error {
            u.add_space(4.0);
            u.label(
                RichText::new(format!("{}  {error}", icons::WARNING_CIRCLE))
                    .color(PALETTE.error)
                    .small(),
            );
        }
        buttons(u, "Export", d.can_export() && !zip_busy)
    });
    if let Some(cmd) = copy {
        ctx.copy_text(cmd);
        ui.toast(ember_runtime::LogLevel::Info, "Build command copied");
    }
    if cancel || esc {
        ui.dialog = None;
        return;
    }
    if !ok || zip_busy || d.waits_for_zip(ui.export_zip.as_ref()) {
        ui.dialog = Some(Dialog::Export(Box::new(d)));
        return;
    }
    if d.remember(&mut ui.prefs) {
        ui.prefs_dirty = true;
    }
    if let Some(player) = d.status.player.clone() {
        match core.export(Path::new(d.out_dir.trim()), &player, d.target, true) {
            Ok(report) => {
                ui.status(export_summary_at(
                    &report,
                    &widgets::short_path(&report.package),
                ));
                d.finish(&report);
                forget_finished_zip(&mut ui.export_zip);
                start_zip_update(ui, d.result.as_ref());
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
        // A target this computer cannot build for (on a Mac, macOS players
        // are built right here).
        let target = if ExportTarget::host() == Some(ExportTarget::MacOs) {
            ExportTarget::Linux
        } else {
            ExportTarget::MacOs
        };
        let mut d = ExportDialog::with_toolchain("out".into(), &Prefs::default(), no_tools());
        d.set_target(target, &Prefs::default());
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
        assert!(g.summary.contains(target.label()), "{}", g.summary);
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
            baked_models: 0,
            baked_textures: 0,
            bundle_bytes: 2 << 20,
            executable_bytes: 30 << 20,
            signed: false,
            notes: vec!["a note".into()],
            identifier_assigned: Some("space-game".into()),
            escape: "Escape opens the built-in pause menu.".into(),
            native_scripts: None,
            icon: String::new(),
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
        assert!(r.summary.contains("/out/game"), "{}", r.summary);
        // A giant folder path loses its middle on the page (the label's
        // tooltip has all of it).
        let deep: PathBuf = std::iter::once("/home".to_string())
            .chain((0..12).map(|i| format!("folder-number-{i}")))
            .chain(["game-build".to_string(), "windows".to_string()])
            .collect();
        let long = ExportOutcome::from_report(&report(ExportTarget::Windows, &deep), &deep);
        assert!(
            long.summary.contains('…') && long.summary.contains("game-build"),
            "{}",
            long.summary
        );
        assert!(
            !long.summary.contains("folder-number-5"),
            "{}",
            long.summary
        );
        // The new save name is the console's business, not the page's.
        assert_eq!(r.info.len(), 1, "{:?}", r.info);
        assert!(r.info[0].contains("pause menu"), "{:?}", r.info);
        assert_eq!(r.notes, vec!["a note".to_string()]);
        // A folder typed by hand keeps the zip inside it.
        assert_eq!(
            r.zip_path,
            PathBuf::from("/out/game/space-game-windows.zip")
        );
        // The page describes what the zip holds: the game and its .pak.
        assert!(
            r.share.contains("one file")
                && r.share
                    .contains("space-game.exe and its assets (space-game.pak)")
                && r.share.contains("space-game-windows.zip")
                && !r.share.contains("folder"),
            "{}",
            r.share
        );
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
        let mut job = ZipJob::start(r.clone(), out.clone(), outcome.zip_path.clone());
        job.wait();
        let z = job.result().cloned().unwrap().unwrap();
        assert_eq!(z.files, 2);
        assert!(outcome.zip_path.is_file());
        assert!(!job.running() && !job.busy_with(&out));
        // A failure comes back as a message.
        std::fs::remove_file(&r.bundle).unwrap();
        let mut job = ZipJob::start(r, out, dir.path().join("x.zip"));
        job.wait();
        let err = job.result().cloned().unwrap();
        assert!(err.unwrap_err().contains("space-game.pak"));
        let mac = ExportReport {
            package: PathBuf::from("/out/game/space-game.app"),
            ..report(ExportTarget::MacOs, Path::new("/out/game"))
        };
        let text = share_text(&mac, Path::new("/out/space-game-macos.zip"));
        assert!(text.contains("open the app"), "{text}");
    }

    /// Re-exporting next to a zip of the earlier export re-zips it, so the
    /// file people send is never the old game; without a zip, none is made.
    #[test]
    fn a_new_export_brings_the_earlier_zip_up_to_date() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("linux");
        std::fs::create_dir_all(&out).unwrap();
        let mut r = report(ExportTarget::Linux, &out);
        r.executable = out.join("space-game");
        std::fs::write(&r.executable, b"old player").unwrap();
        std::fs::write(&r.bundle, b"old assets").unwrap();
        let outcome = ExportOutcome::from_report(&r, &out);
        let mut ui = UiState::default();
        // No zip yet: nothing is zipped unasked.
        assert!(!start_zip_update(&mut ui, Some(&outcome)));
        assert!(ui.export_zip.is_none());
        let mut first = ZipJob::start(r.clone(), out.clone(), outcome.zip_path.clone());
        first.wait();
        let old_len = std::fs::metadata(&outcome.zip_path).unwrap().len();
        // The game is exported again, bigger.
        std::fs::write(&r.bundle, vec![7u8; 4096]).unwrap();
        assert_eq!(
            EditorCore::existing_zip(&r, &out),
            Some(outcome.zip_path.clone())
        );
        assert!(start_zip_update(&mut ui, Some(&outcome)));
        let job = ui.export_zip.as_mut().unwrap();
        assert!(job.updating);
        job.wait();
        let z = job.result().cloned().unwrap().unwrap();
        assert_eq!(z.path, outcome.zip_path);
        let new_len = std::fs::metadata(&outcome.zip_path).unwrap().len();
        assert!(new_len > old_len, "{old_len} -> {new_len}");
        let ctx = egui::Context::default();
        let dir2 = tempfile::tempdir().unwrap();
        let mut core = EditorCore::open(dir2.path(), true).unwrap();
        poll_zip(&ctx, &mut core, &mut ui);
        let status = ui.status.as_ref().map(|s| s.0.clone()).unwrap_or_default();
        assert!(status.contains("Updated the zip"), "{status}");
    }

    #[test]
    fn exporting_waits_while_its_folder_is_zipped() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("game-build/linux");
        let mut d = ExportDialog::with_toolchain(
            dir.path().join("game-build").display().to_string(),
            &Prefs::default(),
            no_tools(),
        );
        d.out_dir = out.display().to_string();
        let job = ZipJob::pending(out.clone(), dir.path().join("game-build/g-linux.zip"));
        assert!(job.running());
        assert!(d.waits_for_zip(Some(&job)));
        // The same folder typed differently is the same folder.
        d.out_dir = format!("{}/", out.display());
        assert!(d.waits_for_zip(Some(&job)));
        // Another folder, no job, or a finished job: no waiting.
        d.out_dir = dir.path().join("game-build/windows").display().to_string();
        assert!(!d.waits_for_zip(Some(&job)));
        assert!(!d.waits_for_zip(None));
        let mut done = ZipJob::start(
            report(ExportTarget::Linux, &out),
            out.clone(),
            dir.path().join("x.zip"),
        );
        done.wait();
        d.out_dir = out.display().to_string();
        assert!(!d.waits_for_zip(Some(&done)));
        // A new export forgets the finished zip (it holds the old files)
        // but never a running one.
        let mut slot = Some(done);
        forget_finished_zip(&mut slot);
        assert!(slot.is_none());
        let mut slot = Some(job);
        forget_finished_zip(&mut slot);
        assert!(slot.is_some());
    }

    #[test]
    fn the_share_text_names_every_file_the_zip_packs() {
        let out = Path::new("/out/game");
        let mut r = report(ExportTarget::Windows, out);
        let text = share_text(&r, Path::new("/out/space-game-windows.zip"));
        assert!(
            text.contains("space-game.exe and its assets (space-game.pak)"),
            "{text}"
        );
        r.native_scripts = Some(ember_runtime::export_scripts::NativeScripts {
            library: out.join("space-game_scripts.dll"),
            modules: 3,
            functions: 12,
            bytes: 1 << 20,
        });
        let text = share_text(&r, Path::new("/out/space-game-windows.zip"));
        for file in [
            "space-game.exe",
            "space-game.pak",
            "space-game_scripts.dll",
            "space-game-windows.zip",
        ] {
            assert!(text.contains(file), "{file} missing: {text}");
        }
    }

    #[test]
    fn done_closes_the_result_page() {
        let mut h = crate::gui::harness::Harness::new();
        let mut d = ExportDialog::with_toolchain("/out".into(), &Prefs::default(), no_tools());
        d.finish(&report(ExportTarget::Windows, Path::new("/out/game")));
        h.ui.dialog = Some(Dialog::Export(Box::new(d)));
        h.idle();
        h.idle();
        assert!(h.find("Game Exported").is_some(), "{:?}", h.texts());
        let done = h.find("Done").expect("a Done button");
        h.click(done.center());
        h.idle();
        assert!(h.ui.dialog.is_none(), "Done closes the page");
        // Enter closes it as well.
        let mut d = ExportDialog::with_toolchain("/out".into(), &Prefs::default(), no_tools());
        d.finish(&report(ExportTarget::Windows, Path::new("/out/game")));
        h.ui.dialog = Some(Dialog::Export(Box::new(d)));
        h.idle();
        h.key(egui::Key::Enter, egui::Modifiers::NONE);
        h.idle();
        assert!(h.ui.dialog.is_none(), "Enter closes the page");
    }

    #[cfg(unix)]
    #[test]
    fn the_result_page_uploads_to_itch_with_butler_when_it_is_ready() {
        use crate::core::itch::ButlerStatus;
        use std::os::unix::fs::PermissionsExt;
        let mut h = crate::gui::harness::Harness::new();
        let dir = tempfile::tempdir().unwrap();
        let butler = dir.path().join("butler");
        std::fs::write(&butler, "#!/bin/sh\necho \"pushed $3\"\n").unwrap();
        std::fs::set_permissions(&butler, std::fs::Permissions::from_mode(0o755)).unwrap();
        let open = |h: &mut crate::gui::harness::Harness, status: ButlerStatus| {
            let mut d = ExportDialog::with_toolchain("/out".into(), &Prefs::default(), no_tools());
            d.out_dir = dir.path().display().to_string();
            d.finish(&report(ExportTarget::Windows, dir.path()));
            d.result.as_mut().unwrap().butler = Some(status);
            h.ui.dialog = Some(Dialog::Export(Box::new(d)));
            h.idle();
            h.idle();
        };
        // Not installed: what to do instead.
        open(
            &mut h,
            ButlerStatus {
                path: None,
                version: None,
                logged_in: false,
                project_key: false,
            },
        );
        assert!(h.find_containing("install butler").is_some());
        assert!(h.find_containing("Upload to itch.io").is_none());
        // Installed without a login: paste an API key on the page.
        open(
            &mut h,
            ButlerStatus {
                path: Some(butler.clone()),
                version: Some("v15".into()),
                logged_in: false,
                project_key: false,
            },
        );
        assert!(h.find_containing("Upload to itch.io").is_none());
        let field = h
            .find_containing("paste your itch.io API key")
            .unwrap()
            .center();
        h.click(field);
        h.type_text("secret-key-123");
        h.idle();
        let save = h.find_containing("Save key").unwrap().center();
        h.click(save);
        h.idle();
        h.idle();
        assert_eq!(
            crate::core::itch::saved_key(&h.core.project_dir).as_deref(),
            Some("secret-key-123")
        );
        let Some(Dialog::Export(d)) = &h.ui.dialog else {
            panic!("the page stays open");
        };
        let outcome = d.result.as_ref().unwrap();
        assert!(outcome.itch_key.0.is_empty(), "the field is cleared");
        assert!(
            !format!("{outcome:?}").contains("secret-key"),
            "never in debug output"
        );
        assert!(
            !h.core
                .log
                .entries()
                .any(|e| e.message.contains("secret-key")),
            "never logged"
        );
        // Ready: type the project, upload.
        open(
            &mut h,
            ButlerStatus {
                path: Some(butler.clone()),
                version: Some("v15".into()),
                logged_in: true,
                project_key: true,
            },
        );
        assert!(h.find_containing("Forget key").is_some());
        let field = h.find_containing("your-name/your-game").unwrap().center();
        h.click(field);
        h.type_text("Slime/Quest");
        h.key(egui::Key::Enter, egui::Modifiers::NONE);
        h.idle();
        assert!(
            h.ui.dialog.is_some(),
            "Enter in the field keeps the page open"
        );
        let upload = h.find_containing("Upload to itch.io").unwrap().center();
        h.click(upload);
        h.idle();
        let start = std::time::Instant::now();
        while h.core.itch_push.as_ref().unwrap().result().is_none() {
            assert!(start.elapsed().as_secs() < 30);
            std::thread::yield_now();
        }
        h.idle();
        h.idle();
        assert_eq!(
            h.core.itch_push.as_ref().unwrap().destination,
            "slime/quest:windows"
        );
        assert!(
            h.find_containing("Uploaded to slime/quest:windows")
                .is_some()
        );
        let key = h.core.project_dir.display().to_string();
        assert_eq!(
            h.ui.prefs.itch_projects.get(&key).map(String::as_str),
            Some("slime/quest")
        );
    }

    #[test]
    fn a_zip_is_reported_after_the_page_closed() {
        let mut h = crate::gui::harness::Harness::new();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("linux");
        std::fs::create_dir_all(&out).unwrap();
        let mut r = report(ExportTarget::Linux, &out);
        r.executable = out.join("space-game");
        std::fs::write(&r.executable, b"player").unwrap();
        std::fs::write(&r.bundle, b"assets").unwrap();
        let zip = dir.path().join("space-game-linux.zip");
        let mut job = ZipJob::start(r, out, zip.clone());
        job.wait();
        h.ui.export_zip = Some(job);
        // No dialog open: the editor still tells the user, once.
        assert!(h.ui.dialog.is_none());
        h.idle();
        let status = h.ui.status.clone().unwrap();
        assert!(
            !status.1 && status.0.contains("space-game-linux.zip"),
            "{status:?}"
        );
        assert!(h.ui.export_zip.as_ref().unwrap().reported);
        let logged = |h: &crate::gui::harness::Harness| {
            h.core
                .log
                .entries()
                .filter(|e| e.message.contains("space-game-linux.zip"))
                .count()
        };
        assert_eq!(logged(&h), 1);
        h.idle();
        assert_eq!(logged(&h), 1, "reported once");
    }

    #[test]
    fn dropping_a_zip_job_cancels_it_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("linux");
        std::fs::create_dir_all(&out).unwrap();
        let mut r = report(ExportTarget::Linux, &out);
        r.executable = out.join("space-game");
        // Big enough to still be zipping when dropped most of the time.
        let noise: Vec<u8> = (0..24u32 << 20)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        std::fs::write(&r.executable, &noise).unwrap();
        std::fs::write(&r.bundle, b"assets").unwrap();
        let zip = dir.path().join("g.zip");
        let job = ZipJob::start(r, out, zip.clone());
        drop(job);
        // Either finished before the drop or cancelled: never half a zip
        // or a temporary file.
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().all(|n| n == "linux" || n == "g.zip"),
            "{names:?}"
        );
        if zip.exists() {
            assert!(std::fs::metadata(&zip).unwrap().len() > 1000);
        }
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
