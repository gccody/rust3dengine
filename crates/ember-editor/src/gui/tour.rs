//! The **interactive tutorial**: a guided first-run tour that points at the real editor
//! (the Create menu, the hierarchy, the Play button, the Scene view) and moves on when the
//! user has done each step — make a player, give it the Player controller, play, stop,
//! add a coin.
//!
//! Testers who had never used a 3D engine read the Getting Started page in one window
//! and hunted for the buttons it named in the other. Unity, Godot and Roblox Studio all
//! greet a newcomer with a tour instead; this is Ember's. The design follows theirs:
//!
//! * **It watches, it does not drive.** Each step names one thing to do and outlines
//!   where to do it; the tour checks the editor's state every frame ([`Step::done`]) and
//!   advances when the step is done, however the user did it (menu, palette, RPC). Steps
//!   already done (a project that has a player) are passed at once, so resuming later
//!   or starting in the Starter game never asks for work twice.
//! * **It never blocks.** The card is a small window beside its target; everything else
//!   in the editor keeps working. **Skip step** moves on, **×** hides the tour until
//!   **Help → Interactive Tutorial** resumes it where it was.
//! * **One click ends it for good.** The welcome card's **Don't show again** (and the
//!   last card's **Done**) are stored in the editor preferences ([`TourPrefs`]): the
//!   tour is offered once, when the editor first opens, and never again.

use egui::{Color32, CornerRadius, Pos2, Rect, RichText, Stroke, Vec2};
use ember_runtime::core::{EntityId, Script, Tags, World};
use serde::{Deserialize, Serialize};

use super::state::{Tab, UiState};
use super::theme::PALETTE;
use super::{icons, widgets};
use crate::core::EditorCore;

/// A step of the tour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Step {
    /// What the tour is; start, not now, or never.
    #[default]
    Welcome,
    /// Create → Physics → Player Character.
    CreatePlayer,
    /// Attach new script… → Player controller.
    AttachScript,
    /// Press Play.
    Play,
    /// Walk around, then stop.
    TryIt,
    /// Create → Gameplay → Coin.
    AddCoin,
    /// What to do next.
    Finish,
}

impl Step {
    /// Every step, in order.
    pub const ALL: [Step; 7] = [
        Step::Welcome,
        Step::CreatePlayer,
        Step::AttachScript,
        Step::Play,
        Step::TryIt,
        Step::AddCoin,
        Step::Finish,
    ];

    /// The step after this one (the last stays).
    pub fn next(self) -> Step {
        let i = Step::ALL.iter().position(|s| *s == self).unwrap_or(0);
        Step::ALL[(i + 1).min(Step::ALL.len() - 1)]
    }

    /// The card's title.
    pub fn title(self) -> &'static str {
        match self {
            Step::Welcome => "Make your first game",
            Step::CreatePlayer => "Create a player",
            Step::AttachScript => "Make it move",
            Step::Play => "Press Play",
            Step::TryIt => "Try it",
            Step::AddCoin => "Add a coin",
            Step::Finish => "You made a game!",
        }
    }

    /// What to do, in a sentence or two (`**bold**` names a button or menu).
    pub fn body(self) -> &'static str {
        match self {
            Step::Welcome => {
                "This short tour shows you around while you build a tiny game: a character \
                 you walk around and a coin to collect. About five minutes; every step is \
                 done in the real editor."
            }
            Step::CreatePlayer => {
                "Open the **Create** menu, then **Physics → Player Character**. A blue \
                 capsule that can walk, jump and climb steps appears in front of the camera."
            }
            Step::AttachScript => {
                "Scripts tell objects what to do. Right-click **Player** in the Hierarchy and \
                 choose **Attach new script…** — the editor suggests the **Player \
                 controller** template; keep it and click **Create**."
            }
            Step::Play => {
                "Press **Play** (the green triangle above the scene) to try your game. \
                 Nothing you do while playing is kept: Stop puts everything back."
            }
            Step::TryIt => {
                "The game has the keyboard as soon as it plays: walk with **W A S D** and \
                 jump with **Space**. **Shift+Esc** gives the mouse back (click the Scene \
                 view to hand it to the game again); press **Stop** (the red square) when \
                 you are done."
            }
            Step::AddCoin => {
                "Open **Create → Gameplay → Coin**: a spinning coin with its pickup script \
                 already attached. Drag the arrows to move it where the player can reach it."
            }
            Step::Finish => {
                "Press **Play** and walk into the coin to collect it. Next: **Create → \
                 Gameplay** has checkpoints, enemies and a goal, and the **Starter Content** \
                 tab has free models and sounds. The tutorial goes on from here."
            }
        }
    }

    /// Whether the user has done this step (informational steps never are: their
    /// button moves on). `baseline` is the coin count when the step began.
    pub fn done(self, core: &EditorCore, baseline: usize) -> bool {
        match self {
            Step::Welcome | Step::Finish => false,
            Step::CreatePlayer => player(&core.world).is_some(),
            Step::AttachScript => player(&core.world).is_some_and(|p| {
                core.world
                    .get::<Script>(p)
                    .is_some_and(|s| !s.path.is_empty())
            }),
            Step::Play => core.is_playing(),
            Step::TryIt => !core.is_playing(),
            Step::AddCoin => coins(&core.world) > baseline,
        }
    }

    /// Where the card points.
    pub fn target(self) -> Target {
        match self {
            Step::Welcome => Target::Centre,
            Step::Finish => Target::SceneCorner,
            Step::CreatePlayer | Step::AddCoin => Target::CreateMenu,
            Step::AttachScript => Target::Hierarchy,
            Step::Play => Target::PlayButton,
            Step::TryIt => Target::Scene,
        }
    }

    /// 1-based number among the steps with work in them (`None` for the welcome).
    pub fn number(self) -> Option<usize> {
        let i = Step::ALL.iter().position(|s| *s == self)?;
        (i > 0).then_some(i)
    }
}

