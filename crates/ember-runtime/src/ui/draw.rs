//! The UI draw pass: from a [`ComputedLayout`] to HUD commands.
//!
//! Elements are drawn in layout order (canvases by sort order, then depth-first with siblings
//! by z order), so later elements cover earlier ones exactly where hit testing says they do.
//! Images become meshes mapped through the element's transform and canvas (screen or world
//! space) and are batched by texture and clip rect; text becomes [`UiTextBox`]es whose wrap
//! points, ellipses and shrunk sizes are decided here with the same measurer the layout uses.
//! Widgets add their state: transition tints and images, the text field's selection and caret,
//! scroll bars and an open dropdown's list (drawn last, over its canvas). The commands of a
//! world-space canvas with a depth test are bracketed by [`UiCommand::DepthTest`] markers so
//! the HUD renderer hides them behind scene geometry.

use std::collections::HashMap;

use ember_core::assets::AssetSource;
use ember_core::glam::{Vec2, Vec4};
use ember_core::ui::{
    UiButton, UiImage, UiScrollView, UiSlider, UiText, UiTextField, UiTextOverflow, UiToggle,
    UiTransition,
};
use ember_core::world::Uid;
use ember_core::{EntityId, World};

use super::image::{Geometry, UiTexture, image_geometry};
use super::layout::{ComputedLayout, DrivenText, NodeClip, Rect2, UiResources, element_text_style};
use super::text::{TextStyle, shrink_to_fit};
use crate::hud::{DepthPlane, UiCommand, UiMesh, UiTextBox, UiVertex, push_mesh};

/// Interaction state that changes how widgets look.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VisualState {
    /// Widget under the pointer.
    pub hovered: Option<EntityId>,
    /// Widget held down.
    pub pressed: Option<EntityId>,
    /// Focused widget.
    pub focused: Option<EntityId>,
    /// The text field being edited.
    pub field: Option<FieldVisual>,
    /// The dropdown whose list is open.
    pub dropdown: Option<super::dropdown::OpenList>,
    /// Draw empty texts as a faint placeholder naming their entity (the editor's
    /// edit-mode preview: a text the game fills at runtime stays visible and pickable
    /// without a stand-in string that would look like real content). Never set in games.
    pub placeholders: bool,
}

/// Opacity of an empty text's placeholder relative to the text's color.
pub const PLACEHOLDER_ALPHA: f32 = 0.4;

/// Largest font size (canvas units) of an empty text's placeholder: a big
/// message text (a 72-unit "You win") is previewed by a small label, not a
/// banner across the scene view.
pub const PLACEHOLDER_MAX_SIZE: f32 = 28.0;

/// The stand-in drawn for an empty text in the editor preview (see
/// [`VisualState::placeholders`]): the entity's name in angle quotes (`‹Score›`), faint,
/// at most [`PLACEHOLDER_MAX_SIZE`] high, with a thin translucent dark outline (readable
/// on light and dark backgrounds) and no shadow.
pub fn placeholder_text(world: &World, e: EntityId, text: &UiText) -> UiText {
    let name = world.name(e);
    let label = if name.trim().is_empty() {
        "Text".to_string()
    } else {
        name
    };
    UiText {
        text: format!("\u{2039}{label}\u{203a}"),
        color: with_alpha(text.color, PLACEHOLDER_ALPHA),
        size: if text.size.is_finite() {
            text.size.min(PLACEHOLDER_MAX_SIZE)
        } else {
            PLACEHOLDER_MAX_SIZE
        },
        rich_text: false,
        outline_width: 1.5,
        outline_color: Vec4::new(0.0, 0.0, 0.0, 0.5 * PLACEHOLDER_ALPHA),
        shadow_offset: Vec2::ZERO,
        ..text.clone()
    }
}

/// Caret, selection and input-method composition of the focused text field.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FieldVisual {
    /// The text field.
    pub field: EntityId,
    /// Caret (character index).
    pub caret: usize,
    /// Selected character range.
    pub selection: (usize, usize),
    /// Caret blink phase.
    pub caret_visible: bool,
    /// Horizontal text scroll in pixels (kept so the caret stays visible).
    pub scroll_x: f32,
    /// Text an input method is composing (IME preedit), shown underlined at the caret
    /// until it is committed; empty when nothing is being composed.
    pub composition: String,
    /// The input method's cursor inside [`Self::composition`] (characters); `None` puts
    /// the caret after it.
    pub composition_cursor: Option<usize>,
}

impl FieldVisual {
    /// Characters of the composition.
    fn composition_len(&self) -> usize {
        self.composition.chars().count()
    }

