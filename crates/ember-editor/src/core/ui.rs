//! Editor-side game UI tools: creating UI elements from presets, computing the layout for any
//! screen size (rects for selection outlines, anchors and handles), picking UI under a point,
//! moving/resizing rects, anchor presets and native sizes.
//!
//! Everything works on the active world (the edited scene, or the running game in play mode)
//! through [`EditorCore::edit`], so every change is undoable in edit mode, and every operation
//! is reachable over RPC (`ui.*` methods) for the GUI and for automated tests. Coordinates
//! passed in and out are screen pixels of a game view of the given size, the same space the
//! game's pointer uses, so the GUI only has to offset them by the viewport's origin.

use ember_runtime::core::glam::{Affine2, Vec2, Vec3, Vec4};
use ember_runtime::core::ui::{
    UiAlign, UiButton, UiCanvas, UiContentFit, UiDropdown, UiFit, UiHAlign, UiImage, UiLayout,
    UiLayoutKind, UiRect, UiRenderMode, UiScrollView, UiSlider, UiText, UiTextField,
    UiTextOverflow, UiToggle, UiVAlign,
};
use ember_runtime::core::{EntityId, Transform, World};
use ember_runtime::hud::UiCommand;
use ember_runtime::render::game_camera;
use ember_runtime::renderer::CameraDesc;
use ember_runtime::ui::layout::{
    AnchorPreset, ComputedLayout, LayoutParams, Rect2, anchored_rect, apply_anchor_preset,
    compute_layout, solve_position_size,
};
use serde_json::{Value, json};

use super::{EditorCore, EditorResult, invalid};

/// Things the editor can create in one step (the "Create > UI" menu).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiPreset {
    /// A screen-overlay canvas scaled to a 1920×1080 reference.
    Canvas,
    /// A world-space canvas with a panel (diegetic UI, health bars).
    WorldCanvas,
    /// A rounded, translucent background.
    Panel,
    /// A text label (outlined, so it reads over any background).
    Text,
    /// A big outlined score / timer text anchored to the top-left corner of the screen.
    HudText,
    /// An image.
    Image,
    /// A button with a label.
    Button,
    /// A checkbox with a label.
    Toggle,
    /// A slider with track, fill and handle.
    Slider,
    /// A single-line text input.
    TextField,
    /// A dropdown: a field showing the selected option, with a list that opens on click.
    Dropdown,
    /// A clipped, scrollable list.
    ScrollView,
    /// A column layout.
    VerticalLayout,
    /// A row layout.
    HorizontalLayout,
    /// A grid layout.
    GridLayout,
}

impl UiPreset {
    /// Every preset, in menu order.
    pub const ALL: [UiPreset; 15] = [
        UiPreset::Canvas,
        UiPreset::WorldCanvas,
        UiPreset::Panel,
        UiPreset::Text,
        UiPreset::HudText,
        UiPreset::Image,
        UiPreset::Button,
        UiPreset::Toggle,
        UiPreset::Slider,
        UiPreset::TextField,
        UiPreset::Dropdown,
        UiPreset::ScrollView,
        UiPreset::VerticalLayout,
        UiPreset::HorizontalLayout,
        UiPreset::GridLayout,
    ];

    /// snake_case name used over RPC.
    pub fn name(self) -> &'static str {
        match self {
            UiPreset::Canvas => "canvas",
            UiPreset::WorldCanvas => "world_canvas",
            UiPreset::Panel => "panel",
            UiPreset::Text => "text",
            UiPreset::HudText => "hud_text",
            UiPreset::Image => "image",
            UiPreset::Button => "button",
            UiPreset::Toggle => "toggle",
            UiPreset::Slider => "slider",
            UiPreset::TextField => "text_field",
            UiPreset::Dropdown => "dropdown",
            UiPreset::ScrollView => "scroll_view",
            UiPreset::VerticalLayout => "vertical_layout",
            UiPreset::HorizontalLayout => "horizontal_layout",
            UiPreset::GridLayout => "grid_layout",
        }
    }

    /// Menu label.
    pub fn label(self) -> &'static str {
        match self {
            UiPreset::Canvas => "UI Canvas",
            UiPreset::WorldCanvas => "World Space Canvas",
            UiPreset::Panel => "Panel",
            UiPreset::Text => "Text",
            UiPreset::HudText => "HUD Text",
            UiPreset::Image => "Image",
            UiPreset::Button => "Button",
            UiPreset::Toggle => "Toggle",
            UiPreset::Slider => "Slider",
            UiPreset::TextField => "Text Field",
            UiPreset::Dropdown => "Dropdown",
            UiPreset::ScrollView => "Scroll View",
            UiPreset::VerticalLayout => "Vertical Layout",
            UiPreset::HorizontalLayout => "Horizontal Layout",
            UiPreset::GridLayout => "Grid Layout",
        }
    }

    /// Parses [`UiPreset::name`] (or the label).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|p| p.name() == name || p.label().eq_ignore_ascii_case(name))
    }
}

const ACCENT: Vec4 = Vec4::new(0.95, 0.45, 0.15, 1.0);
const CONTROL: Vec4 = Vec4::new(0.22, 0.25, 0.32, 1.0);
const FIELD: Vec4 = Vec4::new(0.13, 0.15, 0.2, 1.0);

fn fixed(size: Vec2) -> UiRect {
    UiRect::centered(Vec2::ZERO, size)
}

fn stretch_inset(inset: Vec2) -> UiRect {
    UiRect {
        anchor_min: Vec2::ZERO,
        anchor_max: Vec2::ONE,
        size: -inset,
        ..UiRect::default()
    }
}

fn solid(color: Vec4, radius: f32) -> UiImage {
    UiImage {
        color,
        corner_radius: radius,
        ..UiImage::default()
    }
}

/// `text` with a dark outline `width` units thick and a soft drop shadow: readable over
/// any background (a white text over a bright sky disappears without them).
fn readable(text: UiText, width: f32) -> UiText {
    UiText {
        outline_width: width,
        outline_color: Vec4::new(0.0, 0.0, 0.0, 0.9),
        shadow_offset: Vec2::new(width * 0.75, width * 0.75),
        shadow_color: Vec4::new(0.0, 0.0, 0.0, 0.45),
        ..text
    }
}

