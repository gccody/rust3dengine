//! The built-in pause menu of shipped games: Escape pauses, offering Resume
//! and Quit.
//!
//! Testers exported their games and then could not leave them: Escape did
//! nothing, and in fullscreen there is no close button. Every player
//! expects Escape to pause or quit, but many games already use Escape for
//! their own pause menu, and a second menu on top of it would be worse
//! than none. So the player decides once at startup, from what the game
//! ships ([`escape_use`]):
//!
//! * a script passes the Escape key's name to an `input.*` function
//!   (`input.key_pressed("escape")`), uses a binding string with Escape
//!   anywhere (`"key:Escape"`, as given to `input.add_binding`), or defines
//!   `on_ui_cancel`; or an input action in `input.ron` is bound to Escape →
//!   the game handles Escape and the player stays out of the way;
//! * otherwise Escape opens this menu.
//!
//! The check reads the scripts' tokens, not their behaviour: a key name
//! built at run time or kept in a variable (`let k = "escape"` then
//! `input.key_pressed(k)`) is not seen, and a game doing that sets the
//! choice explicitly. The project manifest overrides the guess (`player:
//! (escape_menu: Always)` or `Off`, see `ember_core::project::EscapeMenu`).
//! While a UI text field is being edited, Escape always goes to the game,
//! even with `Always` (it cancels the edit). The export report says which
//! way it went and why ([`describe_choice`]).
//!
//! [`PauseMenu`] is pure state plus HUD drawing commands, so its behaviour is
//! unit-tested here. [`route_input`] and [`advance`] connect it to a
//! [`Simulation`]: they decide which input events reach the game, pause it
//! while the menu is open and drop what was given to it meanwhile, so
//! `ember-player` only maps window events to [`MenuInput`] and acts on the
//! [`Routing`].

use ember_core::actions::{ActionMap, Binding, PhysicalInput};
use ember_core::assets::AssetSource;
use ember_core::glam::{Vec2, Vec4};
use ember_core::input::Key;
use ember_core::project::EscapeMenu;
use spark::lexer::{TokenKind, tokenize};

use crate::Simulation;
use crate::hud::{TextAlign, UiCommand};
use crate::text_input::ime_request;

/// Where and how a script uses Escape ([`script_escape_use`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptEscapeUse {
    /// 1-based line of the use.
    pub line: u32,
    /// What the script does there, e.g. ``calls `input.key_pressed("escape")` ``.
    pub what: String,
}

/// The first place a script uses Escape: the key's name as an argument of
/// an `input.*` call (the only functions that take key names), a binding
/// string that includes Escape (`"key:Escape"`; that syntax means nothing
/// else, so it counts anywhere), or an `on_ui_cancel` handler. Strings
/// elsewhere (`print("escape the maze")`) and comments do not count.
pub fn script_escape_use(source: &str) -> Option<ScriptEscapeUse> {
    let escape = PhysicalInput::Key(Key::Escape);
    let (tokens, _) = tokenize(source);
    // For each open parenthesis: the `input.*` function it calls, if any.
    let mut calls: Vec<Option<&str>> = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        let line = token.span.line;
        match &token.kind {
            TokenKind::LParen => {
                let callee = match (i.checked_sub(3).map(|j| &tokens[j..i]))
                    .map(|t| (&t[0].kind, &t[1].kind, &t[2].kind))
                {
                    Some((TokenKind::Ident(ns), TokenKind::Dot, TokenKind::Ident(f)))
                        if ns == "input" =>
                    {
                        Some(f.as_str())
                    }
                    _ => None,
                };
                calls.push(callee);
            }
            TokenKind::RParen => {
                calls.pop();
            }
            TokenKind::Str(s) => {
                if let Some(Some(f)) = calls.last()
                    && Key::from_name(s.trim()) == Some(Key::Escape)
                {
                    return Some(ScriptEscapeUse {
                        line,
                        what: format!("calls `input.{f}(\"{}\")`", s.trim()),
                    });
                }
                if s.contains(':') && Binding::parse(s).is_ok_and(|b| b.inputs().contains(&escape))
                {
                    return Some(ScriptEscapeUse {
                        line,
                        what: format!("uses the binding \"{s}\""),
                    });
                }
            }
            TokenKind::Ident(name)
                if name == "on_ui_cancel" && i > 0 && tokens[i - 1].kind == TokenKind::Fn =>
            {
                return Some(ScriptEscapeUse {
                    line,
                    what: "handles `on_ui_cancel` (Escape in menus)".into(),
                });
            }
            _ => {}
        }
    }
    None
}

