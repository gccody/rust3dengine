//! The open list of a [`UiDropdown`]: where it goes, how the pointer and keys drive it, and
//! how it is drawn.
//!
//! The closed dropdown is made of ordinary elements (its image, its `label` text that the
//! layout drives with the selected option, an arrow), so it is laid out, hit and navigated
//! like a button. The open list is not part of the scene: it is runtime state of the
//! [`super::UiSystem`] ([`OpenList`]) that exists while the player picks an option, drawn by
//! the draw pass on top of every element of its canvas and hit before them. Keeping it out
//! of the world means opening a dropdown never spawns entities, saves nothing into the scene
//! and cannot be broken by scripts reparenting things.
//!
//! The list sits in the dropdown's own element space (it follows rotation, scale and
//! world-space canvases), right under the dropdown, or above it when it would leave the
//! canvas at the bottom and fits better above. It shows at most `max_visible_items` rows and
//! scrolls beyond that (mouse wheel, keyboard highlight).

use ember_core::glam::{Vec2, Vec4};
use ember_core::ui::{UiDropdown, UiImage, UiText, UiTextDirection, UiVAlign};
use ember_core::{EntityId, World};

use super::UiEvent;
use super::layout::{ComputedLayout, Rect2};

/// Gap between the dropdown and its list, in canvas units.
const GAP: f32 = 2.0;
/// Inner padding of the list (top and bottom), in canvas units.
const PAD: f32 = 4.0;
/// Horizontal inset of a row's contents when `item_padding` is not a number, in canvas
/// units.
const TEXT_INSET: f32 = 12.0;
/// Side of an option icon as a fraction of the row height.
const ICON_FRACTION: f32 = 0.7;

/// `v` when finite, else `fallback` (style fields come from scenes and scripts).
fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

/// A dropdown whose list is open.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenList {
    /// The dropdown.
    pub entity: EntityId,
    /// Highlighted row (pointer or keyboard).
    pub highlighted: usize,
    /// Scroll offset of the rows, in canvas units.
    pub scroll: f32,
    /// Row the left button went down on.
    pub pressed_row: Option<usize>,
    /// Pointer position when the highlight last followed it (the highlight only follows a
    /// pointer that moves, so a resting pointer does not fight the keyboard).
    pub last_pointer: Option<Vec2>,
}

impl OpenList {
    /// A list opened on `entity` with the current value highlighted.
    pub fn new(entity: EntityId, dd: &UiDropdown) -> Self {
        let highlighted = usize::try_from(dd.value)
            .ok()
            .filter(|&v| v < dd.options.len())
            .unwrap_or(0);
        Self {
            entity,
            highlighted,
            scroll: 0.0,
            pressed_row: None,
            last_pointer: None,
        }
    }
}

/// Where an open list is, in the dropdown node's element space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ListGeometry {
    /// Index of the dropdown's node in the layout.
    pub node: usize,
    /// The list's rect (element space of the node).
    pub rect: Rect2,
    /// Height of one row.
    pub item_height: f32,
    /// Number of options.
    pub count: usize,
    /// Scroll offset after clamping.
    pub scroll: f32,
    /// Largest scroll offset.
    pub max_scroll: f32,
}

/// A row height that is usable (finite, at least one unit).
fn item_height(dd: &UiDropdown) -> f32 {
    if dd.item_height.is_finite() {
        dd.item_height.max(1.0)
    } else {
        40.0
    }
}

impl ListGeometry {
    /// Computes the geometry of `dd`'s list (node `node` of `layout`) scrolled by `scroll`.
    pub fn compute(
        layout: &ComputedLayout,
        node: usize,
        dd: &UiDropdown,
        scroll: f32,
    ) -> Option<Self> {
        let n = layout.nodes.get(node)?;
        let count = dd.options.len().min(ember_core::ui::MAX_DROPDOWN_OPTIONS);
        let h = item_height(dd);
        let visible = (dd.max_visible_items.max(1) as usize).min(count.max(1));
        let height = visible as f32 * h + 2.0 * PAD;
        let r = n.rect;
        let below = Rect2::from_min_size(
            Vec2::new(r.min.x, r.max.y + GAP),
            Vec2::new(r.size().x, height),
        );
        let above = below.translate(Vec2::new(0.0, -(height + 2.0 * GAP + r.size().y)));
        // Flip above when the list would leave the canvas at the bottom and there is more
        // room above (measured in canvas space, so rotated parents are handled).
        let canvas_h = layout.canvases.get(n.canvas)?.size.y;
        let bottom_of = |rect: Rect2| {
            rect.corners()
                .iter()
                .map(|c| n.xform.transform_point2(*c).y)
                .fold(f32::NEG_INFINITY, f32::max)
        };
        let top_of = |rect: Rect2| {
            rect.corners()
                .iter()
                .map(|c| n.xform.transform_point2(*c).y)
                .fold(f32::INFINITY, f32::min)
        };
        let overflow_below = (bottom_of(below) - canvas_h).max(0.0);
        let overflow_above = (-top_of(above)).max(0.0);
        let rect = if overflow_below > 0.0 && overflow_above < overflow_below {
            above
        } else {
            below
        };
        let max_scroll = (count as f32 * h - visible as f32 * h).max(0.0);
        let scroll = if scroll.is_finite() {
            scroll.clamp(0.0, max_scroll)
        } else {
            0.0
        };
        Some(Self {
            node,
            rect,
            item_height: h,
            count,
            scroll,
            max_scroll,
        })
    }

