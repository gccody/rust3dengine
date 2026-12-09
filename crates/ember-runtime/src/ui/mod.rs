//! Retained game UI: layout, drawing, pointer and keyboard interaction, and widget events for
//! the UI entities of `ember_core::ui`.
//!
//! Each frame runs in two halves around the game's scripts:
//!
//! 1. [`begin_frame`] (before physics and `on_update`): the pointer and keys are hit-tested
//!    against the layout the player saw last frame. Widgets react (hover, press, click, drag,
//!    typing, navigation), their values are written back to their components, and
//!    [`UiEvent`]s are queued; the simulation then calls the `on_ui_*` hooks. Clicks that land
//!    on UI are *captured*: until the button is released, `input.mouse_*` report it as up to
//!    scripts, so a click on a button never also fires the player's weapon, and a focused text
//!    field captures the keyboard the same way.
//! 2. [`end_frame`] (after the scripts and animation): the layout is recomputed from the
//!    current world ([`layout`]) and drawn into HUD commands ([`draw`]), around the frame's
//!    immediate-mode `ui.*` commands (canvases with a negative sort order below them, the
//!    others above).
//!
//! Every host (player window, editor viewport, headless screenshots) renders the resulting
//! [`crate::hud::UiCommand`]s, so UI needs no host-specific code beyond feeding the DPI scale
//! factor ([`crate::GameState::scale_factor`]) and typed text (`InputState::push_text`, the
//! same stream scripts read with `input.text()`).
//!
//! Coordinates are the HUD's *logical* pixels (`GameState::screen_size`); hosts scale the
//! commands to physical pixels. Text is measured at its physical size so wrap points and
//! ellipses match what the host finally rasterizes.

pub mod bidi;
pub mod clip;
pub mod draw;
pub mod dropdown;
pub mod image;
mod interact;
pub mod layout;
pub mod nav;
pub mod text;
pub mod text_edit;

use ember_core::assets::AssetSource;
use ember_core::glam::Vec2;
use ember_core::input::{InputState, MouseButton};
use ember_core::ui::{UiButton, UiDropdown, UiSlider, UiTextField, UiToggle};
use ember_core::{EntityId, World};
use ember_renderer::CameraDesc;

pub use interact::{begin_frame, end_frame, quantize_slider};

use self::draw::FieldPlacement;
use self::layout::{ComputedLayout, LayoutParams, Rect2, UiResources};
use self::nav::NavBindings;
use self::text_edit::TextEdit;
use crate::hud::UiCommand;

/// Something that happened to a UI element this frame. Delivered to the `on_ui_*` hooks of
/// the element's script, or of its nearest ancestor whose script defines the hook.
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    /// A button (or toggle) was clicked or submitted: `on_ui_click(e)`.
    Click(EntityId),
    /// The pointer entered (`true`) or left a widget: `on_ui_hover(e, entered)`.
    Hover(EntityId, bool),
    /// A slider's value or a toggle's state (1 or 0) changed: `on_ui_value_changed(e, value)`.
    ValueChanged(EntityId, f32),
    /// A text field's text was edited: `on_ui_text_changed(e, text)`.
    TextChanged(EntityId, String),
    /// Enter was pressed in a text field: `on_ui_submit(e, text)`.
    Submit(EntityId, String),
    /// A widget gained (`true`) or lost keyboard focus: `on_ui_focus(e, focused)`.
    Focus(EntityId, bool),
    /// Cancel (Escape) was pressed while a widget had focus: `on_ui_cancel(e)`.
    Cancel(EntityId),
    /// A dropdown's selection changed (new index and option text; `-1` and `""` when
    /// cleared): `on_ui_selection_changed(e, index, text)`.
    SelectionChanged(EntityId, i32, String),
}

impl UiEvent {
    /// The element the event is about.
    pub fn entity(&self) -> EntityId {
        match self {
            UiEvent::Click(e)
            | UiEvent::Hover(e, _)
            | UiEvent::ValueChanged(e, _)
            | UiEvent::TextChanged(e, _)
            | UiEvent::Submit(e, _)
            | UiEvent::Focus(e, _)
            | UiEvent::Cancel(e)
            | UiEvent::SelectionChanged(e, _, _) => *e,
        }
    }
}