/// Why the game is considered to handle Escape itself (an input action
/// bound to it, or a script per [`script_escape_use`]); `None` when it does
/// not, and the built-in menu takes Escape under [`EscapeMenu::Auto`].
/// Scripts are checked in path order, so the answer is deterministic.
pub fn escape_use(assets: &dyn AssetSource, actions: &ActionMap) -> Option<String> {
    let escape = PhysicalInput::Key(Key::Escape);
    for name in actions.names() {
        let bound = actions
            .get(&name)
            .is_some_and(|def| def.bindings.iter().any(|b| b.inputs().contains(&escape)));
        if bound {
            return Some(format!("the input action `{name}` is bound to Escape"));
        }
    }
    let mut scripts: Vec<String> = assets
        .list()
        .into_iter()
        .filter(|p| p.ends_with(".spk"))
        .collect();
    scripts.sort();
    scripts.into_iter().find_map(|path| {
        let source = assets.read_string(&path).ok()?;
        script_escape_use(&source).map(|u| format!("{path} line {} {}", u.line, u.what))
    })
}

/// Who handles Escape in a game ([`escape_choice`]).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct EscapeChoice {
    /// The built-in pause menu takes Escape.
    pub menu: bool,
    /// The sentence for people ([`describe_choice`]).
    pub note: String,
}

/// Decides who handles Escape for the game in `assets`, whose input actions
/// live at `input_actions`, under the manifest's `setting`. A malformed
/// action map counts as empty here (the scripts are still checked; export
/// and start-up report the error itself).
pub fn escape_choice(
    assets: &dyn AssetSource,
    input_actions: &str,
    setting: EscapeMenu,
) -> EscapeChoice {
    let actions = crate::simulation::load_input_actions(assets, input_actions).unwrap_or_default();
    let game_use = escape_use(assets, &actions);
    EscapeChoice {
        menu: menu_enabled(setting, game_use.as_deref()),
        note: describe_choice(setting, game_use.as_deref()),
    }
}

/// Whether the built-in menu takes Escape, given the manifest setting and
/// [`escape_use`]'s finding.
pub fn menu_enabled(setting: EscapeMenu, game_use: Option<&str>) -> bool {
    match setting {
        EscapeMenu::Always => true,
        EscapeMenu::Off => false,
        EscapeMenu::Auto => game_use.is_none(),
    }
}

/// A sentence saying who handles Escape in the shipped game and how to
/// change it: logged by the player and shown in export reports.
pub fn describe_choice(setting: EscapeMenu, game_use: Option<&str>) -> String {
    match (setting, game_use) {
        (EscapeMenu::Always, _) => {
            "Escape opens the built-in pause menu (Resume / Quit), as the project asks (Project Settings: Always).".into()
        }
        (EscapeMenu::Off, _) => {
            "Escape goes to the game; there is no built-in pause menu (Project Settings: Off).".into()
        }
        (EscapeMenu::Auto, Some(why)) => format!(
            "Escape is left to the game because {why}. To use the built-in pause menu anyway, choose \"Always\" for the Escape key in File → Project Settings."
        ),
        (EscapeMenu::Auto, None) => {
            "Escape opens the built-in pause menu (Resume / Quit), since the game does not use Escape. To turn it off, untick \"Escape opens the pause menu\" in File → Project Settings.".into()
        }
    }
}

/// The menu's two buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuButton {
    /// Close the menu and continue.
    Resume,
    /// Leave the game.
    Quit,
}

/// What the host does after an input reached the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    /// Nothing (the input only moved the selection, or was swallowed).
    None,
    /// The menu opened: pause the game.
    Opened,
    /// The menu closed: resume the game.
    Resumed,
    /// Quit the game.
    Quit,
}

/// An axis-aligned rectangle in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuRect {
    /// Top-left corner.
    pub pos: Vec2,
    /// Width and height.
    pub size: Vec2,
}

impl MenuRect {
    /// Is `p` inside?
    pub fn contains(&self, p: Vec2) -> bool {
        p.cmpge(self.pos).all() && p.cmplt(self.pos + self.size).all()
    }
}

