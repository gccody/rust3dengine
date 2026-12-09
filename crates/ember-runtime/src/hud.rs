//! Game HUD: 2D text, shapes, textured meshes and text boxes drawn over the 3D view.
//!
//! Each frame the game records [`UiCommand`]s into the game state: scripts through the
//! immediate-mode `ui.*` API, and the retained UI ([`crate::ui`]), which compiles its canvases
//! into textured meshes and text boxes after the frame's scripts ran. Whoever owns the output
//! (player window, editor viewport, screenshot readback) draws them with [`HudRenderer`] after
//! the 3D frame, so every host shows the same UI without knowing about UI entities.
//!
//! Drawing goes through egui's tessellator and wgpu renderer: text is laid out and rasterized
//! by egui's font system (custom fonts are registered on demand), images are uploaded once per
//! load as egui textures, consecutive meshes sharing a texture and clip rect are batched into
//! one draw ([`push_mesh`]), and clip rects become scissor rects. Commands under a clipper
//! that is not axis-aligned on screen also carry its exact convex outline: their run of
//! shapes is tessellated on its own and its triangles cut to it ([`crate::ui::clip`]).
//! Colors are display-space
//! (sRGB) RGBA with straight alpha. egui premultiplies them in display space (images are
//! uploaded to sRGB textures and premultiplied the same way, so edges have no dark fringes)
//! and, on the sRGB targets every host renders to, composites them over the target in linear
//! light; opaque colors are stored exactly as authored.
//! Everything is CPU-deterministic, so headless screenshots used by automated tests match the
//! window.
//!
//! World-space canvases are drawn after the 3D frame too, but they belong to the scene: the
//! commands after a [`UiCommand::DepthTest`] marker are hidden where the scene's depth buffer
//! is nearer than the canvas plane. egui's pipeline has no depth test, so such a group is
//! tessellated by egui as usual and drawn by a small pipeline of ours inside egui's pass (an
//! egui paint callback, [`depth_ui`]) whose fragment shader compares the plane's depth at
//! each pixel with the scene's; colors, blending and dithering are egui's. Hosts without a
//! scene depth buffer of the target's size draw the group without the test.
//!
//! Coordinates are physical pixels with the origin at the top-left corner of
//! the game view; [`GameState::screen_size`](crate::GameState::screen_size)
//! tells scripts the current size.

use std::collections::{BTreeMap, HashMap};

use ember_core::glam::{Vec2, Vec3, Vec4};
use ember_core::ui::{UiHAlign, UiVAlign};
use ember_renderer::{GpuContext, wgpu};

pub(crate) mod depth_ui;

use crate::ui::clip::ClipShape;
use crate::ui::image::UiTexture;
use crate::ui::layout::Rect2;
use crate::ui::text::{TextStyle, UiFont, color32, font_definitions, layout_job};

/// Horizontal anchoring of text relative to its position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    /// Position is the top-left corner.
    Left,
    /// Position is the top-centre.
    Center,
    /// Position is the top-right corner.
    Right,
}

/// The depth of a world-space canvas's plane on screen: at pixel `(x, y)` its normalized
/// device depth is `coeffs.x * x + coeffs.y * y + coeffs.z` (reverse Z like the scene's depth
/// buffer: larger is nearer). Depth is affine in screen space for any plane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthPlane {
    /// `(a, b, c)` of `a·x + b·y + c`.
    pub coeffs: Vec3,
}

impl DepthPlane {
    /// The plane for pixel coordinates scaled by `k` (`x' = k.x · x`, `y' = k.y · y`).
    pub fn scaled(self, k: Vec2) -> Self {
        let k = k.max(Vec2::splat(1e-6));
        Self {
            coeffs: Vec3::new(self.coeffs.x / k.x, self.coeffs.y / k.y, self.coeffs.z),
        }
    }

    /// The plane's depth at pixel `p`.
    pub fn depth_at(&self, p: Vec2) -> f32 {
        self.coeffs.x * p.x + self.coeffs.y * p.y + self.coeffs.z
    }
}