/// What a step's card points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Nothing: the card sits in the middle of the Scene view.
    Centre,
    /// Nothing: the card sits in the top-right corner of the Scene view, leaving the
    /// scene in view.
    SceneCorner,
    /// The Create menu in the menu bar.
    CreateMenu,
    /// The hierarchy panel.
    Hierarchy,
    /// The Play button.
    PlayButton,
    /// The Scene view.
    Scene,
}

/// What the preferences keep about the tour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TourPrefs {
    /// The user ended the tour for good (Don't show again, or finished it).
    pub dismissed: bool,
    /// The step to resume at.
    pub step: Step,
}

/// The tour's state in this editor session.
#[derive(Debug, Default)]
pub struct TourState {
    /// The card is shown.
    pub visible: bool,
    /// Coins in the scene when the current step began.
    baseline: usize,
    /// The Create menu button, as drawn this frame.
    pub create_menu: Option<Rect>,
    /// The Play button, as drawn this frame.
    pub play_button: Option<Rect>,
}

/// The entity the tour treats as the player: the first one tagged `player`.
fn player(world: &World) -> Option<EntityId> {
    world.entities().into_iter().find(|id| {
        world
            .get::<Tags>(*id)
            .is_some_and(|t| t.0.iter().any(|x| x == "player"))
    })
}

/// How many entities are tagged `coin`.
fn coins(world: &World) -> usize {
    world
        .entities()
        .into_iter()
        .filter(|id| {
            world
                .get::<Tags>(*id)
                .is_some_and(|t| t.0.iter().any(|x| x == "coin"))
        })
        .count()
}

/// At editor start: shows the tour unless the user ended it.
pub fn offer_on_start(ui: &mut UiState) {
    ui.tour.visible = !ui.prefs.tour.dismissed;
}

/// Help → Interactive Tutorial: shows the tour again, where it was left (from the start
/// once it was finished or turned off).
pub fn start(core: &EditorCore, ui: &mut UiState) {
    if ui.prefs.tour.dismissed || ui.prefs.tour.step == Step::Finish {
        ui.prefs.tour = TourPrefs::default();
    }
    ui.prefs.tour.dismissed = false;
    ui.prefs_dirty = true;
    ui.tour.visible = true;
    ui.tour.baseline = coins(&core.world);
}

/// Moves to `step` (remembered in the preferences).
pub fn go_to(core: &EditorCore, ui: &mut UiState, step: Step) {
    ui.prefs.tour.step = step;
    ui.prefs_dirty = true;
    ui.tour.baseline = coins(&core.world);
}

/// Hides the tour for now (Help → Interactive Tutorial brings it back at this step).
pub fn hide(ui: &mut UiState) {
    ui.tour.visible = false;
}

/// Ends the tour for good.
pub fn dismiss(ui: &mut UiState) {
    ui.tour.visible = false;
    ui.prefs.tour.dismissed = true;
    ui.prefs_dirty = true;
}