fn label_text(text: &str, size: f32, align: UiHAlign) -> UiText {
    UiText {
        text: text.into(),
        size,
        align,
        valign: UiVAlign::Middle,
        wrap: false,
        ..UiText::default()
    }
}

fn err(e: impl ToString) -> super::EditorError {
    invalid(e.to_string())
}

fn spawn(w: &mut World, name: &str, parent: EntityId, rect: UiRect) -> EditorResult<EntityId> {
    let e = w.spawn_named(name);
    w.set_parent(e, Some(parent)).map_err(err)?;
    w.insert(e, rect).map_err(err)?;
    Ok(e)
}

fn put<T: Send + Sync + 'static>(w: &mut World, e: EntityId, c: T) -> EditorResult<()> {
    w.insert(e, c).map_err(err)
}

/// The topmost screen canvas that contains `e` (or is `e`).
fn canvas_above(world: &World, e: EntityId) -> Option<EntityId> {
    ember_runtime::bindings_ui::canvas_of(world, e)
}

/// The first root screen-overlay canvas, by id.
fn first_screen_canvas(world: &World) -> Option<EntityId> {
    let mut v: Vec<EntityId> = world
        .entities()
        .into_iter()
        .filter(|&e| {
            world.parent(e).is_none()
                && world
                    .get::<UiCanvas>(e)
                    .is_some_and(|c| c.render_mode == UiRenderMode::ScreenOverlay)
        })
        .collect();
    v.sort_unstable();
    v.first().copied()
}