/// Where the menu's parts are on a screen of a given size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuLayout {
    /// The panel behind the title and buttons.
    pub panel: MenuRect,
    /// The Resume button.
    pub resume: MenuRect,
    /// The Quit button.
    pub quit: MenuRect,
}

const PANEL_WIDTH: f32 = 360.0;
const PANEL_HEIGHT: f32 = 220.0;
const BUTTON_HEIGHT: f32 = 44.0;
const MARGIN: f32 = 24.0;

impl MenuLayout {
    /// The layout centred on a `screen`-sized window (logical pixels);
    /// narrow windows get a narrower panel.
    pub fn for_screen(screen: Vec2) -> MenuLayout {
        let screen = screen.max(Vec2::ONE);
        let width = PANEL_WIDTH.min((screen.x - 32.0).max(160.0));
        let pos = ((screen - Vec2::new(width, PANEL_HEIGHT)) * 0.5).max(Vec2::ZERO);
        let button = |y: f32| MenuRect {
            pos: pos + Vec2::new(MARGIN, y),
            size: Vec2::new(width - 2.0 * MARGIN, BUTTON_HEIGHT),
        };
        MenuLayout {
            panel: MenuRect {
                pos,
                size: Vec2::new(width, PANEL_HEIGHT),
            },
            resume: button(96.0),
            quit: button(152.0),
        }
    }

    /// The button under `p`.
    pub fn button_at(&self, p: Vec2) -> Option<MenuButton> {
        if self.resume.contains(p) {
            Some(MenuButton::Resume)
        } else if self.quit.contains(p) {
            Some(MenuButton::Quit)
        } else {
            None
        }
    }
}

/// The pause menu's state (see the module docs).
#[derive(Clone, Debug, PartialEq)]
pub struct PauseMenu {
    enabled: bool,
    open: bool,
    selected: MenuButton,
    hovered: Option<MenuButton>,
    /// Last pointer position, logical pixels (for clicks).
    pointer: Vec2,
}

impl PauseMenu {
    /// A closed menu; `enabled` says whether Escape opens it (see
    /// [`menu_enabled`]).
    pub fn new(enabled: bool) -> PauseMenu {
        PauseMenu {
            enabled,
            open: false,
            selected: MenuButton::Resume,
            hovered: None,
            pointer: Vec2::ZERO,
        }
    }

    /// Escape opens this menu.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Changes whether Escape opens the menu (after hot reload changed the
    /// scripts or input actions). An open menu stays open until closed.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// The menu is showing (and the game paused).
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The highlighted button (keyboard selection, or the hovered one).
    pub fn highlighted(&self) -> MenuButton {
        self.hovered.unwrap_or(self.selected)
    }

    fn open(&mut self) -> MenuAction {
        self.open = true;
        self.selected = MenuButton::Resume;
        self.hovered = None;
        MenuAction::Opened
    }

    fn activate(&mut self, button: MenuButton) -> MenuAction {
        match button {
            MenuButton::Resume => {
                self.open = false;
                MenuAction::Resumed
            }
            MenuButton::Quit => MenuAction::Quit,
        }
    }

    /// A key was pressed (not an auto-repeat). `None`: the key belongs to
    /// the game. `Some(action)`: the menu took it. While the menu is open
    /// it takes every key: Escape resumes, Up/Down/Tab (or W/S) move the
    /// selection, Enter/Space activate it. Quitting always takes two
    /// steps (select Quit, then confirm), so a stray key never ends the
    /// game.
    pub fn key_pressed(&mut self, key: Key, text_input_active: bool) -> Option<MenuAction> {
        if !self.open {
            return (self.enabled && key == Key::Escape && !text_input_active).then(|| self.open());
        }
        self.hovered = None;
        Some(match key {
            Key::Escape => self.activate(MenuButton::Resume),
            Key::Enter | Key::Space => self.activate(self.selected),
            Key::Up | Key::Down | Key::Tab | Key::W | Key::S => {
                self.selected = match self.selected {
                    MenuButton::Resume => MenuButton::Quit,
                    MenuButton::Quit => MenuButton::Resume,
                };
                MenuAction::None
            }
            _ => MenuAction::None,
        })
    }