/// An ongoing pointer drag.
#[derive(Clone, Debug, PartialEq)]
enum Drag {
    /// Dragging a slider's value.
    Slider(EntityId),
    /// Pressed inside a scroll view: becomes a scroll once the pointer moved far enough.
    Scroll {
        view: EntityId,
        start: Vec2,
        start_offset: Vec2,
        active: bool,
    },
    /// Selecting text in a text field.
    Select(EntityId),
}

/// State of the immediate-mode `ui.button` helper.
#[derive(Clone, Debug, Default)]
struct Immediate {
    /// Id of the button held down.
    pressed: Option<String>,
    /// Button rects drawn this frame / last frame (pointer capture for the next press).
    rects_now: Vec<Rect2>,
    rects_prev: Vec<Rect2>,
    /// An immediate button is under the pointer this frame.
    hover_now: bool,
}

/// The retained UI of a running game (owned by [`crate::GameState`]).
pub struct UiSystem {
    /// Fonts, images and text measurement.
    pub resources: UiResources,
    /// Keys that navigate the UI.
    pub nav: NavBindings,
    /// Text copied with Ctrl+C / Ctrl+X in a text field (hosts may sync it with the OS
    /// clipboard).
    pub clipboard: String,
    layout: Option<ComputedLayout>,
    hovered: Option<EntityId>,
    pressed: Option<EntityId>,
    focus: Option<EntityId>,
    pointer_over: bool,
    captured: u8,
    release_pending: u8,
    scroll_consumed: bool,
    /// A text field had the keyboard when this frame started (keys stay hidden from scripts
    /// for the rest of the frame even if Enter or Escape ended the editing).
    keys_consumed: bool,
    drag: Option<Drag>,
    edit: Option<TextEdit>,
    field_scroll: f32,
    field_placement: Option<FieldPlacement>,
    field_font: Option<text::UiFont>,
    field_font_px: f32,
    field_password: bool,
    field_direction: ember_core::ui::UiTextDirection,
    repeat: Option<(ember_core::input::Key, f64)>,
    time: f64,
    caret_epoch: f64,
    /// The open dropdown list (at most one at a time).
    dropdown: Option<dropdown::OpenList>,
    events: Vec<UiEvent>,
    pending: Vec<UiEvent>,
    immediate: Immediate,
}

impl std::fmt::Debug for UiSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiSystem")
            .field("nodes", &self.layout.as_ref().map_or(0, |l| l.nodes.len()))
            .field("focus", &self.focus)
            .field("hovered", &self.hovered)
            .finish_non_exhaustive()
    }
}

impl Default for UiSystem {
    fn default() -> Self {
        Self {
            resources: UiResources::default(),
            nav: NavBindings::default(),
            clipboard: String::new(),
            layout: None,
            hovered: None,
            pressed: None,
            focus: None,
            pointer_over: false,
            captured: 0,
            release_pending: 0,
            scroll_consumed: false,
            keys_consumed: false,
            drag: None,
            edit: None,
            field_scroll: 0.0,
            field_placement: None,
            field_font: None,
            field_font_px: 16.0,
            field_password: false,
            field_direction: ember_core::ui::UiTextDirection::Auto,
            repeat: None,
            time: 0.0,
            caret_epoch: 0.0,
            dropdown: None,
            events: Vec::new(),
            pending: Vec::new(),
            immediate: Immediate::default(),
        }
    }
}

fn button_bit(b: MouseButton) -> u8 {
    1u8 << (b.index().min(7) as u8)
}

impl UiSystem {
    /// Does a text field want typed text (hosts may enable IME while it does)?
    pub fn wants_text_input(&self) -> bool {
        self.edit.is_some()
    }

    /// Is the pointer over a UI element that receives hits (or an immediate-mode button)?
    pub fn pointer_over_ui(&self) -> bool {
        self.pointer_over || self.immediate.hover_now
    }