    /// The text a field shows while composing: `driven`'s text with the composition
    /// inserted at the caret (masked like the text for passwords), never the placeholder.
    /// `None` when nothing is being composed.
    pub fn composed(&self, driven: &DrivenText, password: bool) -> Option<DrivenText> {
        if self.composition.is_empty() {
            return None;
        }
        let base = if driven.placeholder { "" } else { &driven.text };
        let at = base
            .char_indices()
            .nth(self.caret)
            .map_or(base.len(), |(b, _)| b);
        let mut text = String::with_capacity(base.len() + self.composition.len());
        text.push_str(&base[..at]);
        if password {
            text.extend(std::iter::repeat_n('\u{2022}', self.composition_len()));
        } else {
            text.push_str(&self.composition);
        }
        text.push_str(&base[at..]);
        Some(DrivenText {
            text,
            placeholder: false,
            ..driven.clone()
        })
    }
}

/// How the focused field's text was placed (for mapping clicks to characters).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FieldPlacement {
    /// The text element.
    pub text_entity: EntityId,
    /// Pixel x of character 0 inside the text element (alignment minus scroll).
    pub start_px: f32,
    /// Pixels per canvas unit of the text element.
    pub px_per_unit: f32,
}

/// Commands produced by the draw pass.
#[derive(Clone, Debug, Default)]
pub struct DrawOutput {
    /// Canvases with a negative sort order (drawn below the immediate-mode HUD).
    pub below: Vec<UiCommand>,
    /// The other canvases (drawn above it).
    pub above: Vec<UiCommand>,
    /// Updated scroll of the focused text field.
    pub field_scroll: Option<f32>,
    /// Placement of the focused text field's text.
    pub field_placement: Option<FieldPlacement>,
}

/// Which visual state a widget is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetState {
    /// Idle.
    Normal,
    /// Under the pointer.
    Hover,
    /// Held down.
    Pressed,
    /// Focused.
    Selected,
    /// Not interactable.
    Disabled,
}

/// The state of widget `e`.
pub fn widget_state(vs: &VisualState, e: EntityId, interactable: bool) -> WidgetState {
    if !interactable {
        WidgetState::Disabled
    } else if vs.pressed == Some(e) && vs.hovered == Some(e) {
        WidgetState::Pressed
    } else if vs.hovered == Some(e) {
        WidgetState::Hover
    } else if vs.focused == Some(e) {
        WidgetState::Selected
    } else {
        WidgetState::Normal
    }
}

/// Tint and image override of a transition in a state.
pub fn transition_look(t: &UiTransition, state: WidgetState) -> (Vec4, Option<&str>) {
    fn pick(s: &str) -> Option<&str> {
        (!s.is_empty()).then_some(s)
    }
    match state {
        WidgetState::Normal => (t.normal, None),
        WidgetState::Hover => (t.hover, pick(&t.hover_image)),
        WidgetState::Selected => (t.selected, pick(&t.hover_image)),
        WidgetState::Pressed => (t.pressed, pick(&t.pressed_image)),
        WidgetState::Disabled => (t.disabled, pick(&t.disabled_image)),
    }
}

/// Tints applied to graphics by the widgets that own them.
fn collect_tints(
    world: &World,
    layout: &ComputedLayout,
    vs: &VisualState,
) -> HashMap<EntityId, (Vec4, Option<String>)> {
    let mut out = HashMap::new();
    let node_ok = |e: EntityId| layout.node(e).is_some_and(|n| n.interactable);
    let mut add = |target: EntityId, owner: EntityId, interactable: bool, t: &UiTransition| {
        let state = widget_state(vs, owner, interactable && node_ok(owner));
        let (c, img) = transition_look(t, state);
        out.insert(target, (c, img.map(str::to_string)));
    };
    for (u, b) in world.ecs().query::<(&Uid, &UiButton)>().iter() {
        add(u.0, u.0, b.interactable, &b.transition);
    }
    for (u, t) in world.ecs().query::<(&Uid, &UiToggle)>().iter() {
        add(u.0, u.0, t.interactable, &t.transition);
    }
    for (u, f) in world.ecs().query::<(&Uid, &UiTextField)>().iter() {
        add(u.0, u.0, f.interactable, &f.transition);
    }
    for (u, s) in world.ecs().query::<(&Uid, &UiSlider)>().iter() {
        let target = if s.handle.is_valid() { s.handle } else { u.0 };
        add(target, u.0, s.interactable, &s.transition);
    }
    out
}

/// Starts testing the following commands against `plane` (`None`: no depth test) unless
/// they already are.
fn set_plane(
    cmds: &mut Vec<UiCommand>,
    current: &mut Option<DepthPlane>,
    plane: Option<DepthPlane>,
) {
    if *current != plane {
        cmds.push(UiCommand::DepthTest(plane));
        *current = plane;
    }
}

/// Physical pixels per logical pixel of the layout.
pub(super) fn display_scale(layout: &ComputedLayout) -> f32 {
    if layout.dpi.is_finite() && layout.dpi > 0.0 {
        layout.dpi
    } else {
        1.0
    }
}