    /// The pointer moved to `pos` (logical pixels) on a `screen`-sized
    /// window.
    pub fn pointer_moved(&mut self, pos: Vec2, screen: Vec2) {
        self.pointer = pos;
        if self.open {
            self.hovered = MenuLayout::for_screen(screen).button_at(pos);
        }
    }

    /// A mouse click at `pos`. `None`: the click belongs to the game (the
    /// menu is closed). Clicks outside the buttons are swallowed.
    pub fn clicked(&mut self, pos: Vec2, screen: Vec2) -> Option<MenuAction> {
        if !self.open {
            return None;
        }
        Some(match MenuLayout::for_screen(screen).button_at(pos) {
            Some(button) => self.activate(button),
            None => MenuAction::None,
        })
    }

    /// HUD commands drawing the menu over the game (empty while closed).
    pub fn commands(&self, screen: Vec2) -> Vec<UiCommand> {
        if !self.open {
            return Vec::new();
        }
        let layout = MenuLayout::for_screen(screen);
        let panel = layout.panel;
        let centre_x = panel.pos.x + panel.size.x * 0.5;
        let text = |text: &str, y: f32, size: f32, color: Vec4| UiCommand::Text {
            text: text.into(),
            pos: Vec2::new(centre_x, y),
            size,
            color,
            align: TextAlign::Center,
        };
        let mut out = vec![
            UiCommand::Rect {
                pos: Vec2::ZERO,
                size: screen.max(Vec2::ONE),
                color: Vec4::new(0.0, 0.0, 0.0, 0.55),
            },
            UiCommand::Rect {
                pos: panel.pos,
                size: panel.size,
                color: Vec4::new(0.08, 0.08, 0.1, 0.94),
            },
            text(
                "Paused",
                panel.pos.y + 22.0,
                34.0,
                Vec4::new(1.0, 1.0, 1.0, 1.0),
            ),
            text(
                "Esc resumes · Enter chooses",
                panel.pos.y + 64.0,
                15.0,
                Vec4::new(0.7, 0.7, 0.75, 1.0),
            ),
        ];
        for (button, rect, label) in [
            (MenuButton::Resume, layout.resume, "Resume"),
            (MenuButton::Quit, layout.quit, "Quit game"),
        ] {
            let color = if self.highlighted() == button {
                Vec4::new(0.88, 0.44, 0.13, 1.0)
            } else {
                Vec4::new(0.2, 0.2, 0.24, 1.0)
            };
            out.push(UiCommand::Rect {
                pos: rect.pos,
                size: rect.size,
                color,
            });
            out.push(text(
                label,
                rect.pos.y + (rect.size.y - 20.0) * 0.5,
                20.0,
                Vec4::ONE,
            ));
        }
        out
    }

    /// The last pointer position given to [`PauseMenu::pointer_moved`].
    pub fn pointer(&self) -> Vec2 {
        self.pointer
    }
}

/// One input event as the pause menu sees it; the host maps its window
/// events to these (see `ember-player`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MenuInput {
    /// A key went down; `key` is `None` for keys the engine does not know.
    KeyPressed {
        /// The key.
        key: Option<Key>,
        /// An auto-repeat of a held key.
        repeat: bool,
    },
    /// A key went up.
    KeyReleased,
    /// The pointer moved to this position (logical pixels).
    PointerMoved(Vec2),
    /// A mouse button went down at the last pointer position.
    MousePressed,
    /// A mouse button went up.
    MouseReleased,
    /// Wheel scrolling or IME text.
    ScrollOrText,
    /// Anything else (resizing, focus, redraws).
    Other,
}

/// What the host does with an input event after [`route_input`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Routing {
    /// Give it to the game as usual.
    Forward,
    /// The menu took it: drop it (redraw, the highlight may have moved).
    Swallow,
    /// The menu opened; the game is paused now. Drop the event.
    Pause,
    /// The menu closed; the game runs again. Drop the event.
    Resume,
    /// Quit was chosen: exit.
    Quit,
}