    /// Is `button` held down after being pressed on the UI? Scripts see such buttons as up.
    pub fn mouse_captured(&self, button: MouseButton) -> bool {
        self.captured & button_bit(button) != 0
    }

    /// Did the UI consume this frame's mouse wheel (scrolling a scroll view)?
    pub fn scroll_consumed(&self) -> bool {
        self.scroll_consumed
    }

    /// Does a focused text field capture the keyboard? Scripts see keys as up while it does.
    pub fn keyboard_captured(&self) -> bool {
        self.edit.is_some() || self.keys_consumed
    }

    /// The input with what the UI consumed removed (captured mouse buttons, the keyboard
    /// while a text field is edited, the wheel that scrolled a scroll view), or `None` when
    /// the UI consumed nothing.
    pub fn unconsumed_input(&self, input: &InputState) -> Option<InputState> {
        let mouse: Vec<MouseButton> = MouseButton::ALL
            .iter()
            .copied()
            .filter(|b| self.mouse_captured(*b))
            .collect();
        let keyboard = self.keyboard_captured();
        if mouse.is_empty() && !keyboard && !self.scroll_consumed {
            return None;
        }
        Some(input.without(&mouse, keyboard, self.scroll_consumed))
    }

    /// The focused element.
    pub fn focused(&self) -> Option<EntityId> {
        self.focus
    }

    /// The widget under the pointer.
    pub fn hovered(&self) -> Option<EntityId> {
        self.hovered
    }

    /// The widget held down by the pointer.
    pub fn pressed(&self) -> Option<EntityId> {
        self.pressed
    }

    /// This frame's events (in the order they happened).
    pub fn events(&self) -> &[UiEvent] {
        &self.events
    }

    /// Was `e` clicked this frame?
    pub fn clicked(&self, e: EntityId) -> bool {
        self.events.contains(&UiEvent::Click(e))
    }

    /// The layout the player currently sees (computed at the end of the last frame).
    pub fn layout(&self) -> Option<&ComputedLayout> {
        self.layout.as_ref()
    }

    /// The dropdown whose list is open.
    pub fn open_dropdown(&self) -> Option<EntityId> {
        self.dropdown.as_ref().map(|d| d.entity)
    }

    /// The open dropdown list (its rows' geometry: [`dropdown::geometry`]).
    pub fn open_list(&self) -> Option<&dropdown::OpenList> {
        self.dropdown.as_ref()
    }

    /// Opens (`true`) or closes dropdown `e`'s list. Opening closes any other open list;
    /// a dropdown that is not interactable cannot open.
    pub fn set_dropdown_open(
        &mut self,
        world: &World,
        e: EntityId,
        open: bool,
    ) -> Result<(), String> {
        let Some(d) = world.get::<UiDropdown>(e) else {
            return Err(format!("entity {e} is not a dropdown"));
        };
        if !open {
            if self.open_dropdown() == Some(e) {
                self.dropdown = None;
            }
            return Ok(());
        }
        if !d.interactable || !world.is_active(e) {
            return Err(format!("dropdown {e} is not interactable"));
        }
        if self.open_dropdown() != Some(e) {
            self.dropdown = Some(dropdown::OpenList::new(e, &d));
        }
        Ok(())
    }

    /// Caret and selection (character indices) of the focused text field.
    pub fn text_edit(&self) -> Option<(usize, (usize, usize))> {
        self.edit.as_ref().map(|e| (e.caret(), e.selection()))
    }

    /// Focuses `target` (or clears the focus): `on_ui_focus` runs at the start of the next
    /// frame. Only interactive widgets can be focused.
    pub fn set_focus(&mut self, world: &World, target: Option<EntityId>) -> Result<(), String> {
        if let Some(e) = target
            && !is_widget(world, e)
        {
            return Err(format!(
                "entity {e} is not an interactive UI element (button, toggle, slider, text field or dropdown)"
            ));
        }
        let mut events = Vec::new();
        self.change_focus(world, target, false, &mut events);
        self.pending.extend(events);
        Ok(())
    }

