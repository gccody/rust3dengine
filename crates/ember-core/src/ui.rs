//! Retained game UI components: canvases, rect transforms, visuals, widgets and layout.
//!
//! Game UI is made of ordinary entities, like every other part of a scene, so scenes, prefabs,
//! undo, JSON reflection and the RPC API handle it without special cases (each component is a
//! line in `define_components!`). A UI tree is a [`UiCanvas`] entity whose descendants carry a
//! [`UiRect`]; visuals ([`UiImage`], [`UiText`]), widgets ([`UiButton`], [`UiToggle`],
//! [`UiSlider`], [`UiTextField`], [`UiDropdown`], [`UiScrollView`]) and layout ([`UiLayout`],
//! [`UiLayoutElement`], [`UiContentFit`], [`UiGroup`], [`UiNavigation`]) are added next to it.
//!
//! The model follows Unity's uGUI (anchors, pivot, size delta, layout groups, canvas groups)
//! because that is what most game developers already know, with one deliberate difference:
//! coordinates are **top-left origin, +Y down**, the same as the immediate-mode `ui.*` HUD and
//! the pointer position. Anchor `(0, 0)` is the top-left corner of the parent, `(1, 1)` the
//! bottom-right one.
//!
//! Sizes are in *canvas units*. The canvas turns them into physical pixels with its scale mode
//! (constant pixel size, scale with a reference resolution, or constant physical size using the
//! display's DPI scale factor), so UI keeps its proportions on every screen and stays crisp on
//! hi-DPI displays. The runtime computes the rects every frame (`ember_runtime::ui`); nothing
//! derived is stored here, so these components only hold what a designer authors (plus the
//! widget values scripts and players change, such as a slider's value).
//!
//! Widgets reference helper entities by [`EntityId`] (a slider's fill and handle, a toggle's
//! checkmark, a scroll view's content, a text field's text, a dropdown's label); those references are remapped when
//! a prefab is instantiated or a subtree duplicated, like `Parent`.

use glam::{Vec2, Vec4};
use serde::{Deserialize, Serialize};

use crate::EntityId;

/// How a canvas is presented.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiRenderMode {
    /// Drawn over the game view, filling the screen.
    #[default]
    ScreenOverlay,
    /// A flat panel in the 3D world, placed by the entity's transform (its local XY plane,
    /// visible from +Z), for diegetic UI and health bars. It is drawn after the 3D view in the
    /// active camera's projection, hidden behind scene geometry unless
    /// [`UiCanvas::depth_test`] is off.
    WorldSpace,
}

/// How canvas units map to physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiScaleMode {
    /// One canvas unit is `scale_factor` physical pixels, whatever the screen.
    ConstantPixelSize,
    /// The canvas is scaled so that `reference_resolution` fills the screen, blending between
    /// matching the width and the height with `match_width_or_height`.
    #[default]
    ScaleWithScreenSize,
    /// One canvas unit is one logical pixel (1/96 inch at the platform's 100% scale): the
    /// display's DPI scale factor times `scale_factor`, so UI has the same physical size on
    /// every display.
    ConstantPhysicalSize,
}

/// Root of a UI tree. Its descendants with a [`UiRect`] are laid out inside it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiCanvas {
    /// Screen overlay or world space.
    pub render_mode: UiRenderMode,
    /// How canvas units become pixels (screen overlay only).
    pub scale_mode: UiScaleMode,
    /// The design resolution in canvas units. Screen canvases scale to it with
    /// [`UiScaleMode::ScaleWithScreenSize`]; world-space canvases have exactly this size.
    pub reference_resolution: Vec2,
    /// 0 matches the reference width, 1 the reference height; values between blend the two
    /// logarithmically (like Unity), so 0.5 keeps the UI balanced on wide and tall screens.
    pub match_width_or_height: f32,
    /// Extra multiplier on the computed scale (e.g. a user "UI size" setting).
    pub scale_factor: f32,
    /// Draw and input order between canvases: higher is on top. Canvases with a negative order
    /// are drawn below the immediate-mode `ui.*` HUD, the others above it.
    pub sort_order: i32,
    /// World space: meters per canvas unit.
    pub world_scale: f32,
    /// World space: always face the active camera (health bars, name plates) instead of
    /// following the entity's rotation.
    pub billboard: bool,
    /// World space: hidden where scene geometry is in front of the canvas (tested against the
    /// scene's depth), so a sign behind a wall is not drawn through it. Off draws the canvas
    /// over everything (markers that must stay visible). Screen canvases ignore it.
    pub depth_test: bool,
}

