//! The launcher's recent-projects list.
//!
//! Users asked for two things the first version lacked: rows that line up
//! whether or not the project still exists (a moved or deleted folder used
//! to render as a ragged, greyed-out button with gaps), and a way to take a
//! stale entry off the list (there was none: no remove button, no context
//! menu). Each row is now drawn with a fixed layout — icon, name, path, a
//! "Missing" chip — and offers removal through a × button and a context
//! menu. The list logic is pure ([`entries`], [`remove`], [`remove_missing`])
//! so it is tested without a window; the launcher saves the preferences
//! right after a change.

use std::path::{Path, PathBuf};

use egui::{Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Ui};
use ember_runtime::core::project::ProjectManifest;

use super::icons;
use super::launcher::is_project;
use super::state::Prefs;
use super::theme::PALETTE;

/// Height of one row (points).
pub const ROW_HEIGHT: f32 = 46.0;

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentEntry {
    /// Project folder.
    pub path: PathBuf,
    /// Project name (from the manifest, else the folder name).
    pub name: String,
    /// The folder still contains a project.
    pub exists: bool,
}

/// The rows for `prefs.recent_projects`, in order.
pub fn entries(prefs: &Prefs) -> Vec<RecentEntry> {
    prefs
        .recent_projects
        .iter()
        .map(|p| {
            let exists = is_project(p);
            let name = exists
                .then(|| ProjectManifest::load(p).ok().map(|m| m.name))
                .flatten()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| folder_label(p));
            RecentEntry {
                path: p.clone(),
                name,
                exists,
            }
        })
        .collect()
}

/// The last path component, or the whole path when it has none (`/`).
fn folder_label(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// Removes `path` from the recent list. Returns whether it was listed.
pub fn remove(prefs: &mut Prefs, path: &Path) -> bool {
    let before = prefs.recent_projects.len();
    prefs.recent_projects.retain(|p| p != path);
    prefs.recent_projects.len() != before
}

/// Removes every entry whose folder no longer contains a project. Returns
/// how many were removed.
pub fn remove_missing(prefs: &mut Prefs) -> usize {
    let before = prefs.recent_projects.len();
    prefs.recent_projects.retain(|p| is_project(p));
    before - prefs.recent_projects.len()
}

/// What the user did with a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowAction {
    /// Open the project.
    Open(PathBuf),
    /// Take the entry off the list.
    Remove(PathBuf),
    /// Clicked a project that no longer exists.
    OpenMissing(PathBuf),
}

/// Draws one row; returns what the user asked for.
pub fn row(u: &mut Ui, entry: &RecentEntry) -> Option<RowAction> {
    let width = u.available_width();
    let (rect, resp) = u.allocate_exact_size(egui::vec2(width, ROW_HEIGHT), Sense::click());
    let mut action = None;
    let close_rect = Rect::from_center_size(
        egui::pos2(rect.max.x - 18.0, rect.center().y),
        egui::vec2(24.0, 24.0),
    );
    if u.is_rect_visible(rect) {
        let painter = u.painter_at(rect);
        if resp.hovered() {
            painter.rect_filled(rect, CornerRadius::same(6), PALETTE.bg_hover);
        }
        let (name_color, path_color, icon_color) = if entry.exists {
            (PALETTE.text, PALETTE.text_dim, PALETTE.accent)
        } else {
            (PALETTE.text_faint, PALETTE.text_faint, PALETTE.text_faint)
        };
        let icon = if entry.exists {
            icons::CUBE
        } else {
            icons::WARNING_CIRCLE
        };
        let left = rect.min.x + 10.0;
        painter.text(
            egui::pos2(left + 10.0, rect.center().y),
            Align2::CENTER_CENTER,
            icon,
            FontId::proportional(18.0),
            icon_color,
        );
        let text_x = left + 30.0;
        let name_pos = egui::pos2(text_x, rect.min.y + 7.0);
        let name_rect = painter.text(
            name_pos,
            Align2::LEFT_TOP,
            &entry.name,
            FontId::proportional(14.0),
            name_color,
        );
        if !entry.exists {
            chip(
                &painter,
                egui::pos2(name_rect.max.x + 8.0, name_rect.center().y),
                "Missing",
                PALETTE.warning,
            );
        }
        // The path is cut at the row's end (before the × button) rather
        // than wrapping into the next row.
        let path_job = egui::text::LayoutJob::simple_singleline(
            entry.path.display().to_string(),
            FontId::proportional(11.5),
            path_color,
        );
        let mut path_job = path_job;
        path_job.wrap =
            egui::text::TextWrapping::truncate_at_width(close_rect.min.x - text_x - 8.0);
        let galley = u.fonts_mut(|f| f.layout_job(path_job));
        painter.galley(egui::pos2(text_x, rect.min.y + 26.0), galley, path_color);
    }
    // The × button sits on top of the row (added after it, so it wins).
    let close = u
        .put(
            close_rect,
            egui::Button::new(RichText::new(icons::X).color(PALETTE.text_dim)).frame(false),
        )
        .on_hover_text("Remove from the list (the folder is not touched)");
    if close.clicked() {
        action = Some(RowAction::Remove(entry.path.clone()));
    }
    let resp = resp.on_hover_text(if entry.exists {
        format!("Open {}", entry.path.display())
    } else {
        "This folder no longer contains a project. Right-click or × removes it from the list."
            .to_owned()
    });
    if resp.clicked() && action.is_none() {
        action = Some(if entry.exists {
            RowAction::Open(entry.path.clone())
        } else {
            RowAction::OpenMissing(entry.path.clone())
        });
    }
    resp.context_menu(|m| {
        if m.add_enabled(
            entry.exists,
            egui::Button::new(format!("{}  Open", icons::FOLDER_OPEN)),
        )
        .clicked()
        {
            action = Some(RowAction::Open(entry.path.clone()));
            m.close();
        }
        if m.button(format!("{}  Copy path", icons::COPY)).clicked() {
            m.ctx().copy_text(entry.path.display().to_string());
            m.close();
        }
        m.separator();
        if m.button(format!("{}  Remove from list", icons::X))
            .clicked()
        {
            action = Some(RowAction::Remove(entry.path.clone()));
            m.close();
        }
    });
    action
}