/// One HUD drawing command (colors are display-space RGBA in 0..1).
#[derive(Clone, Debug, PartialEq)]
pub enum UiCommand {
    /// The commands after this one (up to the next marker) are hidden where scene geometry is
    /// nearer than this plane; `None` draws them over everything again. The retained UI emits
    /// these around world-space canvases with [`UiCanvas::depth_test`](ember_core::ui::UiCanvas).
    DepthTest(Option<DepthPlane>),
    /// A line of text.
    Text {
        /// Text to draw.
        text: String,
        /// Anchor point in pixels.
        pos: Vec2,
        /// Font height in pixels.
        size: f32,
        /// Color.
        color: Vec4,
        /// Anchoring.
        align: TextAlign,
    },
    /// A filled rectangle.
    Rect {
        /// Top-left corner.
        pos: Vec2,
        /// Width and height.
        size: Vec2,
        /// Color.
        color: Vec4,
    },
    /// A line segment.
    Line {
        /// Start.
        a: Vec2,
        /// End.
        b: Vec2,
        /// Thickness in pixels.
        width: f32,
        /// Color.
        color: Vec4,
    },
    /// A circle (filled, or an outline of the given width).
    Circle {
        /// Centre.
        center: Vec2,
        /// Radius.
        radius: f32,
        /// Color.
        color: Vec4,
        /// `None` = filled; `Some(w)` = outline of width `w`.
        outline: Option<f32>,
    },
    /// Triangles, optionally textured (images, solid UI rects, carets).
    Mesh(Box<UiMesh>),
    /// A laid-out block of text (retained UI labels, `ui.text_font`).
    TextBox(Box<UiTextBox>),
}

/// A vertex of a [`UiMesh`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiVertex {
    /// Screen position in pixels.
    pub pos: Vec2,
    /// Texture coordinate (0..1, top-left origin; ignored without a texture).
    pub uv: Vec2,
    /// Display-space RGBA (0..1), multiplied with the texture.
    pub color: Vec4,
}

/// Triangles drawn in one batch.
#[derive(Clone, Debug, PartialEq)]
pub struct UiMesh {
    /// Vertices.
    pub vertices: Vec<UiVertex>,
    /// Triangle indices into `vertices`.
    pub indices: Vec<u32>,
    /// Texture (`None`: solid color).
    pub texture: Option<UiTexture>,
    /// Screen-space scissor rect.
    pub clip: Option<Rect2>,
    /// Exact convex clip region when `clip` is not exact (rotated or perspective clipping
    /// parents): the triangles are cut to it.
    pub clip_shape: Option<ClipShape>,
}

/// Vertices per batched mesh before a new batch starts.
const MAX_BATCH_VERTICES: usize = 60_000;

impl UiMesh {
    /// Can `other` be appended to this mesh (same texture and clip)?
    pub fn batches_with(&self, other: &UiMesh) -> bool {
        self.texture == other.texture
            && self.clip == other.clip
            && self.clip_shape == other.clip_shape
            && self.vertices.len() + other.vertices.len() <= MAX_BATCH_VERTICES
    }

    /// Appends another mesh's triangles.
    pub fn append(&mut self, other: &UiMesh) {
        let base = self.vertices.len() as u32;
        self.vertices.extend_from_slice(&other.vertices);
        self.indices.extend(other.indices.iter().map(|i| i + base));
    }
}

/// Appends a mesh to a command list, merging it into the previous mesh when they share a
/// texture and clip rect (fewer draw calls).
pub fn push_mesh(out: &mut Vec<UiCommand>, mesh: UiMesh) {
    if mesh.indices.is_empty() {
        return;
    }
    if let Some(UiCommand::Mesh(last)) = out.last_mut()
        && last.batches_with(&mesh)
    {
        last.append(&mesh);
        return;
    }
    if out.len() < MAX_UI_COMMANDS {
        out.push(UiCommand::Mesh(Box::new(mesh)));
    }
}

/// A block of text laid out inside a box.
#[derive(Clone, Debug, PartialEq)]
pub struct UiTextBox {
    /// Text, font, pixel size, wrapping and row limits.
    pub style: TextStyle,
    /// Screen position of the box's top-left corner.
    pub origin: Vec2,
    /// Box size in pixels (before rotation).
    pub size: Vec2,
    /// Clockwise rotation of the box about `origin` (radians).
    pub angle: f32,
    /// Vertical alignment inside the box (horizontal alignment is `style.align`).
    pub valign: UiVAlign,
    /// Horizontal scroll of the text in pixels (text fields).
    pub scroll_x: f32,
    /// Outline width in pixels and color.
    pub outline: Option<(f32, Vec4)>,
    /// Shadow offset in pixels (box space) and color.
    pub shadow: Option<(Vec2, Vec4)>,
    /// Screen-space scissor rect.
    pub clip: Option<Rect2>,
    /// Exact convex clip region when `clip` is not exact (rotated or perspective clipping
    /// parents): the tessellated glyphs are cut to it.
    pub clip_shape: Option<ClipShape>,
}

impl UiTextBox {
    /// Offset of the text block's top-left corner inside the box for a block of `block`
    /// pixels.
    pub fn block_offset(&self, block: Vec2) -> Vec2 {
        let h = match self.style.align {
            UiHAlign::Left => 0.0,
            UiHAlign::Center => 0.5,
            UiHAlign::Right => 1.0,
        };
        let v = match self.valign {
            UiVAlign::Top => 0.0,
            UiVAlign::Middle => 0.5,
            UiVAlign::Bottom => 1.0,
        };
        Vec2::new(
            (self.size.x - block.x) * h - self.scroll_x,
            (self.size.y - block.y) * v,
        )
    }
}