impl Default for UiCanvas {
    fn default() -> Self {
        Self {
            render_mode: UiRenderMode::ScreenOverlay,
            scale_mode: UiScaleMode::ScaleWithScreenSize,
            reference_resolution: Vec2::new(1920.0, 1080.0),
            match_width_or_height: 0.5,
            scale_factor: 1.0,
            sort_order: 0,
            world_scale: 0.01,
            billboard: false,
            depth_test: true,
        }
    }
}

/// Position and size of a UI element relative to its parent's rect (uGUI's RectTransform).
///
/// With `anchor_min == anchor_max` the element has a fixed `size` and `position` is the offset
/// of its pivot from the anchor point. When the anchors differ on an axis, the element stretches
/// with the parent on that axis and `size` is added to the distance between the anchors (so a
/// negative size leaves margins). See `ember_runtime::ui::layout` for the exact formula.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiRect {
    /// Normalized anchor of the top-left corner in the parent rect (0..1).
    pub anchor_min: Vec2,
    /// Normalized anchor of the bottom-right corner in the parent rect (0..1).
    pub anchor_max: Vec2,
    /// Normalized point of the element that sits at `position` (and that it rotates and scales
    /// about): (0, 0) top-left, (0.5, 0.5) centre.
    pub pivot: Vec2,
    /// Offset of the pivot from the anchor reference point, in canvas units (+Y down).
    pub position: Vec2,
    /// Size in canvas units (added to the anchor distance on stretched axes).
    pub size: Vec2,
    /// Clockwise rotation in degrees about the pivot (visual only: it does not affect layout).
    pub rotation: f32,
    /// Scale about the pivot (visual only).
    pub scale: Vec2,
    /// Clip descendants to this rect (masks, scroll views).
    pub clip_children: bool,
    /// Hidden elements (and their descendants) are not drawn, hit, navigated or laid out.
    pub visible: bool,
    /// Sibling draw-order override: higher draws later (on top). Ties keep the hierarchy order.
    pub z_order: i32,
}

impl Default for UiRect {
    fn default() -> Self {
        Self {
            anchor_min: Vec2::splat(0.5),
            anchor_max: Vec2::splat(0.5),
            pivot: Vec2::splat(0.5),
            position: Vec2::ZERO,
            size: Vec2::new(100.0, 100.0),
            rotation: 0.0,
            scale: Vec2::ONE,
            clip_children: false,
            visible: true,
            z_order: 0,
        }
    }
}

impl UiRect {
    /// A rect stretched over the whole parent.
    pub fn stretch() -> Self {
        Self {
            anchor_min: Vec2::ZERO,
            anchor_max: Vec2::ONE,
            size: Vec2::ZERO,
            ..Self::default()
        }
    }

    /// A fixed-size rect centred on the parent's centre, offset by `position`.
    pub fn centered(position: Vec2, size: Vec2) -> Self {
        Self {
            position,
            size,
            ..Self::default()
        }
    }
}

/// How an image is partially drawn (health bars, cooldowns, progress).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiFillMethod {
    /// The whole image.
    #[default]
    None,
    /// A horizontal fraction `fill_amount`, from the left (or the right with
    /// [`UiFillOrigin::End`]).
    Horizontal,
    /// A vertical fraction, from the bottom (or the top with [`UiFillOrigin::End`]).
    Vertical,
    /// A pie slice of `fill_amount` turns, starting at the top (or the bottom with
    /// [`UiFillOrigin::End`]).
    Radial,
}

/// Where a fill starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiFillOrigin {
    /// Left, bottom, or top (radial).
    #[default]
    Start,
    /// Right, top, or bottom (radial).
    End,
}

/// Draws a texture (or a plain colored rect when `image` is empty).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiImage {
    /// Project-relative image asset (PNG or JPEG); empty draws a solid rect.
    pub image: String,
    /// Tint multiplied with the texture (display-space RGBA, 0..1).
    pub color: Vec4,
    /// Part of the texture to show (x, y, width, height in 0..1, top-left origin), for sprite
    /// sheets and atlases.
    pub uv_rect: Vec4,
    /// 9-slice borders in texture pixels (left, top, right, bottom): corners keep their size,
    /// edges stretch along one axis and the centre along both. All zero disables slicing.
    pub slice_border: Vec4,
    /// Canvas units per texture pixel of the slice borders.
    pub slice_scale: f32,
    /// Draw the centre of a 9-sliced image (off for frames).
    pub fill_center: bool,
    /// Keep the texture's aspect ratio, fitting it inside the rect.
    pub preserve_aspect: bool,
    /// Partial fill.
    pub fill_method: UiFillMethod,
    /// Where the fill starts.
    pub fill_origin: UiFillOrigin,
    /// Filled fraction (0..1).
    pub fill_amount: f32,
    /// Radial fills grow clockwise.
    pub fill_clockwise: bool,
    /// Rounded corners in canvas units (solid rects without a fill only).
    pub corner_radius: f32,
    /// Receives pointer hits (and blocks the game from seeing them).
    pub raycast_target: bool,
}