/// Converts a text box measured in physical pixels to the HUD's logical pixels (its
/// `origin` already is); the host scales it back when drawing.
pub(super) fn logical(mut tb: UiTextBox, dpi: f32) -> UiTextBox {
    if dpi == 1.0 {
        return tb;
    }
    let k = 1.0 / dpi;
    tb.size *= k;
    tb.style.size *= k;
    if tb.style.wrap_width.is_finite() {
        tb.style.wrap_width *= k;
    }
    tb.scroll_x *= k;
    tb.outline = tb.outline.map(|(w, c)| (w * k, c));
    tb.shadow = tb.shadow.map(|(o, c)| (o * k, c));
    tb
}

pub(super) fn uniform_scale(layout: &ComputedLayout, i: usize) -> f32 {
    let d = layout.nodes[i].xform.matrix2.determinant().abs();
    if d.is_finite() && d > 1e-12 {
        d.sqrt()
    } else {
        0.0
    }
}

/// Maps element-space geometry of node `i` to a screen mesh clipped by `clip`. On a
/// world-space canvas, geometry reaching behind the camera's near plane is cut at it first
/// (in element space, where the cut is a straight line), so only its visible part is
/// projected.
pub(super) fn map_geometry(
    layout: &ComputedLayout,
    i: usize,
    g: &Geometry,
    color: Vec4,
    texture: Option<UiTexture>,
    clip: &NodeClip,
) -> Option<UiMesh> {
    if g.indices.is_empty() {
        return None;
    }
    let near = layout
        .visible_half_plane(i)
        .filter(|h| g.pos.iter().any(|p| h.distance(*p) < 0.0));
    let cut;
    let (pos, uv, indices) = match near {
        Some(h) => {
            let mut verts: Vec<(Vec2, Vec2)> =
                g.pos.iter().copied().zip(g.uv.iter().copied()).collect();
            let mut indices = g.indices.clone();
            super::clip::clip_triangles(
                &[h],
                &mut verts,
                &mut indices,
                |v| v.0,
                |a, b, t| (a.0.lerp(b.0, t), a.1.lerp(b.1, t)),
            );
            if indices.is_empty() {
                return None;
            }
            super::clip::compact(&mut verts, &mut indices);
            cut = verts;
            (
                cut.iter().map(|v| v.0).collect::<Vec<_>>(),
                cut.iter().map(|v| v.1).collect::<Vec<_>>(),
                indices,
            )
        }
        None => (g.pos.clone(), g.uv.clone(), g.indices.clone()),
    };
    let mut vertices = Vec::with_capacity(pos.len());
    for (p, uv) in pos.iter().zip(&uv) {
        vertices.push(UiVertex {
            pos: layout.to_screen(i, *p)?,
            uv: *uv,
            color,
        });
    }
    Some(UiMesh {
        vertices,
        indices,
        texture,
        clip: clip.rect,
        clip_shape: clip.shape.clone(),
    })
}

fn rect_geometry(r: Rect2) -> Geometry {
    let mut g = Geometry::default();
    g.quad(r, Rect2::from_min_size(Vec2::ZERO, Vec2::ONE));
    g
}

fn with_alpha(c: Vec4, a: f32) -> Vec4 {
    Vec4::new(c.x, c.y, c.z, c.w * a)
}

struct Drawer<'a> {
    world: &'a World,
    assets: &'a dyn AssetSource,
    res: &'a mut UiResources,
    layout: &'a ComputedLayout,
    vs: &'a VisualState,
    tints: HashMap<EntityId, (Vec4, Option<String>)>,
    out: DrawOutput,
}

/// Draws every canvas of `layout` (computed from `world` this frame).
pub fn draw(
    world: &World,
    assets: &dyn AssetSource,
    res: &mut UiResources,
    layout: &ComputedLayout,
    vs: &VisualState,
) -> DrawOutput {
    let fonts = res.fonts.all();
    res.measurer.set_fonts(&fonts);
    let mut d = Drawer {
        world,
        assets,
        res,
        layout,
        vs,
        tints: collect_tints(world, layout, vs),
        out: DrawOutput::default(),
    };
    // Scroll bars are drawn when the scroll view's subtree is done: (last descendant, node).
    let mut deferred: Vec<(usize, usize)> = Vec::new();
    // The depth plane each list currently tests against (world canvases with a depth test).
    let mut planes: [Option<DepthPlane>; 2] = [None, None];
    for i in 0..layout.nodes.len() {
        let canvas = &layout.canvases[layout.nodes[i].canvas];
        let below = canvas.sort_order < 0;
        let mut cmds = std::mem::take(if below {
            &mut d.out.below
        } else {
            &mut d.out.above
        });
        set_plane(&mut cmds, &mut planes[usize::from(below)], canvas.depth);
        d.node(i, &mut cmds);
        if world.has::<UiScrollView>(layout.nodes[i].entity) {
            deferred.push((layout.nodes[i].last_descendant, i));
        }
        while let Some(&(end, sv)) = deferred.last() {
            if end != i {
                break;
            }
            deferred.pop();
            d.scrollbars(sv, &mut cmds);
        }
        *(if below {
            &mut d.out.below
        } else {
            &mut d.out.above
        }) = cmds;
    }
    // An open dropdown list covers everything else on its side of the immediate HUD.
    if let Some(open) = &vs.dropdown
        && let Some(n) = layout.node(open.entity)
    {
        let canvas = &layout.canvases[n.canvas];
        let below = canvas.sort_order < 0;
        let cmds = if below {
            &mut d.out.below
        } else {
            &mut d.out.above
        };
        set_plane(cmds, &mut planes[usize::from(below)], canvas.depth);
        super::dropdown::draw(world, d.res, d.assets, layout, open, cmds);
    }
    set_plane(&mut d.out.above, &mut planes[0], None);
    set_plane(&mut d.out.below, &mut planes[1], None);
    d.res.measurer.finish();
    d.out
}