/// Builds a preset under `parent` (which must be a canvas or UI element).
fn build(w: &mut World, preset: UiPreset, parent: EntityId) -> EditorResult<EntityId> {
    let root = match preset {
        UiPreset::Canvas | UiPreset::WorldCanvas => unreachable_preset(preset)?,
        UiPreset::Panel => {
            let e = spawn(w, "Panel", parent, fixed(Vec2::new(400.0, 300.0)))?;
            put(w, e, solid(Vec4::new(0.08, 0.09, 0.12, 0.92), 8.0))?;
            e
        }
        UiPreset::Text => {
            // Empty: most texts are filled by the game (scores, messages); the editor
            // previews an empty text as a faint `‹Text›` until one is typed. Outlined, so
            // white text stays readable over a bright sky or floor.
            let e = spawn(w, "Text", parent, fixed(Vec2::new(300.0, 60.0)))?;
            put(w, e, readable(label_text("", 36.0, UiHAlign::Center), 2.5))?;
            e
        }
        UiPreset::HudText => {
            // A score or timer: big, outlined, left-aligned in the top-left corner, with
            // a margin, growing to the right as the number gets longer.
            let rect = UiRect {
                anchor_min: Vec2::ZERO,
                anchor_max: Vec2::ZERO,
                pivot: Vec2::ZERO,
                position: Vec2::new(32.0, 24.0),
                size: Vec2::new(560.0, 72.0),
                ..UiRect::default()
            };
            let e = spawn(w, "HUD Text", parent, rect)?;
            put(
                w,
                e,
                readable(label_text("Score: 0", 56.0, UiHAlign::Left), 4.0),
            )?;
            e
        }
        UiPreset::Image => {
            let e = spawn(w, "Image", parent, fixed(Vec2::new(128.0, 128.0)))?;
            put(w, e, UiImage::default())?;
            e
        }
        UiPreset::Button => {
            let e = spawn(w, "Button", parent, fixed(Vec2::new(240.0, 64.0)))?;
            put(w, e, solid(CONTROL, 6.0))?;
            put(w, e, UiButton::default())?;
            let l = spawn(w, "Label", e, UiRect::stretch())?;
            put(w, l, label_text("Button", 28.0, UiHAlign::Center))?;
            e
        }
        UiPreset::Toggle => {
            let e = spawn(w, "Toggle", parent, fixed(Vec2::new(240.0, 40.0)))?;
            let bx = spawn(
                w,
                "Box",
                e,
                UiRect {
                    anchor_min: Vec2::new(0.0, 0.5),
                    anchor_max: Vec2::new(0.0, 0.5),
                    pivot: Vec2::new(0.0, 0.5),
                    size: Vec2::splat(32.0),
                    ..UiRect::default()
                },
            )?;
            put(w, bx, solid(FIELD, 4.0))?;
            let check = spawn(w, "Checkmark", bx, stretch_inset(Vec2::splat(10.0)))?;
            put(
                w,
                check,
                UiImage {
                    color: ACCENT,
                    raycast_target: false,
                    ..UiImage::default()
                },
            )?;
            let l = spawn(
                w,
                "Label",
                e,
                UiRect {
                    anchor_min: Vec2::ZERO,
                    anchor_max: Vec2::ONE,
                    pivot: Vec2::new(1.0, 0.5),
                    size: Vec2::new(-44.0, 0.0),
                    ..UiRect::default()
                },
            )?;
            put(w, l, label_text("Toggle", 24.0, UiHAlign::Left))?;
            put(
                w,
                e,
                UiToggle {
                    is_on: true,
                    graphic: check,
                    ..UiToggle::default()
                },
            )?;
            e
        }
        UiPreset::Slider => {
            let e = spawn(w, "Slider", parent, fixed(Vec2::new(300.0, 32.0)))?;
            let bar = |h: f32, inset: f32| UiRect {
                anchor_min: Vec2::new(0.0, 0.5),
                anchor_max: Vec2::new(1.0, 0.5),
                size: Vec2::new(-inset, h),
                ..UiRect::default()
            };
            let track = spawn(w, "Track", e, bar(8.0, 0.0))?;
            put(w, track, solid(FIELD, 4.0))?;
            let area = spawn(w, "Fill Area", e, bar(8.0, 20.0))?;
            let fill = spawn(w, "Fill", area, UiRect::stretch())?;
            put(w, fill, solid(ACCENT, 0.0))?;
            let handle_area = spawn(w, "Handle Area", e, stretch_inset(Vec2::new(20.0, 0.0)))?;
            let handle = spawn(w, "Handle", handle_area, fixed(Vec2::new(20.0, 0.0)))?;
            put(w, handle, solid(Vec4::ONE, 4.0))?;
            put(
                w,
                e,
                UiSlider {
                    value: 0.5,
                    fill,
                    handle,
                    ..UiSlider::default()
                },
            )?;
            e
        }
        UiPreset::TextField => {
            let e = spawn(w, "Text Field", parent, fixed(Vec2::new(320.0, 52.0)))?;
            put(w, e, solid(FIELD, 6.0))?;
            let t = spawn(w, "Text", e, stretch_inset(Vec2::new(24.0, 0.0)))?;
            put(w, t, label_text("", 24.0, UiHAlign::Left))?;
            put(
                w,
                e,
                UiTextField {
                    placeholder: "Enter text...".into(),
                    text_entity: t,
                    ..UiTextField::default()
                },
            )?;
            e
        }
        UiPreset::Dropdown => {
            let e = spawn(w, "Dropdown", parent, fixed(Vec2::new(320.0, 48.0)))?;
            put(w, e, solid(FIELD, 6.0))?;
            let label = spawn(
                w,
                "Label",
                e,
                UiRect {
                    anchor_min: Vec2::ZERO,
                    anchor_max: Vec2::ONE,
                    pivot: Vec2::new(0.0, 0.5),
                    position: Vec2::new(16.0, 0.0),
                    size: Vec2::new(-60.0, 0.0),
                    ..UiRect::default()
                },
            )?;
            put(
                w,
                label,
                UiText {
                    overflow: UiTextOverflow::Ellipsis,
                    ..label_text("", 24.0, UiHAlign::Left)
                },
            )?;
            let arrow = spawn(
                w,
                "Arrow",
                e,
                UiRect {
                    anchor_min: Vec2::new(1.0, 0.5),
                    anchor_max: Vec2::new(1.0, 0.5),
                    pivot: Vec2::new(1.0, 0.5),
                    position: Vec2::new(-14.0, 0.0),
                    size: Vec2::splat(24.0),
                    ..UiRect::default()
                },
            )?;
            put(
                w,
                arrow,
                UiText {
                    raycast_target: false,
                    ..label_text("▼", 16.0, UiHAlign::Center)
                },
            )?;
            put(
                w,
                e,
                UiDropdown {
                    options: vec!["Option A".into(), "Option B".into(), "Option C".into()],
                    value: 0,
                    label,
                    ..UiDropdown::default()
                },
            )?;
            e
        }
        UiPreset::ScrollView => {
            let e = spawn(w, "Scroll View", parent, fixed(Vec2::new(320.0, 240.0)))?;
            put(w, e, solid(Vec4::new(0.08, 0.09, 0.12, 0.9), 6.0))?;
            let content = spawn(
                w,
                "Content",
                e,
                UiRect {
                    anchor_min: Vec2::ZERO,
                    anchor_max: Vec2::new(1.0, 0.0),
                    pivot: Vec2::new(0.5, 0.0),
                    size: Vec2::ZERO,
                    ..UiRect::default()
                },
            )?;
            put(
                w,
                content,
                UiLayout {
                    kind: UiLayoutKind::Vertical,
                    padding: Vec4::splat(8.0),
                    spacing: Vec2::new(0.0, 8.0),
                    ..UiLayout::default()
                },
            )?;
            put(
                w,
                content,
                UiContentFit {
                    horizontal: UiFit::Unconstrained,
                    vertical: UiFit::Preferred,
                },
            )?;
            put(
                w,
                e,
                UiScrollView {
                    content,
                    ..UiScrollView::default()
                },
            )?;
            e
        }
        UiPreset::VerticalLayout | UiPreset::HorizontalLayout | UiPreset::GridLayout => {
            let (name, kind) = match preset {
                UiPreset::VerticalLayout => ("Vertical Layout", UiLayoutKind::Vertical),
                UiPreset::HorizontalLayout => ("Horizontal Layout", UiLayoutKind::Horizontal),
                _ => ("Grid Layout", UiLayoutKind::Grid),
            };
            let size = match kind {
                UiLayoutKind::Horizontal => Vec2::new(500.0, 80.0),
                _ => Vec2::new(320.0, 400.0),
            };
            let e = spawn(w, name, parent, fixed(size))?;
            put(
                w,
                e,
                UiLayout {
                    kind,
                    padding: Vec4::splat(8.0),
                    spacing: Vec2::splat(8.0),
                    child_align: UiAlign::TopLeft,
                    expand_width: kind == UiLayoutKind::Vertical,
                    expand_height: kind == UiLayoutKind::Horizontal,
                    ..UiLayout::default()
                },
            )?;
            e
        }
    };
    Ok(root)
}