impl Default for UiImage {
    fn default() -> Self {
        Self {
            image: String::new(),
            color: Vec4::ONE,
            uv_rect: Vec4::new(0.0, 0.0, 1.0, 1.0),
            slice_border: Vec4::ZERO,
            slice_scale: 1.0,
            fill_center: true,
            preserve_aspect: false,
            fill_method: UiFillMethod::None,
            fill_origin: UiFillOrigin::Start,
            fill_amount: 1.0,
            fill_clockwise: true,
            corner_radius: 0.0,
            raycast_target: true,
        }
    }
}

/// Horizontal text alignment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiHAlign {
    /// Left edge.
    #[default]
    Left,
    /// Centre.
    Center,
    /// Right edge.
    Right,
}

/// Vertical text alignment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiVAlign {
    /// Top edge.
    #[default]
    Top,
    /// Centre.
    Middle,
    /// Bottom edge.
    Bottom,
}

/// Reading direction of a text's paragraphs (Unicode bidirectional algorithm, UAX #9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UiTextDirection {
    /// From the text's first strong character: Hebrew or Arabic text reads right to left,
    /// everything else left to right.
    #[default]
    Auto,
    /// Left to right (right-to-left words inside are still reversed).
    LeftToRight,
    /// Right to left (left-to-right words and numbers inside keep their order).
    RightToLeft,
}

/// What happens to text that does not fit its rect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiTextOverflow {
    /// Drawn past the rect.
    #[default]
    Overflow,
    /// Cut at the rect's edges.
    Clip,
    /// The last visible line ends with "…".
    Ellipsis,
    /// The font shrinks (down to `min_size`) until the text fits.
    Shrink,
}

/// Most fallback fonts one [`UiText`] searches (later entries are ignored).
pub const MAX_FALLBACK_FONTS: usize = 8;

/// A text label.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiText {
    /// The text (`\n` breaks lines).
    pub text: String,
    /// Project-relative `.ttf`/`.otf` font; empty uses the built-in font.
    pub font: String,
    /// Fonts searched in order for characters `font` has no glyph for (a Japanese or emoji
    /// font next to a Latin one), before the built-in fonts. At most [`MAX_FALLBACK_FONTS`]
    /// are used.
    pub fallback_fonts: Vec<String>,
    /// Font height in canvas units.
    pub size: f32,
    /// Display-space RGBA (0..1).
    pub color: Vec4,
    /// Horizontal alignment inside the rect, in reading direction: in right-to-left text
    /// `Left` (the start of the line) aligns to the right edge and `Right` to the left one.
    pub align: UiHAlign,
    /// Vertical alignment inside the rect.
    pub valign: UiVAlign,
    /// Reading direction (right-to-left paragraphs are reordered and right-aligned).
    pub direction: UiTextDirection,
    /// Wrap lines at the rect's width.
    pub wrap: bool,
    /// Overflow behaviour.
    pub overflow: UiTextOverflow,
    /// Smallest size [`UiTextOverflow::Shrink`] may use.
    pub min_size: f32,
    /// Line height multiplier.
    pub line_spacing: f32,
    /// Parse `<color=#rrggbb>…</color>` spans (also `#rgb` and `#rrggbbaa`).
    pub rich_text: bool,
    /// Outline thickness in canvas units (0 = none).
    pub outline_width: f32,
    /// Outline color.
    pub outline_color: Vec4,
    /// Drop-shadow offset in canvas units (zero = none).
    pub shadow_offset: Vec2,
    /// Drop-shadow color.
    pub shadow_color: Vec4,
    /// Receives pointer hits.
    pub raycast_target: bool,
}

impl Default for UiText {
    fn default() -> Self {
        Self {
            text: String::new(),
            font: String::new(),
            fallback_fonts: Vec::new(),
            size: 24.0,
            color: Vec4::ONE,
            align: UiHAlign::Left,
            valign: UiVAlign::Top,
            direction: UiTextDirection::Auto,
            wrap: true,
            overflow: UiTextOverflow::Overflow,
            min_size: 8.0,
            line_spacing: 1.0,
            rich_text: false,
            outline_width: 0.0,
            outline_color: Vec4::new(0.0, 0.0, 0.0, 1.0),
            shadow_offset: Vec2::ZERO,
            shadow_color: Vec4::new(0.0, 0.0, 0.0, 0.5),
            raycast_target: false,
        }
    }
}