fn chip(painter: &egui::Painter, left_center: egui::Pos2, text: &str, color: Color32) {
    let galley = painter.layout_no_wrap(text.to_owned(), FontId::proportional(10.5), color);
    let size = galley.size() + egui::vec2(10.0, 2.0);
    let rect = Rect::from_min_size(
        egui::pos2(left_center.x, left_center.y - size.y / 2.0),
        size,
    );
    painter.rect_filled(rect, CornerRadius::same(8), color.gamma_multiply(0.22));
    painter.galley(rect.min + egui::vec2(5.0, 1.0), galley, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefs_with(dirs: &[&Path]) -> Prefs {
        Prefs {
            recent_projects: dirs.iter().map(|d| d.to_path_buf()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn entries_name_projects_and_flag_missing_ones() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        ember_runtime::core::project::create_project(&live, "Live Game").unwrap();
        let gone = dir.path().join("gone");
        let prefs = prefs_with(&[&live, &gone]);
        let e = entries(&prefs);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].name, "Live Game");
        assert!(e[0].exists);
        assert_eq!(e[1].name, "gone");
        assert!(!e[1].exists);
    }

    #[test]
    fn removing_entries() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live");
        ember_runtime::core::project::create_project(&live, "Live").unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        let mut prefs = prefs_with(&[&a, &live, &b]);
        assert!(remove(&mut prefs, &a));
        assert!(!remove(&mut prefs, &a), "already gone");
        assert_eq!(prefs.recent_projects, vec![live.clone(), b.clone()]);
        assert_eq!(remove_missing(&mut prefs), 1);
        assert_eq!(prefs.recent_projects, vec![live]);
        assert_eq!(remove_missing(&mut prefs), 0);
    }

    /// What one frame produced.
    struct Frame {
        actions: Vec<RowAction>,
        rows: Vec<Rect>,
        texts: Vec<(String, Rect)>,
    }

    fn texts_of(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Text(t) => {
                out.push((t.galley.text().to_owned(), t.visual_bounding_rect()))
            }
            egui::Shape::Vec(v) => v.iter().for_each(|s| texts_of(s, out)),
            _ => {}
        }
    }

    /// Draws `entries` in a frame with `events`.
    fn draw(ctx: &egui::Context, entries: &[RecentEntry], events: Vec<egui::Event>) -> Frame {
        let mut actions = Vec::new();
        let mut rects = Vec::new();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(700.0, 500.0),
            )),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |root| {
            egui::CentralPanel::default().show(root, |u| {
                for e in entries {
                    let top = u.cursor().min.y;
                    if let Some(a) = row(u, e) {
                        actions.push(a);
                    }
                    rects.push(Rect::from_min_max(
                        egui::pos2(u.min_rect().min.x, top),
                        egui::pos2(u.min_rect().max.x, u.cursor().min.y),
                    ));
                }
            });
        });
        out.textures_delta.clear();
        let mut texts = Vec::new();
        for c in &out.shapes {
            texts_of(&c.shape, &mut texts);
        }
        Frame {
            actions,
            rows: rects,
            texts,
        }
    }

    fn click(pos: egui::Pos2, button: egui::PointerButton) -> Vec<Vec<egui::Event>> {
        let ev = |pressed| egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        vec![
            vec![egui::Event::PointerMoved(pos)],
            vec![ev(true)],
            vec![ev(false)],
        ]
    }

    fn sample() -> Vec<RecentEntry> {
        vec![
            RecentEntry {
                path: PathBuf::from("/projects/live"),
                name: "Live".into(),
                exists: true,
            },
            RecentEntry {
                path: PathBuf::from("/projects/gone"),
                name: "Gone".into(),
                exists: false,
            },
            RecentEntry {
                path: PathBuf::from("/projects/other"),
                name: "Other".into(),
                exists: true,
            },
        ]
    }

    fn run_clicks(
        ctx: &egui::Context,
        entries: &[RecentEntry],
        frames: Vec<Vec<egui::Event>>,
    ) -> Vec<RowAction> {
        let mut all = Vec::new();
        for f in frames {
            all.extend(draw(ctx, entries, f).actions);
        }
        all
    }

    #[test]
    fn rows_line_up_whether_or_not_the_project_exists() {
        let ctx = egui::Context::default();
        super::super::theme::install(&ctx);
        let e = sample();
        draw(&ctx, &e, Vec::new());
        let rects = draw(&ctx, &e, Vec::new()).rows;
        let heights: Vec<f32> = rects.iter().map(|r| r.height()).collect();
        assert!(
            heights.windows(2).all(|w| (w[0] - w[1]).abs() < 0.5),
            "{heights:?}"
        );
        // Rows follow each other without gaps.
        assert!(
            rects
                .windows(2)
                .all(|w| (w[1].min.y - w[0].max.y).abs() < 10.0)
        );
    }

    #[test]
    fn clicks_open_remove_and_explain() {
        let ctx = egui::Context::default();
        super::super::theme::install(&ctx);
        let e = sample();
        draw(&ctx, &e, Vec::new());
        let rects = draw(&ctx, &e, Vec::new()).rows;
        // Clicking an existing row opens it.
        let a = run_clicks(
            &ctx,
            &e,
            click(
                rects[0].left_center() + egui::vec2(80.0, 0.0),
                egui::PointerButton::Primary,
            ),
        );
        assert_eq!(a, vec![RowAction::Open(e[0].path.clone())]);
        // A missing row explains instead of opening.
        let a = run_clicks(
            &ctx,
            &e,
            click(
                rects[1].left_center() + egui::vec2(80.0, 0.0),
                egui::PointerButton::Primary,
            ),
        );
        assert_eq!(a, vec![RowAction::OpenMissing(e[1].path.clone())]);
        // The × button removes (and does not open).
        let x = egui::pos2(rects[1].max.x - 18.0, rects[1].center().y);
        let a = run_clicks(&ctx, &e, click(x, egui::PointerButton::Primary));
        assert_eq!(a, vec![RowAction::Remove(e[1].path.clone())]);
    }

    #[test]
    fn the_context_menu_removes_a_row() {
        let ctx = egui::Context::default();
        super::super::theme::install(&ctx);
        let e = sample();
        draw(&ctx, &e, Vec::new());
        let rects = draw(&ctx, &e, Vec::new()).rows;
        let at = rects[2].left_center() + egui::vec2(80.0, 0.0);
        let mut frames = click(at, egui::PointerButton::Secondary);
        let last = frames.pop().unwrap();
        assert!(run_clicks(&ctx, &e, frames).is_empty());
        let shown = draw(&ctx, &e, last);
        assert!(shown.actions.is_empty());
        let shown = draw(&ctx, &e, Vec::new());
        let (_, item) = shown
            .texts
            .iter()
            .find(|(t, _)| t.contains("Remove from list"))
            .expect("context menu shows Remove from list")
            .clone();
        let a = run_clicks(&ctx, &e, click(item.center(), egui::PointerButton::Primary));
        assert_eq!(a, vec![RowAction::Remove(e[2].path.clone())]);
    }
}
