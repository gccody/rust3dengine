//! Game HUD: 2D text and shapes drawn by scripts (`ui.text`, `ui.rect`, ...)
//! over the 3D view.
//!
//! Scripts record [`UiCommand`]s each frame into the game state; whoever
//! owns the output (player window, editor viewport, screenshot readback)
//! draws them with [`HudRenderer`] after the 3D frame. Text is laid out and
//! rasterized by egui's font system, so HUDs look the same everywhere,
//! including in headless screenshots used by automated tests.
//!
//! Coordinates are physical pixels with the origin at the top-left corner of
//! the game view; [`GameState::screen_size`](crate::GameState::screen_size)
//! tells scripts the current size.

use std::collections::HashMap;

use ember_core::glam::{Vec2, Vec4};
use ember_renderer::{GpuContext, wgpu};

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

/// One HUD drawing command (colors are display-space RGBA in 0..1).
#[derive(Clone, Debug, PartialEq)]
pub enum UiCommand {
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
}

/// Most commands accepted per frame (protects against runaway scripts).
pub const MAX_UI_COMMANDS: usize = 20_000;
/// Longest text accepted per command.
pub const MAX_UI_TEXT: usize = 4096;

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
        })
        .collect()
}

fn color32(c: Vec4) -> egui::Color32 {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    egui::Color32::from_rgba_unmultiplied(q(c.x), q(c.y), q(c.z), q(c.w))
}

fn pos2(v: Vec2) -> egui::Pos2 {
    egui::pos2(v.x, v.y)
}

struct FormatRenderer {
    egui: egui::Context,
    renderer: egui_wgpu::Renderer,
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
    /// of `target` (a `size` pixel view of `format`).
    pub fn encode(
        &mut self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        size: (u32, u32),
        commands: &[UiCommand],
    ) {
        if commands.is_empty() || size.0 == 0 || size.1 == 0 {
            return;
        }
        let fr = self
            .per_format
            .entry(format)
            .or_insert_with(|| FormatRenderer {
                egui: egui::Context::default(),
                renderer: egui_wgpu::Renderer::new(
                    &ctx.device,
                    format,
                    egui_wgpu::RendererOptions::default(),
                ),
            });
        fr.egui.set_pixels_per_point(1.0);
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size.0 as f32, size.1 as f32),
            )),
            ..Default::default()
        };
        let mut output = fr.egui.run_ui(raw, |ui| {
            let painter = ui.ctx().layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("ember-hud"),
            ));
            for cmd in commands.iter().take(MAX_UI_COMMANDS) {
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
                            painter.circle_filled(
                                pos2(*center),
                                radius.clamp(0.0, 8192.0),
                                color32(*color),
                            );
                        }
                        Some(w) => {
                            painter.circle_stroke(
                                pos2(*center),
                                radius.clamp(0.0, 8192.0),
                                (w.clamp(0.0, 256.0), color32(*color)),
                            );
                        }
                    },
                }
            }
        });
        let textures = std::mem::take(&mut output.textures_delta);
        for (id, deltas) in &textures.set {
            for delta in deltas {
                fr.renderer
                    .update_texture(&ctx.device, &ctx.queue, *id, delta);
            }
        }
        let jobs = fr
            .egui
            .tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [size.0, size.1],
            pixels_per_point: output.pixels_per_point,
        };
        // No paint callbacks are used, so there are no extra command buffers.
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
        self.encode(ctx, &mut encoder, target, format, size, commands);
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
        assert_eq!(scale_commands(&[], Vec2::ZERO, Vec2::ONE), vec![]);
    }

    #[test]
    fn color_conversion_clamps() {
        assert_eq!(
            color32(Vec4::new(2.0, -1.0, 0.5, 1.0)),
            egui::Color32::from_rgba_unmultiplied(255, 0, 128, 255)
        );
    }
}