/// The parts of a title screen menu (see [`build_title_menu`]), by the Title screen
/// template's field names.
#[derive(Clone, Copy, Debug)]
pub(super) struct TitleMenu {
    /// `(script field, entity)` for every part the template talks to.
    pub fields: [(&'static str, EntityId); 8],
}

/// Builds a title screen's menu under the screen canvas `canvas` (laid out for its
/// 1920×1080 reference): a full-screen dimmed background holding the game's `title`, a
/// column of Play / Options / Quit buttons and a hidden Options panel with a Volume slider
/// and Back. The Title screen template shows, hides and answers them.
pub(super) fn build_title_menu(
    w: &mut World,
    canvas: EntityId,
    title: &str,
) -> EditorResult<TitleMenu> {
    let menu = spawn(w, "Menu", canvas, UiRect::stretch())?;
    // Dims the level behind it and catches the clicks meant for the menu.
    put(w, menu, solid(Vec4::new(0.03, 0.04, 0.07, 0.82), 0.0))?;
    let heading = spawn(
        w,
        "Title",
        menu,
        UiRect::centered(Vec2::new(0.0, -230.0), Vec2::new(1600.0, 200.0)),
    )?;
    put(
        w,
        heading,
        readable(label_text(title, 120.0, UiHAlign::Center), 5.0),
    )?;
    let column = spawn(
        w,
        "Buttons",
        menu,
        UiRect::centered(Vec2::new(0.0, 130.0), Vec2::new(400.0, 300.0)),
    )?;
    let button = |w: &mut World,
                  parent: EntityId,
                  name: &str,
                  text: &str,
                  y: f32,
                  color: Vec4|
     -> EditorResult<EntityId> {
        let b = build(w, UiPreset::Button, parent)?;
        w.insert(b, ember_runtime::core::Name(name.into()))
            .map_err(err)?;
        put(
            w,
            b,
            UiRect::centered(Vec2::new(0.0, y), Vec2::new(400.0, 84.0)),
        )?;
        put(w, b, solid(color, 10.0))?;
        for label in w.children_ordered(b) {
            put(w, label, label_text(text, 38.0, UiHAlign::Center))?;
        }
        Ok(b)
    };
    let play = button(w, column, "Play Button", "Play", -106.0, ACCENT)?;
    let options = button(w, column, "Options Button", "Options", 0.0, CONTROL)?;
    let quit = button(w, column, "Quit Button", "Quit", 106.0, CONTROL)?;
    // The Options panel replaces the buttons while it is open.
    let panel = spawn(
        w,
        "Options",
        menu,
        UiRect {
            visible: false,
            ..UiRect::centered(Vec2::new(0.0, 110.0), Vec2::new(760.0, 420.0))
        },
    )?;
    put(w, panel, solid(Vec4::new(0.08, 0.09, 0.12, 0.95), 14.0))?;
    let panel_title = spawn(
        w,
        "Options Title",
        panel,
        UiRect::centered(Vec2::new(0.0, -140.0), Vec2::new(600.0, 80.0)),
    )?;
    put(
        w,
        panel_title,
        label_text("Options", 56.0, UiHAlign::Center),
    )?;
    let volume_label = spawn(
        w,
        "Volume Label",
        panel,
        UiRect::centered(Vec2::new(-240.0, -20.0), Vec2::new(200.0, 60.0)),
    )?;
    put(w, volume_label, label_text("Volume", 34.0, UiHAlign::Left))?;
    let slider = build(w, UiPreset::Slider, panel)?;
    w.insert(slider, ember_runtime::core::Name("Volume Slider".into()))
        .map_err(err)?;
    put(
        w,
        slider,
        UiRect::centered(Vec2::new(90.0, -20.0), Vec2::new(440.0, 40.0)),
    )?;
    let fill_handle = w
        .get::<UiSlider>(slider)
        .map(|s| (s.fill, s.handle))
        .ok_or_else(|| invalid("the slider preset has no slider"))?;
    put(
        w,
        slider,
        UiSlider {
            value: 1.0,
            step: 0.05,
            fill: fill_handle.0,
            handle: fill_handle.1,
            ..UiSlider::default()
        },
    )?;
    let back = button(w, panel, "Back Button", "Back", 130.0, CONTROL)?;
    Ok(TitleMenu {
        fields: [
            ("menu", menu),
            ("buttons", column),
            ("play_button", play),
            ("options_button", options),
            ("quit_button", quit),
            ("options_panel", panel),
            ("volume_slider", slider),
            ("back_button", back),
        ],
    })
}

/// Builds the Multiplayer piece's menu under the screen canvas `canvas`: a centred
/// panel with a title, Host, an address field and Join; a status line at the top of
/// the screen and a Leave button in the top-right corner (hidden until the game is
/// online). Returns `(Multiplayer template field, entity)` for every part.
pub(super) fn build_multiplayer_menu(
    w: &mut World,
    canvas: EntityId,
) -> EditorResult<[(&'static str, EntityId); 6]> {
    let menu = spawn(
        w,
        "Menu",
        canvas,
        UiRect::centered(Vec2::ZERO, Vec2::new(760.0, 520.0)),
    )?;
    put(w, menu, solid(Vec4::new(0.05, 0.06, 0.09, 0.92), 16.0))?;
    let title = spawn(
        w,
        "Title",
        menu,
        UiRect::centered(Vec2::new(0.0, -190.0), Vec2::new(680.0, 90.0)),
    )?;
    put(
        w,
        title,
        readable(label_text("Multiplayer", 64.0, UiHAlign::Center), 3.0),
    )?;
    let button = |w: &mut World,
                  parent: EntityId,
                  name: &str,
                  text: &str,
                  rect: UiRect,
                  color: Vec4|
     -> EditorResult<EntityId> {
        let b = build(w, UiPreset::Button, parent)?;
        w.insert(b, ember_runtime::core::Name(name.into()))
            .map_err(err)?;
        put(w, b, rect)?;
        put(w, b, solid(color, 10.0))?;
        for label in w.children_ordered(b) {
            put(w, label, label_text(text, 36.0, UiHAlign::Center))?;
        }
        Ok(b)
    };
    let host = button(
        w,
        menu,
        "Host Button",
        "Host",
        UiRect::centered(Vec2::new(0.0, -70.0), Vec2::new(560.0, 84.0)),
        ACCENT,
    )?;
    let field = build(w, UiPreset::TextField, menu)?;
    w.insert(field, ember_runtime::core::Name("Address Field".into()))
        .map_err(err)?;
    put(
        w,
        field,
        UiRect::centered(Vec2::new(-90.0, 60.0), Vec2::new(380.0, 72.0)),
    )?;
    if let Some(mut f) = w.get_mut::<UiTextField>(field) {
        f.placeholder = "127.0.0.1:7777".into();
        f.max_length = 64;
    }
    let join = button(
        w,
        menu,
        "Join Button",
        "Join",
        UiRect::centered(Vec2::new(200.0, 60.0), Vec2::new(160.0, 72.0)),
        CONTROL,
    )?;
    let hint = spawn(
        w,
        "Hint",
        menu,
        UiRect::centered(Vec2::new(0.0, 170.0), Vec2::new(680.0, 60.0)),
    )?;
    put(
        w,
        hint,
        label_text(
            "Join: the host's address (host:port)",
            26.0,
            UiHAlign::Center,
        ),
    )?;
    let status = spawn(
        w,
        "Status Text",
        canvas,
        UiRect {
            anchor_min: Vec2::new(0.5, 0.0),
            anchor_max: Vec2::new(0.5, 0.0),
            pivot: Vec2::new(0.5, 0.0),
            position: Vec2::new(0.0, 20.0),
            size: Vec2::new(1200.0, 50.0),
            ..UiRect::default()
        },
    )?;
    put(
        w,
        status,
        readable(label_text("", 30.0, UiHAlign::Center), 2.5),
    )?;
    let leave = button(
        w,
        canvas,
        "Leave Button",
        "Leave",
        UiRect {
            anchor_min: Vec2::new(1.0, 0.0),
            anchor_max: Vec2::new(1.0, 0.0),
            pivot: Vec2::new(1.0, 0.0),
            position: Vec2::new(-24.0, 24.0),
            size: Vec2::new(180.0, 64.0),
            visible: false,
            ..UiRect::default()
        },
        CONTROL,
    )?;
    Ok([
        ("menu", menu),
        ("host_button", host),
        ("join_button", join),
        ("leave_button", leave),
        ("address_field", field),
        ("status_label", status),
    ])
}

fn unreachable_preset(preset: UiPreset) -> EditorResult<EntityId> {
    Err(invalid(format!(
        "{} is created without a parent",
        preset.label()
    )))
}

/// How a handle drag rounds the rect it solves (see [`EditorCore::ui_rect_for_snapped`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UiSnap {
    /// A move: the size is kept exactly and the position rounds to multiples of the step
    /// (canvas units).
    Move(f32),
    /// A resize: the dragged edges (`[left, top, right, bottom]`) round to multiples of the
    /// step measured from the parent's top-left corner (canvas units); the others stay put.
    Edges(f32, [bool; 4]),
}

/// `rect` with the anchors layout really uses for `id`: a slider drives its fill's and
/// handle's anchors from its value, and solving with the stored ones would make the element
/// jump.
fn with_layout_anchors(l: &ComputedLayout, id: EntityId, rect: &UiRect) -> UiRect {
    let mut r = rect.clone();
    if let Some(&(a, b)) = l.drives.anchors.get(&id) {
        r.anchor_min = a;
        r.anchor_max = b;
    }
    r
}

/// Rounds `v` to a multiple of `step` from `origin`.
fn round_to(v: f32, origin: f32, step: f32) -> f32 {
    origin + ((v - origin) / step).round() * step
}

/// Gives `rect` the native `size` on the axes where it does not stretch (stretched axes
/// follow their parent and keep their margins).
pub fn apply_native_size(rect: &mut UiRect, size: Vec2) {
    for axis in 0..2 {
        if rect.anchor_min[axis] == rect.anchor_max[axis] {
            rect.size[axis] = size[axis];
        }
    }
}

fn rect_json(r: Rect2) -> Value {
    json!([r.min.x, r.min.y, r.size().x, r.size().y])
}

fn v2(v: Vec2) -> Value {
    json!([v.x, v.y])
}

impl EditorCore {
    /// Creates a UI element from a preset and returns its root. Canvases are created at the
    /// root of the scene. Other presets go under `parent` when it is a canvas or UI element,
    /// otherwise under the scene's first screen canvas, which is created if there is none.
    /// One undo step.
    pub fn create_ui(
        &mut self,
        preset: UiPreset,
        parent: Option<EntityId>,
    ) -> EditorResult<EntityId> {
        if let Some(p) = parent
            && !self.active_world().contains(p)
        {
            return Err(invalid(format!("entity {p} does not exist")));
        }
        self.edit(&format!("Create {}", preset.label()), |w, _| match preset {
            UiPreset::Canvas => {
                let c = w.spawn_named("Canvas");
                put(w, c, UiCanvas::default())?;
                Ok(c)
            }
            UiPreset::WorldCanvas => {
                let c = w.spawn_named("World Canvas");
                put(
                    w,
                    c,
                    UiCanvas {
                        render_mode: UiRenderMode::WorldSpace,
                        reference_resolution: Vec2::new(400.0, 200.0),
                        world_scale: 0.005,
                        ..UiCanvas::default()
                    },
                )?;
                put(w, c, Transform::from_translation(Vec3::new(0.0, 2.0, 0.0)))?;
                let panel = spawn(w, "Panel", c, UiRect::stretch())?;
                put(w, panel, solid(Vec4::new(0.08, 0.09, 0.12, 0.85), 12.0))?;
                Ok(c)
            }
            _ => {
                let target = match parent.filter(|&p| canvas_above(w, p).is_some()) {
                    Some(p) => p,
                    None => match first_screen_canvas(w) {
                        Some(c) => c,
                        None => {
                            let c = w.spawn_named("Canvas");
                            put(w, c, UiCanvas::default())?;
                            c
                        }
                    },
                };
                build(w, preset, target)
            }
        })
    }

    /// The default game view size for layout queries: the running game's, or 1920×1080.
    pub fn ui_default_screen(&self) -> Vec2 {
        match &self.play {
            Some(p) => p.sim.state.screen_size,
            None => Vec2::new(1920.0, 1080.0),
        }
    }

    /// The default display scale factor for layout queries: the running game's, or
    /// [`EditorCore::ui_dpi_scale`].
    pub fn ui_default_dpi(&self) -> f32 {
        match &self.play {
            Some(p) => p.sim.state.scale_factor,
            None => self.ui_dpi_scale,
        }
    }

    /// Lays out the active world's UI for a `screen`-pixel game view at DPI scale `dpi`, as
    /// the game camera sees it.
    pub fn ui_layout(&self, screen: Vec2, dpi: f32) -> ComputedLayout {
        self.ui_layout_with(screen, dpi, &game_camera(self.active_world()))
    }

    /// Like [`EditorCore::ui_layout`], with world-space canvases projected by `camera` (the
    /// scene view lays the UI out for the editor camera so handles sit on what it draws).
    pub fn ui_layout_with(&self, screen: Vec2, dpi: f32, camera: &CameraDesc) -> ComputedLayout {
        compute_layout(
            self.active_world(),
            self.assets.as_ref(),
            &mut self.ui_resources.borrow_mut(),
            &LayoutParams {
                screen: screen.max(Vec2::ONE),
                dpi,
                camera,
            },
        )
    }

    /// HUD commands drawing the active world's UI without interaction state (the GUI's
    /// edit-mode preview, with placeholders for empty texts), as the game camera sees it.
    pub fn ui_preview_commands(&self, screen: Vec2, dpi: f32) -> Vec<UiCommand> {
        self.ui_preview_commands_with(screen, dpi, &game_camera(self.active_world()))
    }

    /// HUD commands drawing the active world's UI exactly as the game will at its start
    /// (edit-mode game-camera screenshots): like [`EditorCore::ui_preview_commands`] but
    /// without the editor's placeholders for empty texts.
    pub fn ui_game_commands(&self, screen: Vec2, dpi: f32) -> Vec<UiCommand> {
        let mut res = self.ui_resources.borrow_mut();
        ember_runtime::ui::preview(
            self.active_world(),
            self.assets.as_ref(),
            &mut res,
            screen.max(Vec2::ONE),
            dpi,
            &game_camera(self.active_world()),
            false,
        )
        .1
    }

    /// Like [`EditorCore::ui_preview_commands`], with world-space canvases projected by
    /// `camera` (the scene view's edit-mode preview through the editor camera).
    pub fn ui_preview_commands_with(
        &self,
        screen: Vec2,
        dpi: f32,
        camera: &CameraDesc,
    ) -> Vec<UiCommand> {
        self.ui_preview_with(screen, dpi, camera, true).1
    }

    /// [`EditorCore::ui_preview_commands_with`] plus the layout it drew, so the GUI can
    /// reuse it for handles and picking instead of laying the UI out again; without
    /// `placeholders` empty texts stay empty (the scene view's View menu option).
    pub fn ui_preview_with(
        &self,
        screen: Vec2,
        dpi: f32,
        camera: &CameraDesc,
        placeholders: bool,
    ) -> (ComputedLayout, Vec<UiCommand>) {
        let mut res = self.ui_resources.borrow_mut();
        ember_runtime::ui::preview(
            self.active_world(),
            self.assets.as_ref(),
            &mut res,
            screen.max(Vec2::ONE),
            dpi,
            camera,
            placeholders,
        )
    }

    /// Font and image errors met by UI layout and previews since the last call.
    pub fn ui_asset_errors(&self) -> Vec<String> {
        self.ui_resources.borrow_mut().take_errors()
    }

    /// The layout as JSON (see `ui.layout` in `docs/rpc.md`).
    pub fn ui_layout_json(&self, screen: Vec2, dpi: f32) -> Value {
        let l = self.ui_layout(screen, dpi);
        let world = self.active_world();
        let canvases: Vec<Value> = l
            .canvases
            .iter()
            .map(|c| {
                json!({
                    "id": c.entity.0,
                    "name": world.name(c.entity),
                    "scale": c.scale,
                    "size": v2(c.size),
                    "sort_order": c.sort_order,
                    "world_space": matches!(c.map, ember_runtime::ui::layout::CanvasMap::World(_)),
                })
            })
            .collect();
        let elements: Vec<Value> = (0..l.nodes.len())
            .map(|i| {
                let n = &l.nodes[i];
                let rect = world
                    .get::<UiRect>(n.entity)
                    .map(|r| (*r).clone())
                    .unwrap_or_default();
                let (amin, amax) = l
                    .drives
                    .anchors
                    .get(&n.entity)
                    .copied()
                    .unwrap_or((rect.anchor_min, rect.anchor_max));
                // Anchors live in the parent's space; the pivot in the element's.
                let parent_point = |p: Vec2| -> Option<Vec2> {
                    match n.parent {
                        Some(pi) => l.to_screen(pi, p),
                        None => l.canvases[n.canvas].map.to_screen(p),
                    }
                };
                let corners = l.screen_corners(i);
                json!({
                    "id": n.entity.0,
                    "name": world.name(n.entity),
                    "canvas": l.canvases[n.canvas].entity.0,
                    "parent": n.parent.map(|p| l.nodes[p].entity.0),
                    "depth": n.depth,
                    "rect": rect_json(l.screen_rect(i)),
                    "corners": corners.map(|c| c.iter().map(|p| v2(*p)).collect::<Vec<_>>()),
                    "local_rect": rect_json(n.rect),
                    "parent_rect": rect_json(n.parent_rect),
                    "anchor_min": parent_point(n.parent_rect.at(amin)).map(v2),
                    "anchor_max": parent_point(n.parent_rect.at(amax)).map(v2),
                    "pivot": l.to_screen(i, n.rect.at(rect.pivot)).map(v2),
                    "clip": n.clip.map(rect_json),
                    "controlled": n.controlled,
                    "interactable": n.interactable,
                    "alpha": n.alpha,
                })
            })
            .collect();
        json!({
            "screen": v2(l.screen),
            "dpi": l.dpi,
            "canvases": canvases,
            "elements": elements,
            "errors": self.ui_asset_errors(),
        })
    }

    /// The topmost UI element under screen pixel `p` (any element with a rect, or only ones
    /// that receive pointer hits with `interactive`), and its ancestors.
    pub fn ui_hit(&self, p: Vec2, screen: Vec2, dpi: f32, interactive: bool) -> Vec<EntityId> {
        self.ui_hit_in(&self.ui_layout(screen, dpi), p, interactive)
    }

    /// [`EditorCore::ui_hit`] on a layout the caller already computed (in the same screen
    /// space as `p`).
    pub fn ui_hit_in(&self, l: &ComputedLayout, p: Vec2, interactive: bool) -> Vec<EntityId> {
        let world = self.active_world();
        let hit = l.hit_test(p, |n| {
            !interactive
                || (n.blocks_raycasts
                    && (world
                        .get::<UiImage>(n.entity)
                        .is_some_and(|i| i.raycast_target)
                        || world
                            .get::<UiText>(n.entity)
                            .is_some_and(|t| t.raycast_target)
                        || ember_runtime::ui::is_widget(world, n.entity)
                        || world.has::<UiScrollView>(n.entity)))
        });
        hit.map(|i| l.chain(i).into_iter().map(|j| l.nodes[j].entity).collect())
            .unwrap_or_default()
    }

    /// Moves/resizes a UI element so that its (unrotated) rect covers `target` (screen pixels
    /// of a `screen`-sized view), keeping its anchors and pivot. Elements placed by a parent
    /// layout cannot be moved this way. Undoable.
    pub fn ui_set_rect(
        &mut self,
        id: EntityId,
        target: Rect2,
        screen: Vec2,
        dpi: f32,
    ) -> EditorResult<()> {
        let rect = self.ui_rect_for(&self.ui_layout(screen, dpi), id, target)?;
        self.edit("Move UI element", |w, _| put(w, id, rect))
    }

    /// The `ui_rect` that makes `id`'s unrotated rect cover `target` (screen pixels of the
    /// view `l` was computed for), keeping its anchors and pivot. Nothing is changed: the GUI
    /// applies the result while a handle drag lasts and records one undo step at the end.
    pub fn ui_rect_for(
        &self,
        l: &ComputedLayout,
        id: EntityId,
        target: Rect2,
    ) -> EditorResult<UiRect> {
        self.ui_rect_for_snapped(l, id, target, None)
    }

    /// [`EditorCore::ui_rect_for`] with the rounding of a handle drag: a move keeps the size
    /// and rounds the position, a resize rounds only the edges being dragged, so nothing the
    /// user did not drag changes. A step that is not finite and positive rounds nothing.
    pub fn ui_rect_for_snapped(
        &self,
        l: &ComputedLayout,
        id: EntityId,
        target: Rect2,
        snap: Option<UiSnap>,
    ) -> EditorResult<UiRect> {
        if !(target.min.is_finite() && target.max.is_finite()) {
            return Err(invalid("rect must be finite"));
        }
        let i = l
            .index_of(id)
            .ok_or_else(|| invalid(format!("entity {id} is not a visible UI element")))?;
        let n = &l.nodes[i];
        if n.controlled {
            return Err(invalid(format!(
                "entity {id} is placed by its parent's ui_layout; edit its ui_layout_element instead"
            )));
        }
        let map = l.canvases[n.canvas].map;
        let parent_xform = n.parent.map_or(Affine2::IDENTITY, |p| l.nodes[p].xform);
        if parent_xform.matrix2.determinant().abs() < 1e-9 {
            return Err(invalid("the parent is scaled to zero"));
        }
        let inv = parent_xform.inverse();
        let to_local = |s: Vec2| map.from_screen(s).map(|c| inv.transform_point2(c));
        let (Some(a), Some(b)) = (to_local(target.min), to_local(target.max)) else {
            return Err(invalid("the rect is not on the canvas"));
        };
        let local = Rect2 {
            min: a.min(b),
            max: a.max(b),
        };
        self.ui_rect_for_local(l, id, local, snap)
    }

    /// [`EditorCore::ui_rect_for_snapped`] for a target given in the element's parent space
    /// (the space of its `ui_rect`, before its own rotation and scale: canvas units under an
    /// unscaled parent). The scene view's handles drag in this space, so they work the same
    /// inside rotated parents and on tilted world-space canvases.
    pub fn ui_rect_for_local(
        &self,
        l: &ComputedLayout,
        id: EntityId,
        target: Rect2,
        snap: Option<UiSnap>,
    ) -> EditorResult<UiRect> {
        if !(target.min.is_finite() && target.max.is_finite()) {
            return Err(invalid("rect must be finite"));
        }
        let i = l
            .index_of(id)
            .ok_or_else(|| invalid(format!("entity {id} is not a visible UI element")))?;
        let n = &l.nodes[i];
        if n.controlled {
            return Err(invalid(format!(
                "entity {id} is placed by its parent's ui_layout; edit its ui_layout_element instead"
            )));
        }
        let mut local = Rect2 {
            min: target.min.min(target.max),
            max: target.min.max(target.max),
        };
        let mut rect = self
            .active_world()
            .get::<UiRect>(id)
            .map(|r| (*r).clone())
            .ok_or_else(|| invalid(format!("entity {id} has no ui_rect")))?;
        let step_ok = |step: f32| step.is_finite() && step > 0.0;
        if let Some(UiSnap::Edges(step, [left, top, right, bottom])) = snap
            && step_ok(step)
        {
            let o = n.parent_rect.min;
            if left {
                local.min.x = round_to(local.min.x, o.x, step).min(local.max.x);
            }
            if right {
                local.max.x = round_to(local.max.x, o.x, step).max(local.min.x);
            }
            if top {
                local.min.y = round_to(local.min.y, o.y, step).min(local.max.y);
            }
            if bottom {
                local.max.y = round_to(local.max.y, o.y, step).max(local.min.y);
            }
        }
        let solve = with_layout_anchors(l, id, &rect);
        let (position, size) = solve_position_size(n.parent_rect, &solve, local);
        if !(position.is_finite() && size.is_finite()) {
            return Err(invalid("the rect cannot be represented on this canvas"));
        }
        match snap {
            Some(UiSnap::Move(step)) => {
                // Moving never resizes: the stored size stays exactly as it was.
                rect.position = if step_ok(step) {
                    Vec2::new(
                        round_to(position.x, 0.0, step),
                        round_to(position.y, 0.0, step),
                    )
                } else {
                    position
                };
            }
            _ => {
                rect.position = position;
                rect.size = size;
            }
        }
        Ok(rect)
    }

    /// Where `rect` would put element `id` in its parent's space (its unrotated rect, like
    /// [`EditorCore::ui_rect_for_local`]'s target), so a drag can draw what it stores before
    /// the next layout. `None` when the element is not laid out.
    pub fn ui_local_rect_for(
        &self,
        l: &ComputedLayout,
        id: EntityId,
        rect: &UiRect,
    ) -> Option<Rect2> {
        let n = l.node(id)?;
        Some(anchored_rect(
            n.parent_rect,
            &with_layout_anchors(l, id, rect),
            [None, None],
        ))
    }

    /// Where `rect` would put element `id` on the screen of layout `l` (its unrotated rect,
    /// like [`EditorCore::ui_rect_for`]'s target). `None` when the element is not laid out or
    /// the corners do not project.
    pub fn ui_screen_rect_for(
        &self,
        l: &ComputedLayout,
        id: EntityId,
        rect: &UiRect,
    ) -> Option<Rect2> {
        let n = l.node(id)?;
        let local = self.ui_local_rect_for(l, id, rect)?;
        let parent = n.parent.map_or(Affine2::IDENTITY, |p| l.nodes[p].xform);
        let map = l.canvases.get(n.canvas)?.map;
        let a = map.to_screen(parent.transform_point2(local.min))?;
        let b = map.to_screen(parent.transform_point2(local.max))?;
        Some(Rect2 {
            min: a.min(b),
            max: a.max(b),
        })
    }

    /// Are `id`'s anchors driven by a widget (a slider's fill or handle) in layout `l`?
    /// Anchor presets do not apply to such elements.
    pub fn ui_anchors_driven(&self, l: &ComputedLayout, id: EntityId) -> bool {
        l.drives.anchors.contains_key(&id)
    }

    /// Applies an anchor preset (keeping the on-screen rect unless `snap`; `set_pivot` moves
    /// the pivot too). Undoable.
    pub fn ui_anchor_preset(
        &mut self,
        id: EntityId,
        preset: AnchorPreset,
        set_pivot: bool,
        snap: bool,
        screen: Vec2,
        dpi: f32,
    ) -> EditorResult<()> {
        let out =
            self.ui_anchor_preset_rect(&self.ui_layout(screen, dpi), id, preset, set_pivot, snap)?;
        self.edit("Anchor preset", |w, _| put(w, id, out))
    }

    /// The `ui_rect` [`EditorCore::ui_anchor_preset`] would store, computed on layout `l`
    /// without changing anything (the inspector applies it as part of its own edit).
    pub fn ui_anchor_preset_rect(
        &self,
        l: &ComputedLayout,
        id: EntityId,
        preset: AnchorPreset,
        set_pivot: bool,
        snap: bool,
    ) -> EditorResult<UiRect> {
        let n = l
            .node(id)
            .ok_or_else(|| invalid(format!("entity {id} is not a visible UI element")))?;
        if self.ui_anchors_driven(l, id) {
            return Err(invalid(format!(
                "the anchors of entity {id} are driven by its slider's value"
            )));
        }
        let rect = self
            .active_world()
            .get::<UiRect>(id)
            .map(|r| (*r).clone())
            .ok_or_else(|| invalid(format!("entity {id} has no ui_rect")))?;
        Ok(apply_anchor_preset(
            &rect,
            preset,
            n.parent_rect,
            n.rect,
            set_pivot,
            snap,
        ))
    }

    /// Sets an image element's size to its texture's size (times its UV rect). Undoable.
    pub fn ui_native_size(&mut self, id: EntityId) -> EditorResult<Vec2> {
        let size = self.ui_native_size_of(id)?;
        self.edit("Set native size", |w, _| {
            let mut rect = w
                .get::<UiRect>(id)
                .map(|r| (*r).clone())
                .unwrap_or_default();
            apply_native_size(&mut rect, size);
            put(w, id, rect)
        })?;
        Ok(size)
    }

    /// The native size of an image element: its texture's size times its UV rect. Nothing
    /// is changed (see [`apply_native_size`]).
    pub fn ui_native_size_of(&self, id: EntityId) -> EditorResult<Vec2> {
        let world = self.active_world();
        let img = world
            .get::<UiImage>(id)
            .map(|i| (*i).clone())
            .ok_or_else(|| invalid(format!("entity {id} has no ui_image")))?;
        if img.image.is_empty() {
            return Err(invalid(format!("entity {id}'s image has no texture")));
        }
        let tex = {
            let mut res = self.ui_resources.borrow_mut();
            let t = res.images.get(self.assets.as_ref(), &img.image);
            let errors = res.take_errors();
            t.ok_or_else(|| invalid(errors.join("; ")))?
        };
        let uv = Vec2::new(img.uv_rect.z, img.uv_rect.w).abs();
        Ok(tex.size() * uv)
    }

    /// Play mode: the UI's interaction state (focus, hover, pointer capture, this frame's
    /// events).
    pub fn ui_state(&self) -> EditorResult<Value> {
        let play = self
            .play
            .as_ref()
            .ok_or_else(|| super::EditorError::State("not in play mode".into()))?;
        let ui = &play.sim.state.ui_system;
        let id = |e: Option<EntityId>| e.map(|e| e.0);
        let events: Vec<Value> = ui
            .events()
            .iter()
            .map(|e| json!({"entity": e.entity().0, "event": format!("{e:?}")}))
            .collect();
        Ok(json!({
            "focused": id(ui.focused()),
            "hovered": id(ui.hovered()),
            "pressed": id(ui.pressed()),
            "pointer_over_ui": ui.pointer_over_ui(),
            "keyboard_captured": ui.keyboard_captured(),
            "text_edit": ui.text_edit().map(|(caret, (a, b))| json!({"caret": caret, "selection": [a, b]})),
            "dpi": play.sim.state.scale_factor,
            "events": events,
        }))
    }

    /// Play mode: focuses a widget (or clears the focus).
    pub fn ui_focus(&mut self, id: Option<EntityId>) -> EditorResult<()> {
        let play = self
            .play
            .as_mut()
            .ok_or_else(|| super::EditorError::State("not in play mode".into()))?;
        let state = &mut play.sim.state;
        state.ui_system.set_focus(&state.world, id).map_err(invalid)
    }
}