impl Drawer<'_> {
    fn node(&mut self, i: usize, cmds: &mut Vec<UiCommand>) {
        let e = self.layout.nodes[i].entity;
        if let Some(img) = self.world.get::<UiImage>(e).map(|c| (*c).clone()) {
            self.image(i, &img, cmds);
        }
        if let Some(text) = self.world.get::<UiText>(e).map(|c| (*c).clone()) {
            self.text(i, &text, cmds);
        }
    }

    fn image(&mut self, i: usize, img: &UiImage, cmds: &mut Vec<UiCommand>) {
        let node = &self.layout.nodes[i];
        let (tint, swap) = self
            .tints
            .get(&node.entity)
            .cloned()
            .unwrap_or((Vec4::ONE, None));
        let path = swap.unwrap_or_else(|| img.image.clone());
        let tex = self.res.images.get(self.assets, &path);
        let color = with_alpha(img.color * tint, node.alpha);
        if color.w <= 0.0 {
            return;
        }
        let g = image_geometry(node.rect, img, tex.as_ref().map(UiTexture::size));
        if let Some(mesh) = map_geometry(self.layout, i, &g, color, tex, &NodeClip::of(node)) {
            push_mesh(cmds, mesh);
        }
    }

    fn text(&mut self, i: usize, text: &UiText, cmds: &mut Vec<UiCommand>) {
        let layout = self.layout;
        let node = &layout.nodes[i];
        let e = node.entity;
        // Text fields draw their own placeholder; other empty texts get the editor's.
        let placeholder;
        let text = if self.vs.placeholders
            && text.text.trim().is_empty()
            && !layout.drives.text.contains_key(&e)
        {
            placeholder = placeholder_text(self.world, e, text);
            &placeholder
        } else {
            text
        };
        let canvas = &layout.canvases[node.canvas];
        // Text is laid out at its final *physical* size (wrap points, ellipses and shrink
        // must match what the host rasterizes) and converted to logical pixels when pushed.
        let px = canvas.scale * uniform_scale(layout, i) * display_scale(layout);
        if px <= 1e-4 {
            return;
        }
        let rect = node.rect;
        let box_px = rect.size() * px;
        let font = self.res.fonts.for_text(self.assets, text);
        let mut driven = layout.drives.text.get(&e);
        // While an input method composes, the field shows the composition at the caret.
        let composed = driven.and_then(|d| {
            let f = self.vs.field.as_ref().filter(|f| f.field == d.field)?;
            let password = self
                .world
                .get::<UiTextField>(d.field)
                .is_some_and(|t| t.password);
            f.composed(d, password)
        });
        if composed.is_some() {
            driven = composed.as_ref();
        }
        let mut style = element_text_style(text, driven, font.clone(), px, Some(box_px.x));
        // Text tinted by its widget when the widget has no image.
        if let Some((tint, _)) = self.tints.get(&e)
            && !self.world.has::<UiImage>(e)
        {
            for s in &mut style.sections {
                s.color *= *tint;
            }
        }
        for s in &mut style.sections {
            s.color.w *= node.alpha;
        }
        let mut clip = NodeClip::of(node);
        let field = driven.and_then(|d| {
            self.vs
                .field
                .as_ref()
                .filter(|f| f.field == d.field)
                .map(|f| (d.clone(), f.clone()))
        });
        let text_rect_clip = || NodeClip::of(node).within(&layout.screen_polygon(i));
        match text.overflow {
            UiTextOverflow::Overflow => {}
            UiTextOverflow::Clip => clip = text_rect_clip(),
            UiTextOverflow::Ellipsis => {
                style.ellipsis = true;
                if style.wrap_width.is_finite() {
                    let row = self.res.measurer.row_height(
                        style.font.as_ref(),
                        style.size,
                        style.line_spacing,
                    );
                    style.max_rows = (((box_px.y + 0.5) / row).floor() as usize).max(1);
                } else {
                    style.wrap_width = box_px.x.max(1.0);
                    style.max_rows = 1;
                }
            }
            UiTextOverflow::Shrink => {
                let min = (text.min_size.max(1.0) * px).min(style.size);
                let wraps = style.wrap_width.is_finite();
                let measurer = &mut self.res.measurer;
                let probe = style.clone();
                style.size = shrink_to_fit(min, style.size, |s| {
                    let mut st = probe.clone();
                    st.size = s;
                    let m = measurer.measure(&st).size;
                    m.y <= box_px.y + 0.5 && (wraps || m.x <= box_px.x + 0.5)
                });
            }
        }
        if field.is_some() {
            clip = text_rect_clip();
        } else if super::bidi::needs_bidi(&style) {
            // Right-to-left text: lines broken and reordered here, drawn as given.
            style = self.res.measurer.visual(&style);
        }
        // Text is drawn as a flat, rotated box at its projected origin: on a world-space
        // canvas that only holds while the whole box is in front of the camera.
        if let Some(h) = layout.visible_half_plane(i)
            && rect.corners().iter().any(|c| h.distance(*c) < 0.0)
        {
            return;
        }
        let Some(origin) = layout.to_screen(i, rect.min) else {
            return;
        };
        let axis_end = layout.to_screen(i, rect.min + Vec2::new(rect.size().x.max(1.0), 0.0));
        let angle = axis_end.map_or(0.0, |p| {
            let v = p - origin;
            v.y.atan2(v.x)
        });
        let mut tb = UiTextBox {
            style,
            origin,
            size: box_px,
            angle,
            valign: text.valign,
            scroll_x: 0.0,
            outline: (text.outline_width > 0.0 && text.outline_width.is_finite()).then(|| {
                (
                    text.outline_width * px,
                    with_alpha(text.outline_color, node.alpha),
                )
            }),
            shadow: (text.shadow_offset != Vec2::ZERO && text.shadow_offset.is_finite()).then(
                || {
                    (
                        text.shadow_offset * px,
                        with_alpha(text.shadow_color, node.alpha),
                    )
                },
            ),
            clip: clip.rect,
            clip_shape: clip.shape,
        };
        if let Some((d, f)) = field {
            self.field_text(i, &d, &f, &mut tb, px, cmds);
        } else if tb.style.sections.iter().any(|s| !s.text.is_empty())
            && cmds.len() < crate::hud::MAX_UI_COMMANDS
        {
            cmds.push(UiCommand::TextBox(Box::new(logical(
                tb,
                display_scale(layout),
            ))));
        }
    }

    /// The focused text field's text with its selection and caret.
    #[allow(clippy::too_many_arguments)]
    fn field_text(
        &mut self,
        i: usize,
        driven: &DrivenText,
        f: &FieldVisual,
        tb: &mut UiTextBox,
        px: f32,
        cmds: &mut Vec<UiCommand>,
    ) {
        let node = &self.layout.nodes[i];
        let font = tb.style.font.clone();
        let size = tb.style.size;
        let shown: &str = if driven.placeholder { "" } else { &driven.text };
        let measurer = &mut self.res.measurer;
        let row = measurer.row_height(font.as_ref(), size, tb.style.line_spacing);
        // The text stays in logical order; right-to-left text is drawn reordered and the
        // caret and selection are mapped onto that visual line.
        let line = super::bidi::FieldLine::new(shown, tb.style.direction);
        if super::bidi::needs_bidi(&tb.style) {
            tb.style = measurer.visual(&tb.style);
        }
        let mut measure = |t: &str| measurer.raw_width(font.as_ref(), size, 1.0, t);
        let full = line.total_width(&mut measure);
        // Composing: the caret moves inside the composition, which is underlined instead
        // of a selection being shown (committing replaces the selection).
        let composing = f.composition_len();
        let caret = if composing > 0 {
            f.caret + f.composition_cursor.unwrap_or(composing).min(composing)
        } else {
            f.caret
        };
        let caret_px = line.caret_x(caret, &mut measure);
        let (a, b) = if composing > 0 { (0, 0) } else { f.selection };
        let spans = line.selection_spans(a, b, &mut measure);
        let underline = if composing > 0 {
            line.selection_spans(f.caret, f.caret + composing, &mut measure)
        } else {
            Vec::new()
        };
        // Keep the caret inside the box; overflowing text is left-aligned and scrolled.
        let room = (tb.size.x - 2.0).max(1.0);
        let mut scroll = f.scroll_x;
        if full <= room {
            scroll = 0.0;
        } else {
            tb.style.align = ember_core::ui::UiHAlign::Left;
            if caret_px - scroll > room {
                scroll = caret_px - room;
            }
            if caret_px - scroll < 0.0 {
                scroll = caret_px;
            }
            scroll = scroll.clamp(0.0, (full - room).max(0.0));
        }
        tb.scroll_x = scroll;
        let block = Vec2::new(full, row);
        let offset = tb.block_offset(block);
        self.out.field_scroll = Some(scroll);
        self.out.field_placement = Some(FieldPlacement {
            text_entity: node.entity,
            start_px: offset.x,
            px_per_unit: px,
        });
        let to_local = |x_px: f32, y_px: f32| node.rect.min + Vec2::new(x_px, y_px) / px;
        if !spans.is_empty() {
            let mut g = Geometry::default();
            for (xa, xb) in spans {
                let r = Rect2 {
                    min: to_local(offset.x + xa, offset.y),
                    max: to_local(offset.x + xb, offset.y + row),
                };
                g.quad(r, Rect2::from_min_size(Vec2::ZERO, Vec2::ONE));
            }
            let color = self
                .world
                .get::<UiTextField>(driven.field)
                .map_or(Vec4::new(0.25, 0.5, 1.0, 0.45), |t| t.selection_color);
            if let Some(m) = map_geometry(
                self.layout,
                i,
                &g,
                with_alpha(color, node.alpha),
                None,
                &tb_clip(tb),
            ) {
                push_mesh(cmds, m);
            }
        }
        if tb.style.sections.iter().any(|s| !s.text.is_empty()) {
            cmds.push(UiCommand::TextBox(Box::new(logical(
                tb.clone(),
                display_scale(self.layout),
            ))));
        }
        if !underline.is_empty() {
            // Under the composed text, in its color, as thick as the caret.
            let thickness = (1.0f32).max(px * 0.06);
            let mut g = Geometry::default();
            for (xa, xb) in underline {
                let r = Rect2 {
                    min: to_local(offset.x + xa, offset.y + row - thickness),
                    max: to_local(offset.x + xb, offset.y + row),
                };
                g.quad(r, Rect2::from_min_size(Vec2::ZERO, Vec2::ONE));
            }
            let color = tb.style.sections.first().map_or(Vec4::ONE, |s| s.color);
            if let Some(m) = map_geometry(self.layout, i, &g, color, None, &tb_clip(tb)) {
                push_mesh(cmds, m);
            }
        }
        if f.caret_visible || composing > 0 {
            let x = offset.x + caret_px;
            let w = (1.5f32).max(px * 0.08);
            let r = Rect2 {
                min: to_local(x, offset.y),
                max: to_local(x + w, offset.y + row),
            };
            let color = self
                .world
                .get::<UiTextField>(driven.field)
                .map_or(Vec4::ONE, |t| t.caret_color);
            if let Some(m) = map_geometry(
                self.layout,
                i,
                &rect_geometry(r),
                with_alpha(color, node.alpha),
                None,
                &tb_clip(tb),
            ) {
                push_mesh(cmds, m);
            }
        }
    }

    fn scrollbars(&mut self, i: usize, cmds: &mut Vec<UiCommand>) {
        let node = &self.layout.nodes[i];
        let Some(view) = self
            .world
            .get::<UiScrollView>(node.entity)
            .map(|v| (*v).clone())
        else {
            return;
        };
        let Some(info) = self.layout.scroll.get(&node.entity) else {
            return;
        };
        if !view.show_scrollbars {
            return;
        }
        let canvas = &self.layout.canvases[node.canvas];
        // About 4 physical pixels, in canvas units.
        let thickness = 4.0 / canvas.scale.max(1e-3);
        let r = node.rect;
        let color = with_alpha(view.scrollbar_color, node.alpha);
        let mut g = Geometry::default();
        let vp = r.size();
        if info.max.y > 0.0 {
            let len = (vp.y * vp.y / info.content_size.y.max(1e-3)).clamp(thickness * 2.0, vp.y);
            let t = info.offset.y / info.max.y;
            let y = r.min.y + (vp.y - len) * t;
            g.quad(
                Rect2::from_min_size(
                    Vec2::new(r.max.x - thickness - 1.0, y),
                    Vec2::new(thickness, len),
                ),
                Rect2::default(),
            );
        }
        if info.max.x > 0.0 {
            let len = (vp.x * vp.x / info.content_size.x.max(1e-3)).clamp(thickness * 2.0, vp.x);
            let t = info.offset.x / info.max.x;
            let x = r.min.x + (vp.x - len) * t;
            g.quad(
                Rect2::from_min_size(
                    Vec2::new(x, r.max.y - thickness - 1.0),
                    Vec2::new(len, thickness),
                ),
                Rect2::default(),
            );
        }
        if let Some(m) = map_geometry(self.layout, i, &g, color, None, &NodeClip::of(node)) {
            push_mesh(cmds, m);
        }
    }
}