/// Offers an input event to the menu and pauses or resumes `sim` to match.
///
/// While the menu is closed everything goes to the game except an Escape
/// press that opens it. While open, presses, clicks, scrolling and text
/// are the menu's; key and mouse *releases* and pointer motion still reach
/// the game, so a key held when the menu opened is not stuck down after
/// Resume. What does reach the paused game is turned into held state
/// without edges by [`advance`], so nothing arrives as a press later.
/// Pausing uses [`Simulation::set_paused`], which leaves the game's own
/// time scale (and a pause of its own at scale 0) alone.
pub fn route_input(menu: &mut PauseMenu, sim: &mut Simulation, input: MenuInput) -> Routing {
    let open = menu.is_open();
    let screen = sim.state.screen_size;
    let action = match input {
        MenuInput::KeyPressed {
            key: Some(key),
            repeat: false,
        } => {
            // Escape belongs to a text field being edited or an open dropdown list.
            let ui_keys =
                ime_request(&sim.state).allowed || sim.state.ui_system.open_dropdown().is_some();
            menu.key_pressed(key, ui_keys)
        }
        MenuInput::KeyPressed { .. } | MenuInput::ScrollOrText if open => Some(MenuAction::None),
        MenuInput::PointerMoved(pos) => {
            menu.pointer_moved(pos, screen);
            None
        }
        MenuInput::MousePressed => menu.clicked(menu.pointer(), screen),
        _ => None,
    };
    match action {
        None => Routing::Forward,
        Some(MenuAction::None) => Routing::Swallow,
        Some(MenuAction::Opened) => {
            sim.set_paused(true);
            Routing::Pause
        }
        Some(MenuAction::Resumed) => {
            sim.set_paused(false);
            Routing::Resume
        }
        Some(MenuAction::Quit) => Routing::Quit,
    }
}