/// Passes the steps the user has done (several at once when a project already has them).
/// Returns `true` when the step changed.
pub fn update(core: &EditorCore, ui: &mut UiState) -> bool {
    if !ui.tour.visible {
        return false;
    }
    let mut changed = false;
    // Bounded: every step either is not done or moves on.
    for _ in 0..Step::ALL.len() {
        let step = ui.prefs.tour.step;
        if !step.done(core, ui.tour.baseline) {
            break;
        }
        go_to(core, ui, step.next());
        changed = true;
    }
    if changed {
        ui.status(format!(
            "Tutorial: next, {}",
            ui.prefs.tour.step.title().to_lowercase()
        ));
    }
    changed
}

/// The rect a step points at this frame.
fn target_rect(ui: &UiState, target: Target) -> Option<Rect> {
    match target {
        Target::Centre | Target::SceneCorner => None,
        Target::CreateMenu => ui.tour.create_menu,
        Target::PlayButton => ui.tour.play_button,
        Target::Scene => Some(ui.viewport_rect).filter(|r| r.is_positive()),
        Target::Hierarchy => ui
            .dock
            .iter_leaves()
            .find(|(_, leaf)| leaf.tabs.contains(&Tab::Hierarchy))
            .map(|(_, leaf)| leaf.rect),
    }
}

/// Where the card goes, `size` big, for a target at `target` in a `screen`: beside the
/// target (below a menu or button, right of a left-hand panel, at the top of the scene),
/// always on screen.
pub fn card_position(screen: Rect, target: Option<Rect>, kind: Target, size: Vec2) -> Pos2 {
    let gap = 12.0;
    let wanted = match (kind, target) {
        // Right of where the menu and a submenu open, so both stay readable.
        (Target::CreateMenu, Some(t)) => Pos2::new(t.left() + 320.0, t.bottom() + gap),
        (Target::PlayButton, Some(t)) => Pos2::new(t.left(), t.bottom() + gap),
        (Target::Hierarchy, Some(t)) => Pos2::new(t.right() + gap, t.top() + 60.0),
        // In a corner of the view, off the middle where the player usually is.
        (Target::Scene, Some(t)) => Pos2::new(t.right() - size.x - 16.0, t.top() + 48.0),
        (Target::SceneCorner, _) => Pos2::new(screen.right() - size.x - 16.0, screen.top() + 48.0),
        _ => screen.center() - size / 2.0,
    };
    let max = (screen.max - size).max(screen.min);
    wanted.clamp(screen.min, max)
}

/// Draws the card and the outline around its target, and handles its buttons.
pub fn show(ctx: &egui::Context, core: &mut EditorCore, ui: &mut UiState) {
    update(core, ui);
    if !ui.tour.visible {
        return;
    }
    let step = ui.prefs.tour.step;
    let kind = step.target();
    let target = target_rect(ui, kind);
    let screen = ctx.content_rect();
    let size = Vec2::new(340.0, 170.0);
    // The centred cards sit over the Scene view rather than the whole window.
    let area =
        if matches!(kind, Target::Centre | Target::SceneCorner) && ui.viewport_rect.is_positive() {
            ui.viewport_rect
        } else {
            screen
        };
    let pos = card_position(area, target, kind, size);
    if let Some(t) = target {
        // A pulsing outline around the target.
        let t_now = ctx.input(|i| i.time) as f32;
        let alpha = 0.55 + 0.45 * (t_now * 3.0).sin().abs();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("tour_outline"),
        ));
        painter.rect_stroke(
            t.expand(3.0),
            CornerRadius::same(6),
            Stroke::new(2.5, PALETTE.accent.gamma_multiply(alpha)),
            egui::StrokeKind::Outside,
        );
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
    }
    let mut action = None;
    egui::Area::new(egui::Id::unique("tour_card"))
        .order(egui::Order::Middle)
        .fixed_pos(pos)
        .show(ctx, |u| {
            egui::Frame::popup(u.style())
                .fill(PALETTE.bg_raised)
                .stroke(Stroke::new(1.5, PALETTE.accent))
                .inner_margin(egui::Margin::same(14))
                .show(u, |u| {
                    u.set_width(size.x - 28.0);
                    u.horizontal(|u| {
                        let label = match step.number() {
                            Some(n) => format!("Step {n} of {}", Step::ALL.len() - 1),
                            None => "Interactive tutorial".to_string(),
                        };
                        u.label(RichText::new(label).small().color(PALETTE.text_faint));
                        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                            if widgets::icon_button(
                                u,
                                icons::X,
                                "Hide the tutorial (Help → Interactive Tutorial resumes it)",
                            )
                            .clicked()
                            {
                                action = Some(Action::Hide);
                            }
                        });
                    });
                    u.label(RichText::new(step.title()).strong().size(16.0));
                    u.add_space(2.0);
                    rich(u, step.body());
                    u.add_space(8.0);
                    u.horizontal(|u| match step {
                        Step::Welcome => {
                            if widgets::primary_button(u, "Start the tour").clicked() {
                                action = Some(Action::Next);
                            }
                            if u.button("Not now").clicked() {
                                action = Some(Action::Hide);
                            }
                            if u.button("Don't show again")
                                .on_hover_text("Help → Interactive Tutorial starts it any time")
                                .clicked()
                            {
                                action = Some(Action::Dismiss);
                            }
                        }
                        Step::Finish => {
                            if widgets::primary_button(u, "Open the tutorial").clicked() {
                                action = Some(Action::OpenDocs);
                            }
                            if u.button("Done").clicked() {
                                action = Some(Action::Dismiss);
                            }
                        }
                        _ => {
                            u.label(
                                RichText::new(format!("{}  Waiting for you…", icons::CURSOR_CLICK))
                                    .color(PALETTE.text_dim),
                            );
                            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
                                if u.button("Skip step")
                                    .on_hover_text("Go on without doing this step")
                                    .clicked()
                                {
                                    action = Some(Action::Next);
                                }
                            });
                        }
                    });
                });
        });
    match action {
        Some(Action::Next) => go_to(core, ui, step.next()),
        Some(Action::Hide) => hide(ui),
        Some(Action::Dismiss) => dismiss(ui),
        Some(Action::OpenDocs) => {
            dismiss(ui);
            super::doc_viewer::open(ui, "getting-started.md");
        }
        None => {}
    }
}