/// State-dependent look of an interactive element, applied to its own [`UiImage`] (the
/// handle's image for sliders; its [`UiText`] when it has no image). Colors multiply the
/// image's color; a non-empty image path replaces its texture in that state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiTransition {
    /// Idle.
    pub normal: Vec4,
    /// Under the pointer.
    pub hover: Vec4,
    /// Held down.
    pub pressed: Vec4,
    /// Focused by keyboard/gamepad navigation.
    pub selected: Vec4,
    /// Not interactable.
    pub disabled: Vec4,
    /// Texture while hovered or selected (empty: unchanged).
    pub hover_image: String,
    /// Texture while pressed (empty: unchanged).
    pub pressed_image: String,
    /// Texture while disabled (empty: unchanged).
    pub disabled_image: String,
}

impl Default for UiTransition {
    fn default() -> Self {
        Self {
            normal: Vec4::ONE,
            hover: Vec4::new(0.85, 0.85, 0.85, 1.0),
            pressed: Vec4::new(0.65, 0.65, 0.65, 1.0),
            selected: Vec4::new(0.85, 0.85, 0.85, 1.0),
            disabled: Vec4::new(0.6, 0.6, 0.6, 0.5),
            hover_image: String::new(),
            pressed_image: String::new(),
            disabled_image: String::new(),
        }
    }
}

/// A clickable button. Clicks call `on_ui_click(e)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiButton {
    /// Reacts to the pointer and navigation.
    pub interactable: bool,
    /// State colors and images.
    pub transition: UiTransition,
}

impl Default for UiButton {
    fn default() -> Self {
        Self {
            interactable: true,
            transition: UiTransition::default(),
        }
    }
}

/// An on/off switch. Changes call `on_ui_value_changed(e, 1.0 or 0.0)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiToggle {
    /// Current state.
    pub is_on: bool,
    /// Reacts to the pointer and navigation.
    pub interactable: bool,
    /// State colors and images.
    pub transition: UiTransition,
    /// Element shown only while on (the checkmark).
    pub graphic: EntityId,
    /// Radio group: turning a toggle on turns off the others with the same non-empty group
    /// under the same canvas.
    pub group: String,
}

impl Default for UiToggle {
    fn default() -> Self {
        Self {
            is_on: false,
            interactable: true,
            transition: UiTransition::default(),
            graphic: EntityId::INVALID,
            group: String::new(),
        }
    }
}

/// Direction in which a slider's value grows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiSliderDirection {
    /// Minimum on the left.
    #[default]
    LeftToRight,
    /// Minimum on the right.
    RightToLeft,
    /// Minimum at the top.
    TopToBottom,
    /// Minimum at the bottom.
    BottomToTop,
}

/// A draggable value. Changes call `on_ui_value_changed(e, value)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSlider {
    /// Current value (kept within `min..=max` and on `step`).
    pub value: f32,
    /// Smallest value.
    pub min: f32,
    /// Largest value.
    pub max: f32,
    /// Value increment (0 = continuous); also the keyboard step (a tenth of the range when 0).
    pub step: f32,
    /// Orientation.
    pub direction: UiSliderDirection,
    /// Reacts to the pointer and navigation.
    pub interactable: bool,
    /// State colors and images (applied to the handle's image).
    pub transition: UiTransition,
    /// Element stretched from the minimum end to the value (its anchors are driven).
    pub fill: EntityId,
    /// Element placed at the value (its anchors are driven).
    pub handle: EntityId,
}

impl Default for UiSlider {
    fn default() -> Self {
        Self {
            value: 0.0,
            min: 0.0,
            max: 1.0,
            step: 0.0,
            direction: UiSliderDirection::LeftToRight,
            interactable: true,
            transition: UiTransition::default(),
            fill: EntityId::INVALID,
            handle: EntityId::INVALID,
        }
    }
}

/// Characters a text field accepts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiContentType {
    /// Any printable text.
    #[default]
    Standard,
    /// Digits with an optional leading minus.
    Integer,
    /// Digits, one decimal point and an optional leading minus.
    Decimal,
}

/// A single-line text input. Typing calls `on_ui_text_changed(e, text)`, Enter calls
/// `on_ui_submit(e, text)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiTextField {
    /// Current text.
    pub text: String,
    /// Shown (with `placeholder_color`) while the text is empty.
    pub placeholder: String,
    /// Maximum length in characters (0 = the engine limit of 1024).
    pub max_length: u32,
    /// Reacts to the pointer, navigation and typing.
    pub interactable: bool,
    /// State colors and images.
    pub transition: UiTransition,
    /// The [`UiText`] element that displays the text (font, size, color, alignment).
    pub text_entity: EntityId,
    /// Placeholder color.
    pub placeholder_color: Vec4,
    /// Show every character as "•".
    pub password: bool,
    /// Accepted characters.
    pub content: UiContentType,
    /// Caret color.
    pub caret_color: Vec4,
    /// Selection highlight color.
    pub selection_color: Vec4,
}