/// Builds a text box for the immediate-mode `ui.text_font` (top-left anchored, no wrapping).
pub fn immediate_text(style: TextStyle, pos: Vec2) -> UiTextBox {
    UiTextBox {
        style,
        origin: pos,
        size: Vec2::ZERO,
        angle: 0.0,
        valign: ember_core::ui::UiVAlign::Top,
        scroll_x: 0.0,
        outline: None,
        shadow: None,
        clip: None,
        clip_shape: None,
    }
}

/// The clip of a text box (for the selection, caret and underline drawn with it).
fn tb_clip(tb: &UiTextBox) -> NodeClip {
    NodeClip {
        rect: tb.clip,
        shape: tb.clip_shape.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_states_and_looks() {
        let e = EntityId(3);
        let mut vs = VisualState::default();
        assert_eq!(widget_state(&vs, e, true), WidgetState::Normal);
        assert_eq!(widget_state(&vs, e, false), WidgetState::Disabled);
        vs.focused = Some(e);
        assert_eq!(widget_state(&vs, e, true), WidgetState::Selected);
        vs.hovered = Some(e);
        assert_eq!(widget_state(&vs, e, true), WidgetState::Hover);
        vs.pressed = Some(e);
        assert_eq!(widget_state(&vs, e, true), WidgetState::Pressed);
        vs.hovered = None;
        assert_eq!(
            widget_state(&vs, e, true),
            WidgetState::Selected,
            "pressed but dragged away"
        );
        let t = UiTransition {
            pressed_image: "p.png".into(),
            ..UiTransition::default()
        };
        assert_eq!(
            transition_look(&t, WidgetState::Pressed),
            (t.pressed, Some("p.png"))
        );
        assert_eq!(transition_look(&t, WidgetState::Hover), (t.hover, None));
        assert_eq!(transition_look(&t, WidgetState::Disabled).0, t.disabled);
    }

    #[test]
    fn compositions_are_inserted_at_the_caret() {
        let driven = DrivenText {
            field: EntityId(1),
            text: "Ada".into(),
            placeholder: false,
            placeholder_color: Vec4::ONE,
        };
        let mut f = FieldVisual {
            caret: 1,
            ..FieldVisual::default()
        };
        assert_eq!(f.composed(&driven, false), None, "nothing composed");
        f.composition = "にほ".into();
        assert_eq!(f.composed(&driven, false).unwrap().text, "Aにほda");
        assert_eq!(
            f.composed(&driven, true).unwrap().text,
            "A\u{2022}\u{2022}da"
        );
        f.caret = 99;
        assert_eq!(
            f.composed(&driven, false).unwrap().text,
            "Adaにほ",
            "caret past the end"
        );
        let empty = DrivenText {
            text: "Your name".into(),
            placeholder: true,
            ..driven
        };
        let shown = f.composed(&empty, false).unwrap();
        assert_eq!(shown.text, "にほ", "the placeholder gives way");
        assert!(!shown.placeholder);
    }

    /// Draws a canvas with one focused text field showing `field`; returns the texts and the
    /// solid quads (min, max) drawn for it.
    fn draw_field(field: FieldVisual) -> (Vec<String>, Vec<(Vec2, Vec2)>) {
        use ember_core::glam::Vec3;
        use ember_core::pak::{PakAssetSource, PakWriter};
        use ember_core::ui::{UiCanvas, UiRect};
        use ember_renderer::CameraDesc;
        let mut w = World::new();
        let canvas = w.spawn_named("Canvas");
        w.insert(canvas, UiCanvas::default()).unwrap();
        let input = w.spawn_named("Field");
        w.set_parent(input, Some(canvas)).unwrap();
        w.insert(input, UiRect::stretch()).unwrap();
        let label = w.spawn_named("Label");
        w.set_parent(label, Some(input)).unwrap();
        w.insert(label, UiRect::stretch()).unwrap();
        w.insert(label, UiText::default()).unwrap();
        w.insert(
            input,
            UiTextField {
                text: "Ada".into(),
                text_entity: label,
                ..UiTextField::default()
            },
        )
        .unwrap();
        let assets = PakAssetSource::from_bytes(PakWriter::new().to_bytes()).unwrap();
        let mut res = UiResources::default();
        let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, 1.0, 0.1, 50.0);
        let layout = super::super::layout::compute_layout(
            &w,
            &assets,
            &mut res,
            &super::super::layout::LayoutParams {
                screen: Vec2::new(1280.0, 720.0),
                dpi: 1.0,
                camera: &camera,
            },
        );
        let vs = VisualState {
            focused: Some(input),
            field: Some(FieldVisual {
                field: input,
                ..field
            }),
            ..VisualState::default()
        };
        let out = draw(&w, &assets, &mut res, &layout, &vs);
        let mut texts = Vec::new();
        let mut quads = Vec::new();
        for c in &out.above {
            match c {
                UiCommand::TextBox(t) => texts.push(t.style.text()),
                UiCommand::Mesh(m) if m.texture.is_none() => {
                    for q in m.vertices.chunks(4) {
                        let min = q.iter().fold(Vec2::MAX, |a, v| a.min(v.pos));
                        let max = q.iter().fold(Vec2::MIN, |a, v| a.max(v.pos));
                        quads.push((min, max));
                    }
                }
                _ => {}
            }
        }
        (texts, quads)
    }

    #[test]
    fn compositions_are_drawn_underlined_with_the_caret_inside() {
        let plain = FieldVisual {
            caret: 3,
            ..FieldVisual::default()
        };
        let (texts, quads) = draw_field(plain.clone());
        assert_eq!(texts, vec!["Ada".to_string()]);
        assert!(
            quads.is_empty(),
            "caret blinked off, nothing selected: {quads:?}"
        );

        let composing = FieldVisual {
            composition: "xyz".into(),
            composition_cursor: Some(1),
            selection: (0, 3),
            ..plain
        };
        let (texts, quads) = draw_field(composing.clone());
        assert_eq!(texts, vec!["Adaxyz".to_string()]);
        let width = |q: &(Vec2, Vec2)| q.1.x - q.0.x;
        let height = |q: &(Vec2, Vec2)| q.1.y - q.0.y;
        // The underline (wide and thin) and the caret (narrow and tall); no selection.
        assert_eq!(quads.len(), 2, "{quads:?}");
        let underline = quads.iter().find(|q| width(q) > height(q)).unwrap();
        let caret = quads.iter().find(|q| height(q) > width(q)).unwrap();
        assert!(height(underline) <= 3.0, "{underline:?}");
        // The caret sits inside the underlined composition, after its first character.
        assert!(caret.0.x > underline.0.x + 1.0, "{caret:?} {underline:?}");
        assert!(caret.0.x < underline.1.x - 1.0, "{caret:?} {underline:?}");
        assert!(
            underline.1.y <= caret.1.y + 0.5,
            "under the text, not below the row"
        );

        // Without a cursor the caret goes after the composition.
        let (_, quads) = draw_field(FieldVisual {
            composition_cursor: None,
            ..composing
        });
        let underline = quads.iter().find(|q| width(q) > height(q)).unwrap();
        let caret = quads.iter().find(|q| height(q) > width(q)).unwrap();
        assert!(
            (caret.0.x - underline.1.x).abs() < 1.0,
            "{caret:?} {underline:?}"
        );
    }

    /// The texts drawn by the edit-mode preview and by the game, with their alpha.
    fn drawn_texts(world: &World, placeholders: bool) -> Vec<(String, f32)> {
        use ember_core::glam::Vec3;
        use ember_core::pak::{PakAssetSource, PakWriter};
        use ember_renderer::CameraDesc;
        let assets = PakAssetSource::from_bytes(PakWriter::new().to_bytes()).unwrap();
        let mut res = UiResources::default();
        let camera = CameraDesc::look_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, 1.0, 0.1, 50.0);
        let layout = super::super::layout::compute_layout(
            world,
            &assets,
            &mut res,
            &super::super::layout::LayoutParams {
                screen: Vec2::new(1280.0, 720.0),
                dpi: 1.0,
                camera: &camera,
            },
        );
        let vs = VisualState {
            placeholders,
            ..VisualState::default()
        };
        let out = draw(world, &assets, &mut res, &layout, &vs);
        out.above
            .iter()
            .filter_map(|c| match c {
                UiCommand::TextBox(t) => Some((
                    t.style.text(),
                    t.style.sections.first().map_or(0.0, |s| s.color.w),
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn empty_texts_show_a_faint_placeholder_only_in_the_editor() {
        use ember_core::ui::{UiCanvas, UiRect};
        let mut w = World::new();
        let canvas = w.spawn_named("Canvas");
        w.insert(canvas, UiCanvas::default()).unwrap();
        let mut text = |name: &str, s: &str| {
            let e = w.spawn_named(name);
            w.set_parent(e, Some(canvas)).unwrap();
            w.insert(e, UiRect::stretch()).unwrap();
            w.insert(
                e,
                UiText {
                    text: s.into(),
                    outline_width: 2.0,
                    ..UiText::default()
                },
            )
            .unwrap();
            e
        };
        text("Score", "");
        text("Title", "Hello");
        let unnamed = text("", " ");
        w.insert(unnamed, ember_core::Name(String::new())).unwrap();
        let mut editor = drawn_texts(&w, true);
        editor.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            editor,
            vec![
                ("Hello".to_string(), 1.0),
                ("\u{2039}Score\u{203a}".to_string(), PLACEHOLDER_ALPHA),
                ("\u{2039}Text\u{203a}".to_string(), PLACEHOLDER_ALPHA),
            ]
        );
        // The game draws only the real texts (a blank one stays blank).
        assert_eq!(
            drawn_texts(&w, false),
            vec![("Hello".to_string(), 1.0), (" ".to_string(), 1.0)]
        );
        // Placeholders replace the text's outline with a faint one and drop its shadow.
        let p = placeholder_text(
            &w,
            EntityId(1),
            &UiText {
                outline_width: 6.0,
                shadow_offset: Vec2::ONE,
                ..UiText::default()
            },
        );
        assert_eq!((p.outline_width, p.shadow_offset), (1.5, Vec2::ZERO));
        assert!(p.outline_color.w < 0.5);
        // A big message is previewed small.
        let big = placeholder_text(
            &w,
            EntityId(1),
            &UiText {
                size: 72.0,
                ..UiText::default()
            },
        );
        assert_eq!(big.size, PLACEHOLDER_MAX_SIZE);
        assert_eq!(p.size, UiText::default().size.min(PLACEHOLDER_MAX_SIZE));
    }
}
