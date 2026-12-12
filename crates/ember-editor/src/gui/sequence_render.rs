//! File → Render Sequence…: renders a sequence of the edited scene to numbered PNG frames
//! (and, when ffmpeg is installed, an MP4) through the movie writer, like Unreal's Movie
//! Render Queue.
//!
//! The dialog picks the sequence, the folder, the size and the frame rate. The render runs
//! on a worker thread ([`RenderTask`]) with its own GPU device and a copy of the scene (its
//! unsaved edits included), so the editor stays responsive; a small window shows the
//! progress with a Cancel button, and the finished folder (or video) can be opened.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;

use egui::RichText;

use super::icons;
use super::state::{Dialog, UiState};
use super::theme::PALETTE;
use super::widgets::{self, row};
use crate::core::{EditorCore, SequenceRenderReport};

/// The render dialog's fields.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderDialog {
    /// The sequence to render.
    pub sequence: String,
    /// Output folder (absolute or relative to the project).
    pub out_dir: String,
    /// Frame width.
    pub width: u32,
    /// Frame height.
    pub height: u32,
    /// Frames per second (0: the sequence's own rate).
    pub fps: u32,
    /// Also encode `movie.mp4` with ffmpeg.
    pub encode: bool,
    /// Why the last start failed.
    pub error: Option<String>,
}

impl RenderDialog {
    /// The dialog for the timeline shown last (else the first sequence of the project),
    /// at the project's window size.
    #[must_use]
    pub fn new(core: &EditorCore, ui: &UiState) -> Self {
        let sequence = ui
            .active_sequence
            .clone()
            .or_else(|| {
                ui.assets
                    .files
                    .iter()
                    .find(|f| ember_runtime::core::sequence::is_sequence_path(f))
                    .cloned()
            })
            .unwrap_or_default();
        let mut d = Self {
            out_dir: String::new(),
            sequence,
            width: core.manifest.window.width.max(1),
            height: core.manifest.window.height.max(1),
            fps: 0,
            encode: true,
            error: None,
        };
        d.out_dir = default_out_dir(core, &d.sequence);
        d
    }
}

/// `renders/<sequence name>` in the project.
fn default_out_dir(core: &EditorCore, sequence: &str) -> String {
    let stem = sequence
        .rsplit('/')
        .next()
        .unwrap_or(sequence)
        .trim_end_matches(ember_runtime::core::sequence::SEQUENCE_EXTENSION);
    let stem = if stem.is_empty() { "sequence" } else { stem };
    core.project_dir
        .join("renders")
        .join(stem)
        .display()
        .to_string()
}

/// A render running on a worker thread.
#[derive(Debug)]
pub struct RenderTask {
    /// The sequence being rendered.
    pub sequence: String,
    /// Frames the render will write at most.
    pub total: u32,
    written: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    result: mpsc::Receiver<Result<SequenceRenderReport, String>>,
    thread: Option<JoinHandle<()>>,
    /// The finished result, shown until dismissed.
    pub done: Option<Result<SequenceRenderReport, String>>,
}

impl RenderTask {
    /// Frames written so far.
    #[must_use]
    pub fn written(&self) -> u32 {
        self.written.load(Ordering::Relaxed)
    }