impl Default for UiTextField {
    fn default() -> Self {
        Self {
            text: String::new(),
            placeholder: String::new(),
            max_length: 0,
            interactable: true,
            transition: UiTransition::default(),
            text_entity: EntityId::INVALID,
            placeholder_color: Vec4::new(0.6, 0.6, 0.6, 0.8),
            password: false,
            content: UiContentType::Standard,
            caret_color: Vec4::ONE,
            selection_color: Vec4::new(0.25, 0.5, 1.0, 0.45),
        }
    }
}

/// Most options a dropdown holds.
pub const MAX_DROPDOWN_OPTIONS: usize = 1024;

/// A button that opens a list of options to pick one from. Picking a different option calls
/// `on_ui_selection_changed(e, index, text)`.
///
/// The closed dropdown is drawn by its own elements (an image, the `label` text showing the
/// selected option, an arrow); the open list is drawn by the runtime on top of its canvas, under
/// the dropdown, or above it when there is no room below. It follows the pointer, the mouse
/// wheel (when it has more than `max_visible_items` options), Up/Down and Enter, and closes on
/// Escape or a click outside it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiDropdown {
    /// The options, in list order.
    pub options: Vec<String>,
    /// Index of the selected option (-1: nothing selected, the label shows `placeholder`).
    pub value: i32,
    /// Shown by the label while nothing is selected.
    pub placeholder: String,
    /// Reacts to the pointer and navigation.
    pub interactable: bool,
    /// State colors and images of the closed dropdown.
    pub transition: UiTransition,
    /// The [`UiText`] element that shows the selected option.
    pub label: EntityId,
    /// Height of one row of the open list in canvas units.
    pub item_height: f32,
    /// Rows shown before the list scrolls (at least 1).
    pub max_visible_items: u32,
    /// Background of the open list.
    pub list_color: Vec4,
    /// Row under the pointer or the keyboard highlight.
    pub highlight_color: Vec4,
    /// Row of the selected option.
    pub selected_color: Vec4,
    /// Text of the rows.
    pub text_color: Vec4,
    /// Text size of the rows in canvas units (0: the label's size).
    pub text_size: f32,
    /// Rounded corners of the list in canvas units (solid lists only).
    pub corner_radius: f32,
    /// Image of the list background, tinted by `list_color` (empty: a solid rect).
    pub list_image: String,
    /// Image behind the selected and the highlighted row, tinted by `selected_color` and
    /// `highlight_color` (empty: solid rows).
    pub item_image: String,
    /// 9-slice borders of `list_image` and `item_image` in texture pixels (left, top, right,
    /// bottom); all zero stretches the images.
    pub slice_border: Vec4,
    /// Canvas units per texture pixel of the slice borders.
    pub slice_scale: f32,
    /// Horizontal alignment of the row texts.
    pub item_align: UiHAlign,
    /// Inset of a row's icon and text from the row's sides, in canvas units.
    pub item_padding: f32,
    /// Text of the highlighted row.
    pub highlight_text_color: Vec4,
    /// Icon of each option, by index (`""` or past the end: none): a project image drawn
    /// square, keeping its aspect, at the row's start (the right side when the label reads
    /// right to left).
    pub option_icons: Vec<String>,
    /// Tint of the option icons.
    pub icon_color: Vec4,
    /// Line between rows (transparent: none).
    pub separator_color: Vec4,
}

impl Default for UiDropdown {
    fn default() -> Self {
        Self {
            options: Vec::new(),
            value: -1,
            placeholder: String::new(),
            interactable: true,
            transition: UiTransition::default(),
            label: EntityId::INVALID,
            item_height: 40.0,
            max_visible_items: 6,
            list_color: Vec4::new(0.1, 0.11, 0.15, 0.97),
            highlight_color: Vec4::new(0.95, 0.45, 0.15, 0.85),
            selected_color: Vec4::new(1.0, 1.0, 1.0, 0.12),
            text_color: Vec4::ONE,
            text_size: 0.0,
            corner_radius: 6.0,
            list_image: String::new(),
            item_image: String::new(),
            slice_border: Vec4::ZERO,
            slice_scale: 1.0,
            item_align: UiHAlign::Left,
            item_padding: 12.0,
            highlight_text_color: Vec4::ONE,
            option_icons: Vec::new(),
            icon_color: Vec4::ONE,
            separator_color: Vec4::ZERO,
        }
    }
}