/// Most commands accepted per frame (protects against runaway scripts).
pub const MAX_UI_COMMANDS: usize = 20_000;
/// Longest text accepted per command.
pub const MAX_UI_TEXT: usize = 4096;

fn scale_rect(c: Rect2, k: Vec2) -> Rect2 {
    Rect2 {
        min: c.min * k,
        max: c.max * k,
    }
}

/// Rescales commands laid out for a `from`-sized view to a `to`-sized one
/// (e.g. a screenshot at a different resolution than the game view).
pub fn scale_commands(commands: &[UiCommand], from: Vec2, to: Vec2) -> Vec<UiCommand> {
    let k = to / from.max(Vec2::ONE);
    let ks = k.y;
    commands
        .iter()
        .map(|c| match c.clone() {
            UiCommand::Text {
                text,
                pos,
                size,
                color,
                align,
            } => UiCommand::Text {
                text,
                pos: pos * k,
                size: size * ks,
                color,
                align,
            },
            UiCommand::Rect { pos, size, color } => UiCommand::Rect {
                pos: pos * k,
                size: size * k,
                color,
            },
            UiCommand::Line { a, b, width, color } => UiCommand::Line {
                a: a * k,
                b: b * k,
                width: width * ks,
                color,
            },
            UiCommand::Circle {
                center,
                radius,
                color,
                outline,
            } => UiCommand::Circle {
                center: center * k,
                radius: radius * ks,
                color,
                outline: outline.map(|w| w * ks),
            },
            UiCommand::Mesh(mut m) => {
                for v in &mut m.vertices {
                    v.pos *= k;
                }
                m.clip = m.clip.map(|c| scale_rect(c, k));
                m.clip_shape = m.clip_shape.map(|c| c.scaled(k));
                UiCommand::Mesh(m)
            }
            UiCommand::TextBox(mut t) => {
                t.origin *= k;
                t.size *= k;
                t.style.size *= ks;
                if t.style.wrap_width.is_finite() {
                    t.style.wrap_width *= k.x;
                }
                t.scroll_x *= k.x;
                t.outline = t.outline.map(|(w, c)| (w * ks, c));
                t.shadow = t.shadow.map(|(o, c)| (o * k, c));
                t.clip = t.clip.map(|c| scale_rect(c, k));
                t.clip_shape = t.clip_shape.map(|c| c.scaled(k));
                UiCommand::TextBox(t)
            }
            UiCommand::DepthTest(p) => UiCommand::DepthTest(p.map(|p| p.scaled(k))),
        })
        .collect()
}