/// Runs one host frame of `real_dt` seconds: a normal [`Simulation::frame`],
/// or, while the menu keeps the game paused, only absorbs the input given to
/// it ([`Simulation::absorb_paused_input`]) and keeps unpausable audio
/// going ([`Simulation::idle_audio`]). An online game never pauses (the
/// others play on, and a peer that stops answering is dropped): the menu
/// opens over the running game, as in every online game.
pub fn advance(sim: &mut Simulation, real_dt: f64) {
    if sim.is_paused() && !sim.state.net.is_active() {
        sim.absorb_paused_input();
        sim.idle_audio(real_dt);
    } else {
        sim.frame(real_dt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_core::assets::FsAssetSource;

    const SCREEN: Vec2 = Vec2::new(1280.0, 720.0);

    fn open_menu() -> PauseMenu {
        let mut m = PauseMenu::new(true);
        assert_eq!(m.key_pressed(Key::Escape, false), Some(MenuAction::Opened));
        m
    }

    #[test]
    fn escape_opens_and_closes_the_menu() {
        let mut m = PauseMenu::new(true);
        assert!(!m.is_open());
        // Other keys belong to the game while closed.
        assert_eq!(m.key_pressed(Key::Space, false), None);
        assert_eq!(m.key_pressed(Key::Escape, false), Some(MenuAction::Opened));
        assert!(m.is_open());
        assert_eq!(m.highlighted(), MenuButton::Resume);
        // While open the menu swallows every key.
        assert_eq!(m.key_pressed(Key::A, false), Some(MenuAction::None));
        assert_eq!(m.key_pressed(Key::Escape, false), Some(MenuAction::Resumed));
        assert!(!m.is_open());
    }

    #[test]
    fn a_disabled_menu_or_a_text_edit_leaves_escape_to_the_game() {
        let mut off = PauseMenu::new(false);
        assert_eq!(off.key_pressed(Key::Escape, false), None);
        assert!(!off.is_open());
        assert!(off.commands(SCREEN).is_empty());
        let mut editing = PauseMenu::new(true);
        assert_eq!(editing.key_pressed(Key::Escape, true), None);
        assert!(!editing.is_open());
    }

    #[test]
    fn keyboard_selects_and_activates_buttons() {
        let mut m = open_menu();
        assert_eq!(m.key_pressed(Key::Down, false), Some(MenuAction::None));
        assert_eq!(m.highlighted(), MenuButton::Quit);
        assert_eq!(m.key_pressed(Key::Enter, false), Some(MenuAction::Quit));
        let mut m = open_menu();
        m.key_pressed(Key::Tab, false);
        m.key_pressed(Key::Tab, false);
        assert_eq!(m.highlighted(), MenuButton::Resume);
        assert_eq!(m.key_pressed(Key::Space, false), Some(MenuAction::Resumed));
        // Q (or any other key) never quits by itself.
        let mut m = open_menu();
        assert_eq!(m.key_pressed(Key::Q, false), Some(MenuAction::None));
        assert!(m.is_open());
        assert_eq!(m.highlighted(), MenuButton::Resume);
        // Quit needs selecting, then confirming.
        m.key_pressed(Key::S, false);
        assert_eq!(m.key_pressed(Key::Enter, false), Some(MenuAction::Quit));
        // Reopening starts on Resume again.
        let mut m = open_menu();
        m.key_pressed(Key::Down, false);
        m.key_pressed(Key::Escape, false);
        m.key_pressed(Key::Escape, false);
        assert_eq!(m.highlighted(), MenuButton::Resume);
    }

    #[test]
    fn clicks_hit_the_buttons() {
        let mut m = PauseMenu::new(true);
        assert_eq!(m.clicked(Vec2::new(5.0, 5.0), SCREEN), None, "closed");
        m.key_pressed(Key::Escape, false);
        let layout = MenuLayout::for_screen(SCREEN);
        let centre = |r: MenuRect| r.pos + r.size * 0.5;
        m.pointer_moved(centre(layout.quit), SCREEN);
        assert_eq!(m.highlighted(), MenuButton::Quit);
        assert_eq!(
            m.clicked(Vec2::new(2.0, 2.0), SCREEN),
            Some(MenuAction::None),
            "outside the buttons: swallowed"
        );
        assert!(m.is_open());
        assert_eq!(
            m.clicked(centre(layout.resume), SCREEN),
            Some(MenuAction::Resumed)
        );
        assert!(!m.is_open());
        m.key_pressed(Key::Escape, false);
        assert_eq!(
            m.clicked(centre(layout.quit), SCREEN),
            Some(MenuAction::Quit)
        );
    }

    #[test]
    fn layout_fits_small_and_odd_windows() {
        for screen in [
            SCREEN,
            Vec2::new(200.0, 150.0),
            Vec2::new(0.0, 0.0),
            Vec2::new(3840.0, 2160.0),
        ] {
            let l = MenuLayout::for_screen(screen);
            assert!(l.panel.pos.x >= 0.0 && l.panel.pos.y >= 0.0, "{screen}");
            assert!(l.resume.pos.y + l.resume.size.y <= l.quit.pos.y);
            assert!(
                l.quit.pos.y + l.quit.size.y <= l.panel.pos.y + l.panel.size.y,
                "{screen}"
            );
            assert!(l.resume.size.x > 0.0);
            assert_eq!(l.button_at(l.panel.pos), None);
        }
        let l = MenuLayout::for_screen(SCREEN);
        assert_eq!(l.panel.pos.x + l.panel.size.x * 0.5, 640.0, "centred");
    }

    #[test]
    fn commands_draw_the_menu_with_the_highlight() {
        let mut m = open_menu();
        let cmds = m.commands(SCREEN);
        let texts: Vec<&str> = cmds
            .iter()
            .filter_map(|c| match c {
                UiCommand::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            [
                "Paused",
                "Esc resumes · Enter chooses",
                "Resume",
                "Quit game"
            ]
        );
        let fill = |cmds: &[UiCommand], i: usize| match &cmds[i] {
            UiCommand::Rect { color, .. } => *color,
            other => panic!("{other:?}"),
        };
        // Rects: dim, panel, Resume button (index 4), Quit button (6).
        let resume_before = fill(&cmds, 4);
        m.key_pressed(Key::Down, false);
        let cmds = m.commands(SCREEN);
        assert_ne!(fill(&cmds, 4), resume_before);
        assert_eq!(fill(&cmds, 6), resume_before, "the highlight moved");
    }

    #[test]
    fn scripts_that_use_escape_are_recognised() {
        for (src, line, what) in [
            (
                "fn on_update(dt: float) { if input.key_pressed(\"escape\") { } }",
                1,
                "calls `input.key_pressed(\"escape\")`",
            ),
            (
                "fn on_update(dt: float) {\n\n  if input.key_down( \"Esc\" ) { }\n}",
                3,
                "calls `input.key_down(\"Esc\")`",
            ),
            (
                "fn on_start() {\n input.add_binding(\"pause\", \"key:Escape\")\n}",
                2,
                "uses the binding \"key:Escape\"",
            ),
            // Binding strings count anywhere (kept in a constant first).
            (
                "const PAUSE: str = \"key:Escape\"",
                1,
                "uses the binding \"key:Escape\"",
            ),
            (
                "fn on_update(dt: float) { let b = input.pressed_binding_except([\"key:Escape\"]) }",
                1,
                "uses the binding",
            ),
            (
                "// nothing\nfn on_ui_cancel(e: entity) { }",
                2,
                "on_ui_cancel",
            ),
        ] {
            let found = script_escape_use(src).unwrap_or_else(|| panic!("{src}"));
            assert_eq!(found.line, line, "{src}");
            assert!(found.what.contains(what), "{src}: {found:?}");
        }
        for src in [
            "",
            "// press escape to quit\nfn on_start() {}",
            "fn on_start() { print(\"escape the maze\") }",
            // Key names outside `input.*` calls are just text.
            "fn on_start() { let label = \"Esc\" }",
            "fn on_start() { ui.set_text(e, \"Escape\") }",
            "fn on_start() { print(str_upper(\"escape\")) }",
            "fn on_update(dt: float) { if input.key_pressed(name(\"esc\")) { } }",
            "fn on_start() { input.add_binding(\"jump\", \"key:Space\") }",
            "fn on_start() { let on_ui_cancel = 1 }",
            "fn on_update(dt: float) { if input.key_pressed(\"Enter\") { } }",
        ] {
            assert_eq!(script_escape_use(src), None, "{src}");
        }
    }

    #[test]
    fn projects_that_use_escape_keep_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
        std::fs::write(dir.path().join("scripts/a.spk"), "fn on_start() {}").unwrap();
        let assets = FsAssetSource::new(dir.path());
        let none = ActionMap::new();
        assert_eq!(escape_use(&assets, &none), None);
        assert!(menu_enabled(EscapeMenu::Auto, None));
        assert!(describe_choice(EscapeMenu::Auto, None).contains("File → Project Settings"));

        std::fs::write(
            dir.path().join("scripts/pause.spk"),
            "fn on_update(dt: float) { if input.key_pressed(\"Escape\") { } }",
        )
        .unwrap();
        let why = escape_use(&assets, &none).unwrap();
        assert_eq!(
            why,
            "scripts/pause.spk line 1 calls `input.key_pressed(\"Escape\")`"
        );
        assert!(
            describe_choice(EscapeMenu::Auto, Some(&why))
                .contains("because scripts/pause.spk line 1")
        );
        assert!(!menu_enabled(EscapeMenu::Auto, Some(&why)));
        assert!(menu_enabled(EscapeMenu::Always, Some(&why)));
        assert!(!menu_enabled(EscapeMenu::Off, None));
        assert!(describe_choice(EscapeMenu::Auto, Some(&why)).contains("Project Settings"));
        assert!(describe_choice(EscapeMenu::Off, None).contains("Off"));
        assert!(describe_choice(EscapeMenu::Always, Some(&why)).contains("Always"));

        let actions =
            ActionMap::from_ron("(actions: {\"pause\": (bindings: [Key(Escape)])})").unwrap();
        let why = escape_use(&FsAssetSource::new(dir.path().join("none")), &actions).unwrap();
        assert!(why.contains("`pause`"), "{why}");

        // The whole decision, from the project's files.
        let choice = escape_choice(&assets, "input.ron", EscapeMenu::Auto);
        assert!(!choice.menu);
        assert!(
            choice.note.contains("scripts/pause.spk line 1"),
            "{choice:?}"
        );
        std::fs::remove_file(dir.path().join("scripts/pause.spk")).unwrap();
        assert!(escape_choice(&assets, "input.ron", EscapeMenu::Auto).menu);
        // A broken action map counts as empty: the scripts still decide.
        std::fs::write(dir.path().join("input.ron"), "(actions: {").unwrap();
        assert!(escape_choice(&assets, "input.ron", EscapeMenu::Auto).menu);
        std::fs::write(
            dir.path().join("input.ron"),
            "(actions: {\"back\": (bindings: [Key(Escape)])})",
        )
        .unwrap();
        let choice = escape_choice(&assets, "input.ron", EscapeMenu::Auto);
        assert!(!choice.menu && choice.note.contains("`back`"), "{choice:?}");
        assert!(escape_choice(&assets, "input.ron", EscapeMenu::Always).menu);
    }
}