impl UiDropdown {
    /// The selected option's text (`None` when nothing valid is selected).
    pub fn selected_text(&self) -> Option<&str> {
        usize::try_from(self.value)
            .ok()
            .and_then(|i| self.options.get(i))
            .map(String::as_str)
    }
}

/// A clipped viewport over a larger `content` element, scrolled with the mouse wheel and by
/// dragging. Always clips its descendants.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiScrollView {
    /// The scrolled element (usually a child with a [`UiLayout`] and a [`UiContentFit`]); its
    /// position is offset by `offset`.
    pub content: EntityId,
    /// Scrolls horizontally.
    pub horizontal: bool,
    /// Scrolls vertically.
    pub vertical: bool,
    /// Current scroll offset in canvas units (kept within the content's extent).
    pub offset: Vec2,
    /// Canvas units per mouse-wheel line.
    pub wheel_speed: f32,
    /// Scroll by dragging the content with the pointer.
    pub drag: bool,
    /// Draw thin scroll bars while the content overflows.
    pub show_scrollbars: bool,
    /// Scroll bar color.
    pub scrollbar_color: Vec4,
}

impl Default for UiScrollView {
    fn default() -> Self {
        Self {
            content: EntityId::INVALID,
            horizontal: false,
            vertical: true,
            offset: Vec2::ZERO,
            wheel_speed: 40.0,
            drag: true,
            show_scrollbars: true,
            scrollbar_color: Vec4::new(1.0, 1.0, 1.0, 0.35),
        }
    }
}

/// Arrangement of a [`UiLayout`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiLayoutKind {
    /// A row.
    Horizontal,
    /// A column.
    #[default]
    Vertical,
    /// Rows of fixed-size cells.
    Grid,
}

/// Alignment of a block inside a rect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiAlign {
    /// Top-left.
    #[default]
    TopLeft,
    /// Top-centre.
    Top,
    /// Top-right.
    TopRight,
    /// Middle-left.
    Left,
    /// Centre.
    Center,
    /// Middle-right.
    Right,
    /// Bottom-left.
    BottomLeft,
    /// Bottom-centre.
    Bottom,
    /// Bottom-right.
    BottomRight,
}

impl UiAlign {
    /// Normalized alignment factors: (0, 0) top-left … (1, 1) bottom-right.
    pub fn factors(self) -> Vec2 {
        match self {
            UiAlign::TopLeft => Vec2::new(0.0, 0.0),
            UiAlign::Top => Vec2::new(0.5, 0.0),
            UiAlign::TopRight => Vec2::new(1.0, 0.0),
            UiAlign::Left => Vec2::new(0.0, 0.5),
            UiAlign::Center => Vec2::new(0.5, 0.5),
            UiAlign::Right => Vec2::new(1.0, 0.5),
            UiAlign::BottomLeft => Vec2::new(0.0, 1.0),
            UiAlign::Bottom => Vec2::new(0.5, 1.0),
            UiAlign::BottomRight => Vec2::new(1.0, 1.0),
        }
    }
}

/// Arranges the element's children (those with a [`UiRect`], visible and not
/// `ignore_layout`), overriding their anchors and sizes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiLayout {
    /// Row, column or grid.
    pub kind: UiLayoutKind,
    /// Inner padding (left, top, right, bottom) in canvas units.
    pub padding: Vec4,
    /// Gap between children (x between columns, y between rows).
    pub spacing: Vec2,
    /// Where the children sit when they do not fill the rect.
    pub child_align: UiAlign,
    /// Set the children's widths from their min/preferred/flexible sizes (otherwise they keep
    /// their own).
    pub control_width: bool,
    /// Set the children's heights.
    pub control_height: bool,
    /// Give children without a flexible width a share of the spare width.
    pub expand_width: bool,
    /// Give children without a flexible height a share of the spare height.
    pub expand_height: bool,
    /// Grid cell size in canvas units.
    pub cell_size: Vec2,
    /// Grid columns (0 = as many as fit).
    pub columns: u32,
    /// Lay the children out in reverse order.
    pub reverse: bool,
}

impl Default for UiLayout {
    fn default() -> Self {
        Self {
            kind: UiLayoutKind::Vertical,
            padding: Vec4::ZERO,
            spacing: Vec2::ZERO,
            child_align: UiAlign::TopLeft,
            control_width: true,
            control_height: true,
            expand_width: true,
            expand_height: false,
            cell_size: Vec2::new(100.0, 100.0),
            columns: 0,
            reverse: false,
        }
    }
}