    /// Asks the render to stop after the current frame (the frames written stay).
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Collects the result when the render finished.
    pub fn poll(&mut self) {
        if self.done.is_some() {
            return;
        }
        match self.result.try_recv() {
            Ok(r) => {
                self.done = Some(r);
                if let Some(t) = self.thread.take() {
                    let _ = t.join();
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.done = Some(Err("the render stopped unexpectedly".into()));
                self.thread = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    /// Waits for the render to finish (tests and shutdown).
    pub fn wait(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.poll();
    }
}

/// Starts rendering `d` on a worker thread.
///
/// # Errors
/// Why the render cannot start (an unreadable sequence, a bad size or rate).
pub fn start(core: &EditorCore, d: &RenderDialog) -> Result<RenderTask, String> {
    let seq = core.read_sequence(&d.sequence).map_err(|e| e.to_string())?;
    let fps = if d.fps == 0 {
        seq.frame_rate.round().max(1.0) as u32
    } else {
        d.fps
    };
    if d.out_dir.trim().is_empty() {
        // Joined to the project it would write frames into the project's root.
        return Err("choose a folder for the frames".into());
    }
    let out = std::path::PathBuf::from(d.out_dir.trim());
    let out = if out.is_relative() {
        core.project_dir.join(out)
    } else {
        out
    };
    let job = core
        .sequence_render_job(&d.sequence, out, (d.width, d.height), fps, d.encode)
        .map_err(|e| e.to_string())?;
    let total = job.settings.frames;
    let written = Arc::new(AtomicU32::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let (w, c) = (written.clone(), cancel.clone());
    let thread = std::thread::Builder::new()
        .name("sequence-render".into())
        .spawn(move || {
            let r = job.run(&mut |n| {
                w.store(n, Ordering::Relaxed);
                !c.load(Ordering::Relaxed)
            });
            let _ = tx.send(r);
        })
        .map_err(|e| format!("could not start the render: {e}"))?;
    Ok(RenderTask {
        sequence: d.sequence.clone(),
        total,
        written,
        cancel,
        result: rx,
        thread: Some(thread),
        done: None,
    })
}

/// Draws the render dialog. Returns whether it stays open.
pub fn dialog(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    d: &mut RenderDialog,
) -> bool {
    let sequences: Vec<String> = ui
        .assets
        .files
        .iter()
        .filter(|f| ember_runtime::core::sequence::is_sequence_path(f))
        .cloned()
        .collect();
    let busy = ui
        .sequence_render
        .as_ref()
        .is_some_and(|t| t.done.is_none());
    let ((ok, cancel), esc) = super::dialogs::modal(
        ctx,
        "render_sequence",
        "Render Sequence",
        icons::RECORD,
        460.0,
        |u| {
            if sequences.is_empty() {
                widgets::hint(
                    u,
                    "The project has no sequences yet: make one with File → New Sequence…",
                );
            } else {
                let mut i = sequences
                    .iter()
                    .position(|s| *s == d.sequence)
                    .unwrap_or(usize::MAX);
                let mut names: Vec<&str> = sequences.iter().map(String::as_str).collect();
                if i == usize::MAX {
                    names.push(if d.sequence.is_empty() {
                        "—"
                    } else {
                        d.sequence.as_str()
                    });
                    i = names.len() - 1;
                }
                if widgets::combo_row(u, "Sequence", "render_seq_pick", &mut i, &names)
                    && let Some(s) = sequences.get(i)
                {
                    let old_default = default_out_dir(core, &d.sequence);
                    d.sequence = s.clone();
                    if d.out_dir == old_default {
                        d.out_dir = default_out_dir(core, &d.sequence);
                    }
                }
            }
            row(u, "Folder", |u| {
                u.add(egui::TextEdit::singleline(&mut d.out_dir).desired_width(f32::INFINITY))
            })
            .on_hover_text("Frames are written here as 000001.png, 000002.png, …");
            row(u, "Size", |u| {
                u.horizontal(|u| {
                    widgets::number(
                        u,
                        egui::DragValue::new(&mut d.width)
                            .range(16..=8192)
                            .suffix(" px"),
                    );
                    u.label("×");
                    widgets::number(
                        u,
                        egui::DragValue::new(&mut d.height)
                            .range(16..=8192)
                            .suffix(" px"),
                    );
                })
            });
            u.horizontal(|u| {
                u.add_space(widgets::label_width(u.available_width()));
                for (w, h) in [(1280, 720), (1920, 1080), (3840, 2160)] {
                    if u.small_button(format!("{h}p")).clicked() {
                        d.width = w;
                        d.height = h;
                    }
                }
            });
            row(u, "Frame rate", |u| {
                widgets::number(
                    u,
                    egui::DragValue::new(&mut d.fps)
                        .range(0..=240)
                        .custom_formatter(|v, _| {
                            if v == 0.0 {
                                "sequence's".into()
                            } else {
                                format!("{v:.0} fps")
                            }
                        }),
                )
            });
            widgets::bool_row(u, "Encode MP4", &mut d.encode);
            widgets::hint(
                u,
                "Plays the scene as it is now (unsaved edits included) with this sequence from its first frame, its scripts running, and writes one PNG per frame at a fixed rate; with Encode MP4 and ffmpeg installed, also movie.mp4.",
            );
            if busy {
                u.label(RichText::new("A render is already running.").color(PALETTE.warning));
            }
            if let Some(e) = &d.error {
                u.label(RichText::new(e).color(PALETTE.error));
            }
            super::dialogs::buttons(u, "Render", !busy && !d.sequence.is_empty())
        },
    );
    if cancel || esc {
        return false;
    }
    if ok {
        match start(core, d) {
            Ok(task) => {
                ui.status(format!("Rendering {}…", task.sequence));
                ui.sequence_render = Some(task);
                return false;
            }
            Err(e) => d.error = Some(e),
        }
    }
    true
}

/// Shows a running or finished render (progress, Cancel, Open folder) and collects its
/// result. Called every frame.
pub fn poll(ctx: &egui::Context, _core: &mut EditorCore, ui: &mut UiState) {
    let Some(task) = ui.sequence_render.as_mut() else {
        return;
    };
    task.poll();
    let mut close = false;
    egui::Window::new(format!("{}  Render Sequence", icons::RECORD))
        .id(egui::Id::unique("sequence_render_progress"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -40.0))
        .show(ctx, |u| {
            u.set_width(320.0);
            u.label(RichText::new(&task.sequence).strong());
            match &task.done {
                None => {
                    let n = task.written();
                    let f = n as f32 / task.total.max(1) as f32;
                    // Loading the scene and building the renderer's pipelines comes first.
                    let text = if n == 0 {
                        "Preparing the scene…".to_string()
                    } else {
                        format!("frame {n} / {}", task.total)
                    };
                    u.add(egui::ProgressBar::new(f.min(1.0)).text(text));
                    if u.button("Cancel").clicked() {
                        task.cancel();
                    }
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
                Some(Ok(r)) => {
                    u.label(
                        RichText::new(format!(
                            "{}  {} frames written",
                            icons::CHECK_CIRCLE,
                            r.frames
                        ))
                        .color(PALETTE.success),
                    );
                    if let Some(v) = &r.video {
                        u.label(format!("Video: {v}"));
                    }
                    if let Some(e) = &r.encode_error {
                        u.label(RichText::new(e).color(PALETTE.warning));
                    }
                    u.horizontal(|u| {
                        if u.button(format!("{}  Open folder", icons::FOLDER_OPEN))
                            .clicked()
                            && let Err(e) = super::commands::open_external(&r.folder)
                        {
                            log::warn!("open folder: {e}");
                        }
                        if u.button("Close").clicked() {
                            close = true;
                        }
                    });
                }
                Some(Err(e)) => {
                    u.label(RichText::new(format!("{}  {e}", icons::WARNING)).color(PALETTE.error));
                    if u.button("Close").clicked() {
                        close = true;
                    }
                }
            }
        });
    if close {
        ui.sequence_render = None;
    }
}

/// Opens the render dialog for `path`.
pub fn open_for(core: &EditorCore, ui: &mut UiState, path: &str) {
    let mut d = RenderDialog::new(core, ui);
    d.sequence = path.to_string();
    d.out_dir = default_out_dir(core, path);
    ui.dialog = Some(Dialog::RenderSequence(Box::new(d)));
}