    /// Rect of row `i` (it may be scrolled out of the list).
    pub fn row_rect(&self, i: usize) -> Rect2 {
        Rect2::from_min_size(
            Vec2::new(
                self.rect.min.x,
                self.rect.min.y + PAD + i as f32 * self.item_height - self.scroll,
            ),
            Vec2::new(self.rect.size().x, self.item_height),
        )
    }

    /// The area rows are drawn in (the list without its padding).
    pub fn rows_rect(&self) -> Rect2 {
        Rect2 {
            min: self.rect.min + Vec2::new(0.0, PAD),
            max: self.rect.max - Vec2::new(0.0, PAD),
        }
    }

    /// The row under element-space point `p`, if any.
    pub fn row_at(&self, p: Vec2) -> Option<usize> {
        let rows = self.rows_rect();
        if !rows.contains(p) || self.count == 0 {
            return None;
        }
        let i = ((p.y - rows.min.y + self.scroll) / self.item_height).floor();
        (i >= 0.0 && (i as usize) < self.count).then_some(i as usize)
    }

    /// The scroll offset that shows row `i` (unchanged when it is visible already).
    pub fn scroll_to(&self, i: usize) -> f32 {
        let top = i as f32 * self.item_height;
        let view = self.rows_rect().size().y;
        let mut s = self.scroll;
        if top < s {
            s = top;
        }
        if top + self.item_height > s + view {
            s = top + self.item_height - view;
        }
        s.clamp(0.0, self.max_scroll)
    }
}

/// The geometry of the open list `open` in `layout` (`None` when the dropdown is not laid out
/// or no longer a dropdown).
pub fn geometry(world: &World, layout: &ComputedLayout, open: &OpenList) -> Option<ListGeometry> {
    let node = layout.index_of(open.entity)?;
    let dd = world.get::<UiDropdown>(open.entity)?;
    ListGeometry::compute(layout, node, &dd, open.scroll)
}

/// Where screen point `p` falls on the open list: `None` outside it, `Some(row)` inside
/// (`Some(None)` on its padding).
pub fn hit(
    world: &World,
    layout: &ComputedLayout,
    open: &OpenList,
    p: Vec2,
) -> Option<Option<usize>> {
    let g = geometry(world, layout, open)?;
    let local = layout.from_screen(g.node, p)?;
    g.rect.contains(local).then(|| g.row_at(local))
}

/// Selects option `index` of dropdown `e` (as the player did): `on_ui_selection_changed`
/// when it changes.
pub fn select(world: &mut World, e: EntityId, index: usize, events: &mut Vec<UiEvent>) {
    let Some(mut dd) = world.get_mut::<UiDropdown>(e) else {
        return;
    };
    let Ok(i) = i32::try_from(index) else { return };
    if index >= dd.options.len() || dd.value == i {
        return;
    }
    dd.value = i;
    let text = dd.options[index].clone();
    events.push(UiEvent::SelectionChanged(e, i, text));
}