/// Overrides the sizes a parent [`UiLayout`] (or a [`UiContentFit`]) uses for this element.
/// Negative values mean "unset" (computed from the content).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiLayoutElement {
    /// Minimum size.
    pub min_size: Vec2,
    /// Preferred size.
    pub preferred_size: Vec2,
    /// Share of the spare space (0 = none).
    pub flexible: Vec2,
    /// Not arranged by the parent layout (positioned by its own anchors instead).
    pub ignore_layout: bool,
}

impl Default for UiLayoutElement {
    fn default() -> Self {
        Self {
            min_size: Vec2::splat(-1.0),
            preferred_size: Vec2::splat(-1.0),
            flexible: Vec2::splat(-1.0),
            ignore_layout: false,
        }
    }
}

/// A size an element can be fitted to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiFit {
    /// Keep the authored size.
    #[default]
    Unconstrained,
    /// The content's minimum size.
    Min,
    /// The content's preferred size.
    Preferred,
}

/// Resizes the element to its content (text, image or layout children), like Unity's
/// ContentSizeFitter.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiContentFit {
    /// Width fitting.
    pub horizontal: UiFit,
    /// Height fitting.
    pub vertical: UiFit,
}

/// Fades and disables a whole subtree (uGUI's CanvasGroup).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiGroup {
    /// Opacity multiplied into every descendant.
    pub alpha: f32,
    /// Descendant widgets react to input.
    pub interactable: bool,
    /// Descendants receive pointer hits (off: the pointer passes through to what is below,
    /// including the game).
    pub blocks_raycasts: bool,
    /// Do not inherit the settings of groups further up.
    pub ignore_parent_groups: bool,
}

impl Default for UiGroup {
    fn default() -> Self {
        Self {
            alpha: 1.0,
            interactable: true,
            blocks_raycasts: true,
            ignore_parent_groups: false,
        }
    }
}

/// How keyboard/gamepad navigation treats an interactive element.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiNavMode {
    /// Neighbours are found by geometry; the explicit targets that are set override it.
    #[default]
    Automatic,
    /// Only the explicit targets are used.
    Explicit,
    /// Never focused by navigation.
    None,
}

/// Navigation overrides of an interactive element (elements without one navigate
/// automatically).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiNavigation {
    /// Navigation mode.
    pub mode: UiNavMode,
    /// Element focused by "up".
    pub up: EntityId,
    /// Element focused by "down".
    pub down: EntityId,
    /// Element focused by "left".
    pub left: EntityId,
    /// Element focused by "right".
    pub right: EntityId,
}