    fn change_focus(
        &mut self,
        world: &World,
        target: Option<EntityId>,
        from_pointer: bool,
        events: &mut Vec<UiEvent>,
    ) {
        if self.focus == target {
            return;
        }
        if let Some(old) = self.focus.take() {
            events.push(UiEvent::Focus(old, false));
        }
        if self
            .dropdown
            .as_ref()
            .is_some_and(|d| Some(d.entity) != target)
        {
            self.dropdown = None;
        }
        self.edit = None;
        self.field_scroll = 0.0;
        self.field_placement = None;
        self.focus = target;
        if let Some(e) = target {
            if let Some(f) = world.get::<UiTextField>(e)
                && f.interactable
            {
                let mut edit = TextEdit::new(&f.text, f.max_length as usize, f.content);
                if !from_pointer {
                    edit.select_all();
                }
                self.edit = Some(edit);
                self.caret_epoch = self.time;
            }
            events.push(UiEvent::Focus(e, true));
        }
    }

    pub(crate) fn immediate_hover(&mut self) {
        self.immediate.hover_now = true;
    }

    pub(crate) fn immediate_rect(&mut self, r: Rect2) {
        if self.immediate.rects_now.len() < 1024 {
            self.immediate.rects_now.push(r);
        }
    }

    pub(crate) fn immediate_press(&mut self, id: &str) {
        self.immediate.pressed = Some(id.to_string());
    }

    pub(crate) fn immediate_pressed(&self) -> Option<&str> {
        self.immediate.pressed.as_deref()
    }

    /// Forgets the layout and interaction state (e.g. after a scene change).
    pub fn reset(&mut self) {
        let resources = std::mem::take(&mut self.resources);
        let nav = std::mem::take(&mut self.nav);
        let clipboard = std::mem::take(&mut self.clipboard);
        *self = Self {
            resources,
            nav,
            clipboard,
            ..Self::default()
        };
    }
}

/// Is `e` a button, toggle, slider, text field or dropdown?
pub fn is_widget(world: &World, e: EntityId) -> bool {
    world.has::<UiButton>(e)
        || world.has::<UiToggle>(e)
        || world.has::<UiSlider>(e)
        || world.has::<UiTextField>(e)
        || world.has::<UiDropdown>(e)
}

/// Whether widget `e` is interactable by its own flag.
pub fn widget_interactable(world: &World, e: EntityId) -> Option<bool> {
    if let Some(b) = world.get::<UiButton>(e) {
        return Some(b.interactable);
    }
    if let Some(t) = world.get::<UiToggle>(e) {
        return Some(t.interactable);
    }
    if let Some(s) = world.get::<UiSlider>(e) {
        return Some(s.interactable);
    }
    if let Some(d) = world.get::<UiDropdown>(e) {
        return Some(d.interactable);
    }
    world.get::<UiTextField>(e).map(|f| f.interactable)
}

/// Lays out and draws `world`'s UI without any interaction state (the editor's edit-mode
/// preview and screenshots). With `placeholders`, empty texts show a faint placeholder
/// naming their entity (see [`draw::VisualState::placeholders`]), since the game usually
/// fills them at runtime; without, the UI looks exactly as the game draws it.
pub fn preview(
    world: &World,
    assets: &dyn AssetSource,
    resources: &mut UiResources,
    screen: Vec2,
    dpi: f32,
    camera: &CameraDesc,
    placeholders: bool,
) -> (ComputedLayout, Vec<UiCommand>) {
    let layout = layout::compute_layout(
        world,
        assets,
        resources,
        &LayoutParams {
            screen,
            dpi,
            camera,
        },
    );
    let out = draw::draw(
        world,
        assets,
        resources,
        &layout,
        &draw::VisualState {
            placeholders,
            ..draw::VisualState::default()
        },
    );
    let mut cmds = out.below;
    cmds.extend(out.above);
    (layout, cmds)
}