/// Draws the open list on top of its canvas.
pub(super) fn draw(
    world: &World,
    res: &mut super::layout::UiResources,
    assets: &dyn ember_core::assets::AssetSource,
    layout: &ComputedLayout,
    open: &OpenList,
    cmds: &mut Vec<crate::hud::UiCommand>,
) {
    use crate::hud::{UiCommand, UiTextBox, push_mesh};

    let Some(g) = geometry(world, layout, open) else {
        return;
    };
    let Some(dd) = world.get::<UiDropdown>(open.entity).map(|d| (*d).clone()) else {
        return;
    };
    let node = &layout.nodes[g.node];
    let alpha = node.alpha;
    let tint = |c: Vec4| Vec4::new(c.x, c.y, c.z, c.w * alpha);
    // The list's own bounding box clips its rows (not the dropdown's ancestors: a dropdown
    // in a scroll view opens over its edge).
    let corners = g.rect.corners();
    let mut screen = [Vec2::ZERO; 4];
    for (k, c) in corners.into_iter().enumerate() {
        let Some(s) = layout.to_screen(g.node, c) else {
            return;
        };
        screen[k] = s;
    }
    let list_clip = Rect2::bounding(&screen);
    let rows_clip = {
        let r = g.rows_rect();
        let pts: Vec<Vec2> = r
            .corners()
            .into_iter()
            .filter_map(|c| layout.to_screen(g.node, c))
            .collect();
        Rect2::bounding(&pts)
    };
    let slice_scale = finite_or(dd.slice_scale, 1.0).max(0.0);
    let sliced = |image: &str, color: Vec4, corner_radius: f32| UiImage {
        image: image.to_string(),
        color,
        slice_border: if dd.slice_border.is_finite() {
            dd.slice_border.max(Vec4::ZERO)
        } else {
            Vec4::ZERO
        },
        slice_scale,
        corner_radius,
        ..UiImage::default()
    };
    // Background: the list image (9-sliced) or a rounded solid rect.
    let list_tex = res.images.get(assets, &dd.list_image);
    let background = super::image::image_geometry(
        g.rect,
        &sliced(
            &dd.list_image,
            dd.list_color,
            finite_or(dd.corner_radius, 0.0).max(0.0),
        ),
        list_tex.as_ref().map(super::image::UiTexture::size),
    );
    if let Some(m) = super::draw::map_geometry(
        layout,
        g.node,
        &background,
        tint(dd.list_color),
        list_tex,
        None,
    ) {
        push_mesh(cmds, m);
    }
    let first = (g.scroll / g.item_height).floor().max(0.0) as usize;
    let visible = (g.rows_rect().size().y / g.item_height).ceil() as usize + 1;
    let rows = first..(first + visible).min(g.count);
    // Separators between rows (under the row backgrounds, so highlights cover them).
    if dd.separator_color.w > 0.0 && dd.separator_color.is_finite() {
        let thickness = 1.0 / layout.canvases[node.canvas].scale.max(1e-3);
        let pad = finite_or(dd.item_padding, 0.0).max(0.0);
        let mut geo = super::image::Geometry::default();
        for idx in rows.clone().filter(|&i| i + 1 < g.count) {
            let r = g.row_rect(idx);
            geo.quad(
                Rect2 {
                    min: Vec2::new(r.min.x + pad, r.max.y - thickness * 0.5),
                    max: Vec2::new(r.max.x - pad, r.max.y + thickness * 0.5),
                },
                Rect2::default(),
            );
        }
        if let Some(m) = super::draw::map_geometry(
            layout,
            g.node,
            &geo,
            tint(dd.separator_color),
            None,
            Some(rows_clip),
        ) {
            push_mesh(cmds, m);
        }
    }
    // Row backgrounds: the selected option, then the highlight over it.
    let item_tex = res.images.get(assets, &dd.item_image);
    let value = usize::try_from(dd.value).ok();
    for (idx, color) in [
        (value, dd.selected_color),
        (Some(open.highlighted), dd.highlight_color),
    ] {
        let Some(idx) = idx.filter(|i| rows.contains(i)) else {
            continue;
        };
        let geo = super::image::image_geometry(
            g.row_rect(idx),
            &sliced(&dd.item_image, color, 0.0),
            item_tex.as_ref().map(super::image::UiTexture::size),
        );
        if let Some(m) = super::draw::map_geometry(
            layout,
            g.node,
            &geo,
            tint(color),
            item_tex.clone(),
            Some(rows_clip),
        ) {
            push_mesh(cmds, m);
        }
    }
    // Row icons and texts (in the label's font).
    let label = world.get::<UiText>(dd.label).map(|t| (*t).clone());
    let font = label.as_ref().and_then(|t| res.fonts.for_text(assets, t));
    let size = if dd.text_size.is_finite() && dd.text_size > 0.0 {
        dd.text_size
    } else {
        label.as_ref().map_or(24.0, |t| t.size)
    };
    let direction = label.as_ref().map(|t| t.direction).unwrap_or_default();
    let canvas = &layout.canvases[node.canvas];
    let dpi = super::draw::display_scale(layout);
    let px = canvas.scale * super::draw::uniform_scale(layout, g.node) * dpi;
    let pad = finite_or(dd.item_padding, TEXT_INSET).clamp(0.0, g.rect.size().x * 0.5);
    let icon_side = g.item_height * ICON_FRACTION;
    let icons_at_right = direction == UiTextDirection::RightToLeft;
    for idx in rows.clone() {
        let Some(path) = dd.option_icons.get(idx).filter(|p| !p.is_empty()) else {
            continue;
        };
        let Some(tex) = res.images.get(assets, path) else {
            continue;
        };
        let r = g.row_rect(idx);
        let x = if icons_at_right {
            r.max.x - pad - icon_side
        } else {
            r.min.x + pad
        };
        let icon_rect = Rect2::from_min_size(
            Vec2::new(x, r.min.y + (g.item_height - icon_side) * 0.5),
            Vec2::splat(icon_side),
        );
        let image = UiImage {
            image: path.clone(),
            color: dd.icon_color,
            preserve_aspect: true,
            ..UiImage::default()
        };
        let geo = super::image::image_geometry(icon_rect, &image, Some(tex.size()));
        if let Some(m) = super::draw::map_geometry(
            layout,
            g.node,
            &geo,
            tint(dd.icon_color),
            Some(tex),
            Some(rows_clip),
        ) {
            push_mesh(cmds, m);
        }
    }
    let any_icon = dd.option_icons.iter().take(g.count).any(|p| !p.is_empty());
    let icon_room = if any_icon { icon_side + pad * 0.5 } else { 0.0 };
    if px > 1e-4 {
        for idx in rows {
            let r = g.row_rect(idx);
            // Rows line their texts up whether or not their own option has an icon.
            let (lead, trail) = if icons_at_right {
                (pad, pad + icon_room)
            } else {
                (pad + icon_room, pad)
            };
            let text_rect = Rect2 {
                min: r.min + Vec2::new(lead, 0.0),
                max: (r.max - Vec2::new(trail, 0.0)).max(r.min + Vec2::new(lead, 0.0)),
            };
            let (Some(origin), Some(axis_end)) = (
                layout.to_screen(g.node, text_rect.min),
                layout.to_screen(
                    g.node,
                    text_rect.min + Vec2::new(text_rect.size().x.max(1.0), 0.0),
                ),
            ) else {
                continue;
            };
            let d = axis_end - origin;
            let color = if idx == open.highlighted {
                dd.highlight_text_color
            } else {
                dd.text_color
            };
            let mut style = super::text::TextStyle::plain(&dd.options[idx], size * px, tint(color));
            style.font = font.clone();
            style.direction = direction;
            style.align = dd.item_align;
            style.wrap_width = (text_rect.size().x * px).max(1.0);
            style.max_rows = 1;
            style.ellipsis = true;
            let style = res.measurer.visual(&style);
            let tb = UiTextBox {
                style,
                origin,
                size: text_rect.size() * px,
                angle: d.y.atan2(d.x),
                valign: UiVAlign::Middle,
                scroll_x: 0.0,
                outline: None,
                shadow: None,
                clip: Some(rows_clip),
            };
            if cmds.len() < crate::hud::MAX_UI_COMMANDS {
                cmds.push(UiCommand::TextBox(Box::new(super::draw::logical(tb, dpi))));
            }
        }
    }
    // Scroll bar.
    if g.max_scroll > 0.0 {
        let view = g.rows_rect();
        let thickness = 4.0 / canvas.scale.max(1e-3);
        let total = g.count as f32 * g.item_height;
        let len =
            (view.size().y * view.size().y / total.max(1e-3)).clamp(thickness * 2.0, view.size().y);
        let y = view.min.y + (view.size().y - len) * (g.scroll / g.max_scroll);
        let mut geo = super::image::Geometry::default();
        geo.quad(
            Rect2::from_min_size(
                Vec2::new(view.max.x - thickness - 2.0, y),
                Vec2::new(thickness, len),
            ),
            Rect2::default(),
        );
        if let Some(m) = super::draw::map_geometry(
            layout,
            g.node,
            &geo,
            tint(Vec4::new(1.0, 1.0, 1.0, 0.35)),
            None,
            Some(list_clip),
        ) {
            push_mesh(cmds, m);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::layout::{LayoutParams, UiResources, compute_layout};
    use ember_core::assets::FsAssetSource;
    use ember_core::ui::{UiCanvas, UiRect, UiScaleMode};
    use ember_renderer::CameraDesc;

    fn setup(y: f32, options: usize) -> (World, EntityId) {
        let mut w = World::new();
        let c = w.spawn_named("Canvas");
        w.insert(
            c,
            UiCanvas {
                scale_mode: UiScaleMode::ConstantPixelSize,
                ..UiCanvas::default()
            },
        )
        .unwrap();
        let d = w.spawn_named("Dropdown");
        w.set_parent(d, Some(c)).unwrap();
        w.insert(
            d,
            UiRect {
                anchor_min: Vec2::ZERO,
                anchor_max: Vec2::ZERO,
                pivot: Vec2::ZERO,
                position: Vec2::new(100.0, y),
                size: Vec2::new(200.0, 40.0),
                ..UiRect::default()
            },
        )
        .unwrap();
        w.insert(
            d,
            UiDropdown {
                options: (0..options).map(|i| format!("Option {i}")).collect(),
                value: 1,
                item_height: 30.0,
                max_visible_items: 4,
                ..UiDropdown::default()
            },
        )
        .unwrap();
        (w, d)
    }

    fn layout(w: &World) -> ComputedLayout {
        let dir = tempfile::tempdir().unwrap();
        let assets = FsAssetSource::new(dir.path());
        let camera = CameraDesc::default();
        compute_layout(
            w,
            &assets,
            &mut UiResources::default(),
            &LayoutParams {
                screen: Vec2::new(800.0, 600.0),
                dpi: 1.0,
                camera: &camera,
            },
        )
    }

    #[test]
    fn the_list_opens_below_or_above_and_scrolls() {
        let (w, d) = setup(100.0, 10);
        let l = layout(&w);
        let open = OpenList::new(d, &w.get::<UiDropdown>(d).unwrap());
        assert_eq!(open.highlighted, 1, "opens on the selected option");
        let g = geometry(&w, &l, &open).unwrap();
        assert_eq!(
            g.rect.min,
            Vec2::new(100.0, 142.0),
            "right under the dropdown"
        );
        assert_eq!(g.rect.size(), Vec2::new(200.0, 4.0 * 30.0 + 8.0));
        assert_eq!(g.max_scroll, 6.0 * 30.0);
        // Rows under points (screen = canvas units here).
        assert_eq!(g.row_at(Vec2::new(150.0, 147.0)), Some(0));
        assert_eq!(g.row_at(Vec2::new(150.0, 146.0 + 65.0)), Some(2));
        assert_eq!(g.row_at(Vec2::new(150.0, 143.0)), None, "padding");
        assert_eq!(hit(&w, &l, &open, Vec2::new(150.0, 180.0)), Some(Some(1)));
        assert_eq!(hit(&w, &l, &open, Vec2::new(50.0, 180.0)), None);
        // Scrolling keeps rows reachable and is clamped.
        let scrolled =
            ListGeometry::compute(&l, g.node, &w.get::<UiDropdown>(d).unwrap(), 1e9).unwrap();
        assert_eq!(scrolled.scroll, scrolled.max_scroll);
        assert_eq!(scrolled.row_at(Vec2::new(150.0, 147.0)), Some(6));
        assert_eq!(g.scroll_to(9), 6.0 * 30.0);
        assert_eq!(g.scroll_to(0), 0.0);
        assert_eq!(scrolled.scroll_to(9), scrolled.scroll, "already visible");
        // Near the bottom of the screen the list opens above.
        let (w, d) = setup(520.0, 10);
        let l = layout(&w);
        let open = OpenList::new(d, &w.get::<UiDropdown>(d).unwrap());
        let g = geometry(&w, &l, &open).unwrap();
        assert!(g.rect.max.y <= 520.0, "{:?}", g.rect);
        // Few options: no scrolling, and the list is only as tall as they are.
        let (w, d) = setup(100.0, 2);
        let l = layout(&w);
        let g = geometry(&w, &l, &OpenList::new(d, &w.get::<UiDropdown>(d).unwrap())).unwrap();
        assert_eq!(g.max_scroll, 0.0);
        assert_eq!(g.rect.size().y, 2.0 * 30.0 + 8.0);
    }

    #[test]
    fn selecting_reports_changes_only() {
        let (mut w, d) = setup(100.0, 3);
        let mut events = Vec::new();
        select(&mut w, d, 1, &mut events);
        assert!(events.is_empty(), "already selected");
        select(&mut w, d, 2, &mut events);
        assert_eq!(
            events,
            vec![UiEvent::SelectionChanged(d, 2, "Option 2".into())]
        );
        select(&mut w, d, 7, &mut events);
        assert_eq!(events.len(), 1, "out of range");
        assert_eq!(w.get::<UiDropdown>(d).unwrap().value, 2);
    }

    #[test]
    fn list_rows_draw_their_style_images_and_icons() {
        use crate::hud::UiCommand;
        use ember_core::ui::UiHAlign;
        let (mut w, d) = setup(100.0, 3);
        {
            let mut dd = w.get_mut::<UiDropdown>(d).unwrap();
            dd.list_image = "assets/ui/panel.png".into();
            dd.item_image = "assets/ui/frame.png".into();
            dd.slice_border = Vec4::splat(4.0);
            dd.item_padding = 10.0;
            dd.item_align = UiHAlign::Center;
            dd.highlight_text_color = Vec4::new(0.0, 0.0, 0.0, 1.0);
            dd.text_color = Vec4::new(1.0, 1.0, 0.0, 1.0);
            dd.option_icons = vec!["assets/ui/check.png".into(), String::new()];
            dd.separator_color = Vec4::new(1.0, 0.0, 0.0, 1.0);
        }
        let assets = FsAssetSource::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../projects/sandbox"
        ));
        let l = layout(&w);
        let mut open = OpenList::new(d, &w.get::<UiDropdown>(d).unwrap());
        open.highlighted = 2;
        let mut res = UiResources::default();
        let mut cmds = Vec::new();
        draw(&w, &mut res, &assets, &l, &open, &mut cmds);
        res.measurer.finish();
        assert!(res.images.take_errors().is_empty());
        let meshes: Vec<_> = cmds
            .iter()
            .filter_map(|c| match c {
                UiCommand::Mesh(m) => Some(m),
                _ => None,
            })
            .collect();
        let textured = |key: &str| {
            meshes
                .iter()
                .filter(|m| m.texture.as_ref().is_some_and(|t| t.key() == key))
                .collect::<Vec<_>>()
        };
        // The list background is the 9-sliced panel (9 quads), the selected and the
        // highlighted rows the frame image.
        let list = textured("assets/ui/panel.png");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].indices.len(), 9 * 6);
        assert_eq!(
            textured("assets/ui/frame.png")
                .iter()
                .map(|m| m.indices.len())
                .sum::<usize>(),
            2 * 9 * 6
        );
        // Option 0's icon: square, 70% of the row, inset by the padding (rows start at
        // y = 142 + 4 under the dropdown at x = 100).
        let icon = textured("assets/ui/check.png");
        assert_eq!(icon.len(), 1);
        let xs = icon[0].vertices.iter().map(|v| v.pos.x);
        let (x0, x1) = (xs.clone().fold(f32::MAX, f32::min), xs.fold(0.0, f32::max));
        assert!(
            (x0 - 110.0).abs() < 1e-3 && (x1 - 131.0).abs() < 1e-3,
            "{x0}..{x1}"
        );
        // Two separators between three rows, red, inside the padding.
        let red: Vec<_> = meshes
            .iter()
            .flat_map(|m| &m.vertices)
            .filter(|v| v.color == Vec4::new(1.0, 0.0, 0.0, 1.0))
            .collect();
        assert_eq!(red.len(), 2 * 4);
        assert!(red.iter().all(|v| (110.0..=290.0).contains(&v.pos.x)));
        // Texts line up after the icon column on every row, centred, the highlighted row in
        // its own color.
        let texts: Vec<_> = cmds
            .iter()
            .filter_map(|c| match c {
                UiCommand::TextBox(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 3);
        for (i, t) in texts.iter().enumerate() {
            assert!(
                (t.origin.x - (110.0 + 21.0 + 5.0)).abs() < 1e-3,
                "{}",
                t.origin.x
            );
            assert!(
                (t.size.x - (200.0 - 20.0 - 26.0)).abs() < 1e-3,
                "{}",
                t.size.x
            );
            assert_eq!(t.style.align, UiHAlign::Center);
            let color = t.style.sections[0].color;
            let want = if i == 2 {
                Vec4::new(0.0, 0.0, 0.0, 1.0)
            } else {
                Vec4::new(1.0, 1.0, 0.0, 1.0)
            };
            assert_eq!(color, want, "row {i}");
        }
    }
}