/// Multiplies the opacity of every color in `commands` by `alpha` (0..1; the editor fades
/// its game-UI preview while a 3D object is being edited). Non-finite values leave the
/// commands unchanged.
pub fn fade_commands(commands: &mut [UiCommand], alpha: f32) {
    if !alpha.is_finite() {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let fade = |c: &mut Vec4| c.w *= a;
    for c in commands {
        match c {
            UiCommand::Text { color, .. }
            | UiCommand::Rect { color, .. }
            | UiCommand::Line { color, .. }
            | UiCommand::Circle { color, .. } => fade(color),
            UiCommand::Mesh(m) => m.vertices.iter_mut().for_each(|v| fade(&mut v.color)),
            UiCommand::TextBox(t) => {
                t.style.sections.iter_mut().for_each(|s| fade(&mut s.color));
                if let Some((_, c)) = &mut t.outline {
                    fade(c);
                }
                if let Some((_, c)) = &mut t.shadow {
                    fade(c);
                }
            }
            UiCommand::DepthTest(_) => {}
        }
    }
}

fn pos2(v: Vec2) -> egui::Pos2 {
    egui::pos2(v.x, v.y)
}

/// Frames an unused image texture stays uploaded.
const TEXTURE_IDLE_FRAMES: u64 = 120;

struct FormatRenderer {
    egui: egui::Context,
    renderer: egui_wgpu::Renderer,
    /// Fonts registered with egui (by asset path).
    fonts: BTreeMap<String, UiFont>,
    /// Uploaded images: (path, generation) → (egui texture, last frame used).
    textures: HashMap<(String, u64), (egui::TextureHandle, u64)>,
    frame: u64,
    /// The depth-tested pipeline (created when a world-space canvas first needs it).
    depth: Option<depth_ui::DepthUi>,
}

impl FormatRenderer {
    /// Registers the fonts and uploads the images the commands use (before the egui pass,
    /// so they are available in it), and releases images unused for a while.
    fn prepare(&mut self, commands: &[UiCommand]) {
        self.frame += 1;
        let frame = self.frame;
        let mut new_font = false;
        for cmd in commands {
            match cmd {
                UiCommand::TextBox(t) => {
                    if let Some(f) = &t.style.font
                        && !self.fonts.contains_key(f.key())
                    {
                        self.fonts.insert(f.key().to_string(), f.clone());
                        new_font = true;
                    }
                }
                UiCommand::Mesh(m) => {
                    let Some(tex) = &m.texture else { continue };
                    let key = (tex.key().to_string(), tex.generation());
                    if let Some(entry) = self.textures.get_mut(&key) {
                        entry.1 = frame;
                        continue;
                    }
                    let image = egui::ColorImage::from_rgba_unmultiplied(
                        [tex.width() as usize, tex.height() as usize],
                        tex.rgba(),
                    );
                    let handle = self.egui.load_texture(
                        format!("ember-ui:{}", tex.key()),
                        image,
                        egui::TextureOptions::LINEAR,
                    );
                    self.textures.insert(key, (handle, frame));
                }
                _ => {}
            }
        }
        if new_font {
            self.egui.set_fonts(font_definitions(self.fonts.values()));
        }
        self.textures
            .retain(|_, (_, used)| frame.saturating_sub(*used) <= TEXTURE_IDLE_FRAMES);
    }

    fn texture_id(&self, tex: &UiTexture) -> Option<egui::TextureId> {
        self.textures
            .get(&(tex.key().to_string(), tex.generation()))
            .map(|(h, _)| h.id())
    }
}

fn clipped(painter: &egui::Painter, clip: Option<Rect2>) -> egui::Painter {
    match clip {
        Some(c) => painter.with_clip_rect(egui::Rect::from_min_max(pos2(c.min), pos2(c.max))),
        None => painter.clone(),
    }
}

fn paint_mesh(painter: &egui::Painter, fr: &FormatRenderer, m: &UiMesh) {
    let (texture_id, textured) = match &m.texture {
        Some(t) => match fr.texture_id(t) {
            Some(id) => (id, true),
            None => return,
        },
        None => (egui::TextureId::default(), false),
    };
    let mut mesh = egui::Mesh::with_texture(texture_id);
    mesh.vertices = m
        .vertices
        .iter()
        .filter(|v| v.pos.is_finite())
        .map(|v| egui::epaint::Vertex {
            pos: pos2(v.pos),
            uv: if textured {
                egui::pos2(v.uv.x, v.uv.y)
            } else {
                egui::epaint::WHITE_UV
            },
            color: color32(v.color),
        })
        .collect();
    if mesh.vertices.len() != m.vertices.len() {
        return;
    }
    let n = mesh.vertices.len() as u32;
    if m.indices.iter().any(|&i| i >= n) {
        return;
    }
    mesh.indices = m.indices.clone();
    mesh.indices.truncate(mesh.indices.len() / 3 * 3);
    clipped(painter, m.clip).add(egui::Shape::mesh(mesh));
}

fn rotate(v: Vec2, angle: f32) -> Vec2 {
    let (s, c) = angle.sin_cos();
    Vec2::new(v.x * c - v.y * s, v.x * s + v.y * c)
}

fn paint_text_box(painter: &egui::Painter, fonts: &BTreeMap<String, UiFont>, t: &UiTextBox) {
    let mut style = t.style.clone();
    if let Some(f) = &style.font
        && !fonts.contains_key(f.key())
    {
        style.font = None;
    }
    if style.sections.iter().all(|s| s.text.is_empty())
        || !t.origin.is_finite()
        || !t.angle.is_finite()
    {
        return;
    }
    let galley = painter.layout_job(layout_job(&style));
    let block = galley.rect;
    let offset = t.block_offset(Vec2::new(block.width(), block.height()));
    let local = offset - Vec2::new(block.min.x, block.min.y);
    let painter = clipped(painter, t.clip);
    let draw = |extra: Vec2, color: Option<Vec4>| {
        let at = pos2(t.origin + rotate(local + extra, t.angle));
        let mut shape = egui::epaint::TextShape::new(at, galley.clone(), egui::Color32::WHITE);
        shape.angle = t.angle;
        if let Some(c) = color {
            shape.override_text_color = Some(color32(c));
        }
        painter.add(shape);
    };
    if let Some((offset, color)) = t.shadow {
        draw(offset, Some(color));
    }
    if let Some((w, color)) = t.outline
        && w > 0.0
    {
        let w = w.min(16.0);
        for k in 0..8 {
            let a = k as f32 * std::f32::consts::FRAC_PI_4;
            draw(Vec2::new(a.cos(), a.sin()) * w, Some(color));
        }
    }
    draw(Vec2::ZERO, None);
}

fn paint(painter: &egui::Painter, fr: &FormatRenderer, cmd: &UiCommand) {
    match cmd {
        UiCommand::Text {
            text,
            pos,
            size,
            color,
            align,
        } => {
            let anchor = match align {
                TextAlign::Left => egui::Align2::LEFT_TOP,
                TextAlign::Center => egui::Align2::CENTER_TOP,
                TextAlign::Right => egui::Align2::RIGHT_TOP,
            };
            painter.text(
                pos2(*pos),
                anchor,
                text,
                egui::FontId::proportional(size.clamp(4.0, 512.0)),
                color32(*color),
            );
        }
        UiCommand::Rect { pos, size, color } => {
            painter.rect_filled(
                egui::Rect::from_min_size(pos2(*pos), egui::vec2(size.x, size.y)),
                0.0,
                color32(*color),
            );
        }
        UiCommand::Line { a, b, width, color } => {
            painter.line_segment(
                [pos2(*a), pos2(*b)],
                (width.clamp(0.0, 256.0), color32(*color)),
            );
        }
        UiCommand::Circle {
            center,
            radius,
            color,
            outline,
        } => match outline {
            None => {
                painter.circle_filled(pos2(*center), radius.clamp(0.0, 8192.0), color32(*color));
            }
            Some(w) => {
                painter.circle_stroke(
                    pos2(*center),
                    radius.clamp(0.0, 8192.0),
                    (w.clamp(0.0, 256.0), color32(*color)),
                );
            }
        },
        UiCommand::Mesh(m) => paint_mesh(painter, fr, m),
        UiCommand::TextBox(t) => paint_text_box(painter, &fr.fonts, t),
        // Split out by `HudRenderer::encode`.
        UiCommand::DepthTest(_) => {}
    }
}

/// Marks the start of a segment in egui's shape list (index into the frame's segments): the
/// shapes up to the next marker share a depth plane and a clip shape.
struct SegmentMarker(usize);

/// What a run of shapes is drawn with: the depth plane (`None`: plain drawing) and the
/// convex clip shape its triangles are cut to.
type Segment = (Option<DepthPlane>, Option<ClipShape>);

/// The exact clip shape a command asks for.
fn clip_shape_of(cmd: &UiCommand) -> Option<&ClipShape> {
    match cmd {
        UiCommand::Mesh(m) => m.clip_shape.as_ref(),
        UiCommand::TextBox(t) => t.clip_shape.as_ref(),
        _ => None,
    }
}

/// The point `t` of the way from `a` to `b` (colors interpolated in egui's premultiplied
/// gamma space, as the rasterizer interpolates the vertex attribute).
fn lerp_vertex(a: &egui::epaint::Vertex, b: &egui::epaint::Vertex, t: f32) -> egui::epaint::Vertex {
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    let (ca, cb) = (a.color.to_array(), b.color.to_array());
    egui::epaint::Vertex {
        pos: a.pos.lerp(b.pos, t),
        uv: a.uv.lerp(b.uv, t),
        color: egui::Color32::from_rgba_premultiplied(
            mix(ca[0], cb[0]),
            mix(ca[1], cb[1]),
            mix(ca[2], cb[2]),
            mix(ca[3], cb[3]),
        ),
    }
}

/// Cuts the triangles of tessellated `prims` to `shape`.
fn clip_primitives(prims: &mut [egui::ClippedPrimitive], shape: &ClipShape) {
    for prim in prims {
        if let egui::epaint::Primitive::Mesh(mesh) = &mut prim.primitive {
            shape.clip_triangles(
                &mut mesh.vertices,
                &mut mesh.indices,
                |v| Vec2::new(v.pos.x, v.pos.y),
                lerp_vertex,
            );
        }
    }
}

/// Draws [`UiCommand`]s into a color target.
#[derive(Default)]
pub struct HudRenderer {
    per_format: HashMap<wgpu::TextureFormat, FormatRenderer>,
}

impl std::fmt::Debug for HudRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HudRenderer")
            .field("formats", &self.per_format.len())
            .finish()
    }
}