impl UiNavigation {
    /// Every explicit target (for id remapping).
    pub fn targets_mut(&mut self) -> [&mut EntityId; 4] {
        [
            &mut self.up,
            &mut self.down,
            &mut self.left,
            &mut self.right,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip<T>(value: &T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de>,
    {
        let text = ron::to_string(value).unwrap();
        ron::from_str(&text).unwrap()
    }

    #[test]
    fn defaults_round_trip_through_ron() {
        assert_eq!(round_trip(&UiCanvas::default()), UiCanvas::default());
        assert_eq!(round_trip(&UiRect::default()), UiRect::default());
        assert_eq!(round_trip(&UiImage::default()), UiImage::default());
        assert_eq!(round_trip(&UiText::default()), UiText::default());
        assert_eq!(round_trip(&UiButton::default()), UiButton::default());
        assert_eq!(round_trip(&UiToggle::default()), UiToggle::default());
        assert_eq!(round_trip(&UiSlider::default()), UiSlider::default());
        assert_eq!(round_trip(&UiTextField::default()), UiTextField::default());
        assert_eq!(round_trip(&UiDropdown::default()), UiDropdown::default());
        assert_eq!(
            round_trip(&UiScrollView::default()),
            UiScrollView::default()
        );
        assert_eq!(round_trip(&UiLayout::default()), UiLayout::default());
        assert_eq!(
            round_trip(&UiLayoutElement::default()),
            UiLayoutElement::default()
        );
        assert_eq!(
            round_trip(&UiContentFit::default()),
            UiContentFit::default()
        );
        assert_eq!(round_trip(&UiGroup::default()), UiGroup::default());
        assert_eq!(
            round_trip(&UiNavigation::default()),
            UiNavigation::default()
        );
    }

    #[test]
    fn missing_fields_take_defaults() {
        let r: UiRect = ron::from_str("(size: (10.0, 20.0))").unwrap();
        assert_eq!(r.size, Vec2::new(10.0, 20.0));
        assert_eq!(r.anchor_min, Vec2::splat(0.5));
        assert!(r.visible);
        let t: UiText = ron::from_str("(text: \"hi\", overflow: Ellipsis)").unwrap();
        assert_eq!(t.overflow, UiTextOverflow::Ellipsis);
        assert_eq!(t.size, 24.0);
        let c: UiCanvas = ron::from_str("(render_mode: WorldSpace)").unwrap();
        assert!(
            c.depth_test,
            "world canvases are depth tested unless turned off"
        );
        assert_eq!(t.direction, UiTextDirection::Auto);
        let d: UiDropdown = ron::from_str("(options: [\"a\", \"b\"], value: 1)").unwrap();
        assert_eq!(d.selected_text(), Some("b"));
        assert_eq!(UiDropdown::default().selected_text(), None);
        let d = UiDropdown { value: 5, ..d };
        assert_eq!(d.selected_text(), None, "out of range");
        let s: UiSlider = ron::from_str("(value: 3.0, max: 10.0, handle: 7)").unwrap();
        assert_eq!(s.handle, EntityId(7));
        assert_eq!(s.min, 0.0);
    }

    #[test]
    fn widget_references_are_remapped_on_instantiation() {
        let mut w = crate::World::new();
        let slider = w.spawn_named("slider");
        let handle = w.spawn_named("handle");
        let outside = w.spawn_named("outside");
        w.set_parent(handle, Some(slider)).unwrap();
        w.insert(
            slider,
            UiSlider {
                handle,
                fill: outside,
                ..UiSlider::default()
            },
        )
        .unwrap();
        w.insert(
            slider,
            UiNavigation {
                down: handle,
                ..UiNavigation::default()
            },
        )
        .unwrap();
        let copy = w.duplicate(slider).unwrap();
        let s = w.get::<UiSlider>(copy).unwrap().clone();
        let kids = w.children(copy);
        assert_eq!(kids.len(), 1);
        assert_eq!(s.handle, kids[0], "inside the copied set: remapped");
        assert_eq!(s.fill, outside, "outside the set: kept");
        assert_eq!(w.get::<UiNavigation>(copy).unwrap().down, kids[0]);
        // Reflection works generically.
        let json = w
            .get_component_json(copy, crate::ComponentKind::UiSlider)
            .unwrap();
        assert_eq!(json["max"], 1.0);
        assert_eq!(crate::ComponentKind::UiSlider.name(), "ui_slider");
    }

    #[test]
    fn remap_entity_refs_covers_widget_references() {
        let mut r = crate::world::EntityRecord {
            ui_slider: Some(UiSlider {
                fill: EntityId(2),
                handle: EntityId(3),
                ..UiSlider::default()
            }),
            ui_toggle: Some(UiToggle {
                graphic: EntityId(2),
                ..UiToggle::default()
            }),
            ui_text_field: Some(UiTextField {
                text_entity: EntityId(3),
                ..UiTextField::default()
            }),
            ui_dropdown: Some(UiDropdown {
                label: EntityId(2),
                ..UiDropdown::default()
            }),
            ui_scroll_view: Some(UiScrollView {
                content: EntityId(2),
                ..UiScrollView::default()
            }),
            ui_navigation: Some(UiNavigation {
                up: EntityId(3),
                ..UiNavigation::default()
            }),
            ..Default::default()
        };
        // 2 is renumbered, 3 is dropped (e.g. outside a copied set).
        r.remap_entity_refs(&mut |e| (e == EntityId(2)).then_some(EntityId(20)));
        let s = r.ui_slider.as_ref().unwrap();
        assert_eq!((s.fill, s.handle), (EntityId(20), EntityId::INVALID));
        assert_eq!(r.ui_toggle.as_ref().unwrap().graphic, EntityId(20));
        assert_eq!(
            r.ui_text_field.as_ref().unwrap().text_entity,
            EntityId::INVALID
        );
        assert_eq!(r.ui_scroll_view.as_ref().unwrap().content, EntityId(20));
        assert_eq!(r.ui_dropdown.as_ref().unwrap().label, EntityId(20));
        let n = r.ui_navigation.as_ref().unwrap();
        assert_eq!((n.up, n.down), (EntityId::INVALID, EntityId::INVALID));
    }

    #[test]
    fn helpers() {
        let s = UiRect::stretch();
        assert_eq!(
            (s.anchor_min, s.anchor_max, s.size),
            (Vec2::ZERO, Vec2::ONE, Vec2::ZERO)
        );
        let c = UiRect::centered(Vec2::new(1.0, 2.0), Vec2::new(3.0, 4.0));
        assert_eq!(c.position, Vec2::new(1.0, 2.0));
        assert_eq!(UiAlign::BottomRight.factors(), Vec2::ONE);
        assert_eq!(UiAlign::Top.factors(), Vec2::new(0.5, 0.0));
        let mut n = UiNavigation::default();
        for t in n.targets_mut() {
            *t = EntityId(3);
        }
        assert_eq!(n.left, EntityId(3));
    }
}