/// A card button's effect.
#[derive(Clone, Copy, Debug)]
enum Action {
    Next,
    Hide,
    Dismiss,
    OpenDocs,
}

/// A paragraph where `**…**` is bold.
fn rich(u: &mut egui::Ui, text: &str) {
    let mut job = egui::text::LayoutJob::default();
    let normal = egui::TextFormat {
        font_id: egui::FontId::proportional(13.0),
        color: PALETTE.text,
        ..Default::default()
    };
    let bold = egui::TextFormat {
        color: Color32::WHITE,
        ..normal.clone()
    };
    for (i, part) in text.split("**").enumerate() {
        job.append(
            part,
            0.0,
            if i % 2 == 1 {
                bold.clone()
            } else {
                normal.clone()
            },
        );
    }
    job.wrap.max_width = u.available_width();
    u.label(job);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::GameplayPreset;
    use crate::gui::commands;
    use crate::script_templates;
    use ember_runtime::core::glam::Vec3;

    fn project() -> (tempfile::TempDir, EditorCore, UiState) {
        let dir = tempfile::tempdir().unwrap();
        let core = EditorCore::open(dir.path(), true).unwrap();
        (dir, core, UiState::default())
    }

    #[test]
    fn the_tour_follows_what_the_user_does() {
        let (_dir, mut core, mut ui) = project();
        offer_on_start(&mut ui);
        assert!(ui.tour.visible, "offered on a first start");
        assert_eq!(ui.prefs.tour.step, Step::Welcome);
        assert!(!update(&core, &mut ui), "the welcome waits for its button");
        go_to(&core, &mut ui, Step::CreatePlayer);
        assert!(!update(&core, &mut ui));

        commands::create_preset(&mut core, &mut ui, "Player Character", None);
        assert!(update(&core, &mut ui));
        assert_eq!(ui.prefs.tour.step, Step::AttachScript);

        let player = player(&core.world).unwrap();
        core.write_script(
            "scripts/player.spk",
            script_templates::source("Player controller"),
            true,
        )
        .unwrap();
        commands::attach_script(&mut core, &mut ui, player, "scripts/player.spk");
        update(&core, &mut ui);
        assert_eq!(ui.prefs.tour.step, Step::Play);

        core.start_play().unwrap();
        update(&core, &mut ui);
        assert_eq!(ui.prefs.tour.step, Step::TryIt, "playing: waits for Stop");
        core.stop_play();
        update(&core, &mut ui);
        assert_eq!(ui.prefs.tour.step, Step::AddCoin);

        core.create_gameplay(GameplayPreset::Coin, Vec3::ZERO, None)
            .unwrap();
        update(&core, &mut ui);
        assert_eq!(ui.prefs.tour.step, Step::Finish);
        assert!(!update(&core, &mut ui), "the last card stays until Done");
        assert!(ui.prefs_dirty, "the step is remembered");
    }

    #[test]
    fn steps_already_done_are_passed_at_once() {
        let (_dir, mut core, mut ui) = project();
        commands::create_preset(&mut core, &mut ui, "Player Character", None);
        let player = player(&core.world).unwrap();
        core.write_script("scripts/p.spk", "fn on_start() {}\n", true)
            .unwrap();
        commands::attach_script(&mut core, &mut ui, player, "scripts/p.spk");
        start(&core, &mut ui);
        go_to(&core, &mut ui, Step::CreatePlayer);
        assert!(update(&core, &mut ui));
        assert_eq!(
            ui.prefs.tour.step,
            Step::Play,
            "player and script were there"
        );
        // Existing coins do not count: the step wants a new one.
        go_to(&core, &mut ui, Step::AddCoin);
        core.create_gameplay(GameplayPreset::Coin, Vec3::ZERO, None)
            .unwrap();
        go_to(&core, &mut ui, Step::AddCoin);
        assert!(!update(&core, &mut ui));
    }

    #[test]
    fn hiding_resumes_and_dismissing_is_for_good() {
        let (_dir, core, mut ui) = project();
        offer_on_start(&mut ui);
        go_to(&core, &mut ui, Step::Play);
        hide(&mut ui);
        assert!(!ui.tour.visible);
        start(&core, &mut ui);
        assert!(ui.tour.visible);
        assert_eq!(ui.prefs.tour.step, Step::Play, "resumed where it was");
        dismiss(&mut ui);
        assert!(ui.prefs.tour.dismissed && !ui.tour.visible);
        offer_on_start(&mut ui);
        assert!(!ui.tour.visible, "never offered again");
        // Help → Interactive Tutorial starts over.
        start(&core, &mut ui);
        assert!(ui.tour.visible && !ui.prefs.tour.dismissed);
        assert_eq!(ui.prefs.tour.step, Step::Welcome);
        // The preferences file keeps it.
        let json = serde_json::to_value(&ui.prefs).unwrap();
        assert_eq!(json["tour"]["step"], "Welcome");
    }

    #[test]
    fn every_step_has_words_and_a_place() {
        for s in Step::ALL {
            assert!(!s.title().is_empty() && !s.body().is_empty());
            assert_eq!(s.body().matches("**").count() % 2, 0, "{s:?}: bold pairs");
            let _ = s.target();
        }
        assert_eq!(Step::Finish.next(), Step::Finish);
        assert_eq!(Step::Welcome.number(), None);
        assert_eq!(Step::Finish.number(), Some(6));
    }

    #[test]
    fn the_card_stays_on_screen_beside_its_target() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1366.0, 768.0));
        let size = Vec2::new(340.0, 170.0);
        let menu = Rect::from_min_size(Pos2::new(98.0, 28.0), Vec2::new(50.0, 22.0));
        let p = card_position(screen, Some(menu), Target::CreateMenu, size);
        assert!(
            p.y > menu.bottom() && p.x > menu.left() + 300.0,
            "beside the open menus"
        );
        // Near the right edge: pushed back on screen.
        let play = Rect::from_min_size(Pos2::new(1300.0, 28.0), Vec2::new(32.0, 24.0));
        let p = card_position(screen, Some(play), Target::PlayButton, size);
        assert!(p.x + size.x <= screen.right());
        let p = card_position(screen, None, Target::Centre, size);
        assert!(screen.contains(p) && screen.contains(p + size));
    }

    #[test]
    fn the_card_is_drawn_and_its_buttons_work() {
        let mut h = crate::gui::harness::Harness::new();
        offer_on_start(&mut h.ui);
        h.idle();
        h.idle();
        let start_button = h.find("Start the tour").expect("the welcome card");
        h.click(start_button.center());
        h.idle();
        h.idle();
        assert_eq!(h.ui.prefs.tour.step, Step::CreatePlayer);
        assert!(h.find("Create a player").is_some());
        let x = h.find("Skip step").unwrap();
        h.click(x.center());
        h.idle();
        assert_eq!(h.ui.prefs.tour.step, Step::AttachScript);
    }
}
