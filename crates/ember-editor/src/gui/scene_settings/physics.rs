//! Physics: world gravity, with presets.

use egui::Ui;
use ember_runtime::core::glam::Vec3;

use super::super::icons;
use super::super::prop_rows;
use super::super::widgets;
use super::section::{Section, SectionCtx};

/// Gravity presets (name, acceleration in m/s²).
pub const GRAVITY_PRESETS: [(&str, Vec3); 4] = [
    ("Earth (9.81 m/s²)", Vec3::new(0.0, -9.81, 0.0)),
    ("Moon (1.62 m/s²)", Vec3::new(0.0, -1.62, 0.0)),
    ("Mars (3.72 m/s²)", Vec3::new(0.0, -3.72, 0.0)),
    ("Zero G", Vec3::ZERO),
];

/// The name of the preset `g` equals, if any.
pub fn preset_name(g: Vec3) -> Option<&'static str> {
    GRAVITY_PRESETS
        .iter()
        .find(|(_, v)| v.abs_diff_eq(g, 1e-4))
        .map(|(n, _)| *n)
}

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    let d = ctx.defaults.gravity;
    let g = &mut ctx.settings.gravity;
    let before = *g;
    let (changed, reset) = prop_rows::prop(
        u,
        "Gravity",
        "Acceleration applied to every dynamic body, in m/s² (Y is up).",
        !g.abs_diff_eq(d, 1e-6),
        |u| widgets::vec3_fields(u, g, 0.05),
    );
    if reset {
        *g = d;
    }
    if !g.is_finite() {
        *g = before;
    }
    let mut picked = None;
    let _ = prop_rows::prop(
        u,
        "Preset",
        "Set the gravity of a well-known body.",
        false,
        |u| {
            let text = preset_name(*g).unwrap_or("Custom");
            egui::ComboBox::from_id_salt("scene_gravity_preset")
                .selected_text(text)
                .truncate()
                .width((u.available_width() - 4.0).clamp(60.0, 240.0))
                .show_ui(u, |u| {
                    for (name, value) in GRAVITY_PRESETS {
                        if u.selectable_label(*g == value, name).clicked() {
                            picked = Some(value);
                        }
                    }
                });
            false
        },
    );
    if let Some(p) = picked {
        *g = p;
    }
    *g != before && (changed || reset || picked.is_some())
}

/// The section.
pub const SECTION: Section = Section {
    id: "physics",
    title: "Physics",
    icon: icons::ATOM,
    keywords: "gravity earth moon mars zero g acceleration",
    owns: &["gravity"],
    enabled: None,
    default_open: false,
    body,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_recognised() {
        assert_eq!(
            preset_name(Vec3::new(0.0, -9.81, 0.0)),
            Some("Earth (9.81 m/s²)")
        );
        assert_eq!(preset_name(Vec3::ZERO), Some("Zero G"));
        assert_eq!(preset_name(Vec3::new(1.0, -9.81, 0.0)), None);
    }
}