impl HudRenderer {
    /// A HUD renderer (GPU resources are created on first use per format).
    pub fn new() -> Self {
        Self::default()
    }

    /// Encodes the HUD into `encoder`, drawing over the existing contents
    /// of `target` (a `size` pixel view of `format`). `scene_depth` is the frame's resolved
    /// depth buffer (`Depth32Float`, reverse Z; smaller or larger than the target when the
    /// frame was rendered at a render scale): depth-tested world-space UI is hidden behind
    /// the scene when it is given, and drawn over it otherwise.
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &mut self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size: (u32, u32),
        commands: &[UiCommand],
        scene_depth: Option<&wgpu::TextureView>,
    ) {
        if commands.is_empty() || size.0 == 0 || size.1 == 0 {
            return;
        }
        let fr = self
            .per_format
            .entry(format)
            .or_insert_with(|| FormatRenderer {
                egui: crate::ui::text::ui_context(),
                renderer: egui_wgpu::Renderer::new(
                    &ctx.device,
                    format,
                    egui_wgpu::RendererOptions::default(),
                ),
                fonts: BTreeMap::new(),
                textures: HashMap::new(),
                frame: 0,
                depth: None,
            });
        fr.egui.set_pixels_per_point(1.0);
        fr.prepare(commands);
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size.0 as f32, size.1 as f32),
            )),
            ..Default::default()
        };
        let depth_view = scene_depth.filter(|v| {
            v.texture().format() == wgpu::TextureFormat::Depth32Float
                && commands
                    .iter()
                    .any(|c| matches!(c, UiCommand::DepthTest(Some(_))))
        });
        // The depth plane and clip shape of each segment, in order.
        let mut segments: Vec<Segment> = Vec::new();
        let mut output = {
            let shared: &FormatRenderer = fr;
            shared.egui.run_ui(raw, |ui| {
                segments.clear();
                let painter = ui.ctx().layer_painter(egui::LayerId::new(
                    egui::Order::Foreground,
                    egui::Id::unique("ember-hud"),
                ));
                let mut current: Segment = (None, None);
                let mark = |segments: &mut Vec<Segment>, current: &Segment| {
                    segments.push(current.clone());
                    painter.add(egui::Shape::Callback(egui::PaintCallback {
                        rect: egui::Rect::NOTHING,
                        callback: std::sync::Arc::new(SegmentMarker(segments.len() - 1)),
                    }));
                };
                for cmd in commands.iter().take(MAX_UI_COMMANDS) {
                    if let UiCommand::DepthTest(p) = cmd {
                        let p = p.filter(|_| depth_view.is_some());
                        if p != current.0 {
                            current.0 = p;
                            mark(&mut segments, &current);
                        }
                        continue;
                    }
                    let shape = clip_shape_of(cmd);
                    if shape != current.1.as_ref() {
                        current.1 = shape.cloned();
                        mark(&mut segments, &current);
                    }
                    paint(&painter, shared, cmd);
                }
            })
        };
        let textures = std::mem::take(&mut output.textures_delta);
        for (id, deltas) in &textures.set {
            for delta in deltas {
                fr.renderer
                    .update_texture(&ctx.device, &ctx.queue, *id, delta);
            }
        }
        // Split the shapes at the markers and tessellate each run on its own (then cut it to
        // its clip shape: tessellating at the end of the pass keeps the glyph atlas final).
        let mut runs: Vec<(Segment, Vec<egui::epaint::ClippedShape>)> =
            vec![((None, None), Vec::new())];
        for shape in std::mem::take(&mut output.shapes) {
            if let egui::Shape::Callback(cb) = &shape.shape
                && let Some(m) = cb.callback.downcast_ref::<SegmentMarker>()
            {
                let segment = segments.get(m.0).cloned().unwrap_or((None, None));
                runs.push((segment, Vec::new()));
            } else if let Some(run) = runs.last_mut() {
                run.1.push(shape);
            }
        }
        let mut plain: Vec<Option<Vec<egui::ClippedPrimitive>>> = Vec::new();
        let mut groups: Vec<(DepthPlane, Vec<egui::ClippedPrimitive>)> = Vec::new();
        for ((plane, clip_shape), shapes) in runs {
            if shapes.is_empty() {
                continue;
            }
            let mut prims = fr.egui.tessellate(shapes, output.pixels_per_point);
            if let Some(shape) = &clip_shape {
                clip_primitives(&mut prims, shape);
            }
            match plane {
                Some(p) => {
                    plain.push(None);
                    groups.push((p, prims));
                }
                None => plain.push(Some(prims)),
            }
        }
        let mut callbacks = match depth_view {
            Some(view) if !groups.is_empty() => fr
                .depth
                .get_or_insert_with(|| depth_ui::DepthUi::new(&ctx.device, format))
                .prepare(ctx, &fr.renderer, view, size, &groups),
            _ => Vec::new(),
        }
        .into_iter();
        let full =
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size.0 as f32, size.1 as f32));
        let mut jobs: Vec<egui::ClippedPrimitive> = Vec::new();
        for run in plain {
            match run {
                Some(prims) => jobs.extend(prims),
                None => {
                    if let Some(cb) = callbacks.next() {
                        jobs.push(egui::ClippedPrimitive {
                            clip_rect: full,
                            primitive: egui::epaint::Primitive::Callback(
                                egui_wgpu::Callback::new_paint_callback(full, cb),
                            ),
                        });
                    }
                }
            }
        }
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [size.0, size.1],
            pixels_per_point: output.pixels_per_point,
        };
        // The depth groups uploaded their buffers in `prepare`: no extra command buffers.
        let _ = fr
            .renderer
            .update_buffers(&ctx.device, &ctx.queue, encoder, &jobs, &screen);
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ember hud"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let mut pass = pass.forget_lifetime();
            fr.renderer.render(&mut pass, &jobs, &screen);
        }
        for id in &textures.free {
            fr.renderer.free_texture(id);
        }
        let mut textures = textures;
        textures.clear();
    }

    /// Draws the HUD into `target` with its own command submission.
    pub fn render(
        &mut self,
        ctx: &GpuContext,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size: (u32, u32),
        commands: &[UiCommand],
    ) {
        if commands.is_empty() {
            return;
        }
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("ember hud"),
            });
        self.encode(ctx, &mut encoder, target, format, size, commands, None);
        ctx.queue.submit([encoder.finish()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaling_commands() {
        let cmds = vec![
            UiCommand::Text {
                text: "hi".into(),
                pos: Vec2::new(100.0, 50.0),
                size: 20.0,
                color: Vec4::ONE,
                align: TextAlign::Center,
            },
            UiCommand::Rect {
                pos: Vec2::new(10.0, 10.0),
                size: Vec2::new(20.0, 20.0),
                color: Vec4::ONE,
            },
            UiCommand::Mesh(Box::new(UiMesh {
                vertices: vec![UiVertex {
                    pos: Vec2::new(10.0, 5.0),
                    uv: Vec2::ZERO,
                    color: Vec4::ONE,
                }],
                indices: vec![],
                texture: None,
                clip: Some(Rect2::from_min_size(Vec2::ZERO, Vec2::splat(10.0))),
                clip_shape: None,
            })),
            UiCommand::TextBox(Box::new(UiTextBox {
                style: TextStyle::plain("x", 10.0, Vec4::ONE),
                origin: Vec2::new(1.0, 2.0),
                size: Vec2::new(30.0, 10.0),
                angle: 0.0,
                valign: UiVAlign::Top,
                scroll_x: 2.0,
                outline: Some((1.0, Vec4::ONE)),
                shadow: None,
                clip: None,
                clip_shape: None,
            })),
        ];
        let out = scale_commands(&cmds, Vec2::new(200.0, 100.0), Vec2::new(400.0, 200.0));
        match &out[0] {
            UiCommand::Text { pos, size, .. } => {
                assert_eq!(*pos, Vec2::new(200.0, 100.0));
                assert_eq!(*size, 40.0);
            }
            other => panic!("{other:?}"),
        }
        match &out[1] {
            UiCommand::Rect { size, .. } => assert_eq!(*size, Vec2::new(40.0, 40.0)),
            other => panic!("{other:?}"),
        }
        match &out[2] {
            UiCommand::Mesh(m) => {
                assert_eq!(m.vertices[0].pos, Vec2::new(20.0, 10.0));
                assert_eq!(m.clip.unwrap().max, Vec2::splat(20.0));
            }
            other => panic!("{other:?}"),
        }
        match &out[3] {
            UiCommand::TextBox(t) => {
                assert_eq!(t.origin, Vec2::new(2.0, 4.0));
                assert_eq!(t.style.size, 20.0);
                assert_eq!(t.scroll_x, 4.0);
                assert_eq!(t.outline.unwrap().0, 2.0);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(scale_commands(&[], Vec2::ZERO, Vec2::ONE), vec![]);
    }

    #[test]
    fn depth_planes_follow_the_pixel_scale() {
        let plane = DepthPlane {
            coeffs: Vec3::new(0.002, -0.001, 0.5),
        };
        let p = Vec2::new(30.0, 40.0);
        let cmds = [
            UiCommand::DepthTest(Some(plane)),
            UiCommand::DepthTest(None),
        ];
        let out = scale_commands(&cmds, Vec2::new(200.0, 100.0), Vec2::new(400.0, 300.0));
        let UiCommand::DepthTest(Some(scaled)) = out[0] else {
            panic!("{out:?}");
        };
        // The same surface point, now at twice / three times the pixel coordinates.
        let q = p * Vec2::new(2.0, 3.0);
        assert!((scaled.depth_at(q) - plane.depth_at(p)).abs() < 1e-6);
        assert_eq!(out[1], UiCommand::DepthTest(None));
        // Fading leaves the markers alone.
        let mut faded = cmds.to_vec();
        fade_commands(&mut faded, 0.5);
        assert_eq!(faded, cmds.to_vec());
    }

    #[test]
    fn fading_commands() {
        let half = Vec4::new(1.0, 1.0, 1.0, 0.5);
        let mut cmds = vec![
            UiCommand::Rect {
                pos: Vec2::ZERO,
                size: Vec2::ONE,
                color: Vec4::ONE,
            },
            UiCommand::Line {
                a: Vec2::ZERO,
                b: Vec2::ONE,
                width: 1.0,
                color: half,
            },
            UiCommand::Mesh(Box::new(quad(0.0, None))),
            UiCommand::TextBox(Box::new(UiTextBox {
                style: TextStyle::plain("x", 10.0, Vec4::ONE),
                origin: Vec2::ZERO,
                size: Vec2::ONE,
                angle: 0.0,
                valign: UiVAlign::Top,
                scroll_x: 0.0,
                outline: Some((1.0, Vec4::ONE)),
                shadow: Some((Vec2::ONE, Vec4::ONE)),
                clip: None,
                clip_shape: None,
            })),
        ];
        let before = cmds.clone();
        fade_commands(&mut cmds, f32::NAN);
        assert_eq!(cmds, before, "non-finite alpha is ignored");
        fade_commands(&mut cmds, 0.25);
        let alphas: Vec<f32> = cmds
            .iter()
            .flat_map(|c| match c {
                UiCommand::Rect { color, .. } | UiCommand::Line { color, .. } => vec![color.w],
                UiCommand::Mesh(m) => m.vertices.iter().map(|v| v.color.w).collect(),
                UiCommand::TextBox(t) => vec![
                    t.style.sections[0].color.w,
                    t.outline.unwrap().1.w,
                    t.shadow.unwrap().1.w,
                ],
                _ => vec![],
            })
            .collect();
        assert_eq!(alphas[..2], [0.25, 0.125]);
        assert!(alphas[2..].iter().all(|a| *a == 0.25), "{alphas:?}");
        // Colors other than alpha are kept; alpha is clamped to 0..1.
        fade_commands(&mut cmds, 7.0);
        match &cmds[0] {
            UiCommand::Rect { color, .. } => assert_eq!(*color, Vec4::new(1.0, 1.0, 1.0, 0.25)),
            other => panic!("{other:?}"),
        }
    }

    fn quad(x: f32, texture: Option<UiTexture>) -> UiMesh {
        let v = |p: Vec2| UiVertex {
            pos: p,
            uv: Vec2::ZERO,
            color: Vec4::ONE,
        };
        UiMesh {
            vertices: vec![
                v(Vec2::new(x, 0.0)),
                v(Vec2::new(x + 1.0, 0.0)),
                v(Vec2::new(x + 1.0, 1.0)),
            ],
            indices: vec![0, 1, 2],
            texture,
            clip: None,
            clip_shape: None,
        }
    }

    #[test]
    fn meshes_batch_by_texture_and_clip() {
        let tex = UiTexture::from_rgba("a.png", 1, 1, 1, vec![255; 4]);
        let mut out = Vec::new();
        push_mesh(&mut out, quad(0.0, None));
        push_mesh(&mut out, quad(1.0, None));
        assert_eq!(out.len(), 1, "same texture: one batch");
        push_mesh(&mut out, quad(2.0, tex.clone()));
        push_mesh(&mut out, quad(3.0, tex.clone()));
        assert_eq!(out.len(), 2);
        let mut clipped = quad(4.0, tex);
        clipped.clip = Some(Rect2::default());
        push_mesh(&mut out, clipped);
        assert_eq!(out.len(), 3, "different clip: new batch");
        match &out[0] {
            UiCommand::Mesh(m) => {
                assert_eq!(m.vertices.len(), 6);
                assert_eq!(m.indices, vec![0, 1, 2, 3, 4, 5]);
            }
            other => panic!("{other:?}"),
        }
        // Empty meshes are dropped.
        let mut empty = quad(0.0, None);
        empty.indices.clear();
        push_mesh(&mut out, empty);
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn text_box_alignment() {
        let mut t = UiTextBox {
            style: TextStyle::plain("x", 10.0, Vec4::ONE),
            origin: Vec2::ZERO,
            size: Vec2::new(100.0, 50.0),
            angle: 0.0,
            valign: UiVAlign::Top,
            scroll_x: 0.0,
            outline: None,
            shadow: None,
            clip: None,
            clip_shape: None,
        };
        let block = Vec2::new(20.0, 10.0);
        assert_eq!(t.block_offset(block), Vec2::ZERO);
        t.style.align = UiHAlign::Center;
        t.valign = UiVAlign::Middle;
        assert_eq!(t.block_offset(block), Vec2::new(40.0, 20.0));
        t.style.align = UiHAlign::Right;
        t.valign = UiVAlign::Bottom;
        t.scroll_x = 5.0;
        assert_eq!(t.block_offset(block), Vec2::new(75.0, 40.0));
    }

    #[test]
    fn color_conversion_clamps() {
        assert_eq!(
            color32(Vec4::new(2.0, -1.0, 0.5, 1.0)),
            egui::Color32::from_rgba_unmultiplied(255, 0, 128, 255)
        );
    }
}
