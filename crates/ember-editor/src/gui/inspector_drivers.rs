//! The Animator's "Drive parameters" section: graph parameters set from how the object
//! moves, without a script (see [`ember_runtime::anim_drivers`]).
//!
//! A tester building a locomotion graph had to write a script to feed `speed` before the
//! fox would walk; Unreal's animation blueprints read the character's velocity themselves.
//! Each row here maps a graph parameter to a measurement (horizontal speed, vertical
//! speed, grounded, turn rate, forward and sideways speed) with a scale and a smoothing
//! time. The parameter list comes from the animator's graph (re-read when the file
//! changes); a driver of a parameter the graph lacks is flagged. While the game runs, each
//! row shows the live value.

use egui::{RichText, Ui};
use ember_runtime::core::anim_graph::{AnimGraph, ParamKind};
use ember_runtime::core::animation::{MAX_DRIVER_SMOOTHING, MAX_DRIVERS};
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::{Animator, DriverSource, EntityId, ParamDriver};

use super::icons;
use super::theme::PALETTE;
use super::widgets::{self, row_with_tip};
use crate::core::EditorCore;

/// The parameters of graph `path` that a driver can set (floats, ints, bools), read again
/// only when the file changes (kept in egui memory).
fn graph_parameters(u: &Ui, core: &EditorCore, path: &str) -> Vec<(String, ParamKind)> {
    type Cached = (
        String,
        Option<std::time::SystemTime>,
        Vec<(String, ParamKind)>,
    );
    let key = u.make_persistent_id(("animator_driver_params", path));
    let modified = core.assets.modified(path);
    if let Some((p, m, params)) = u.data(|d| d.get_temp::<Cached>(key))
        && p == path
        && m == modified
    {
        return params;
    }
    let params: Vec<(String, ParamKind)> = core
        .read_anim_graph(path)
        .map(|g: AnimGraph| {
            g.parameters
                .into_iter()
                .filter(|p| p.kind != ParamKind::Trigger)
                .map(|p| (p.name, p.kind))
                .collect()
        })
        .unwrap_or_default();
    u.data_mut(|d| d.insert_temp(key, (path.to_string(), modified, params.clone())));
    params
}

/// The driver a new row starts with: the source's usual parameter when the graph has it
/// and nothing drives it yet, else the first undriven parameter.
pub fn new_driver(
    source: DriverSource,
    params: &[(String, ParamKind)],
    drivers: &[ParamDriver],
) -> ParamDriver {
    let free = |n: &str| !drivers.iter().any(|d| d.parameter == n);
    let suggested = source.suggested_parameter();
    let parameter = if params.iter().any(|(n, _)| n == suggested) && free(suggested) {
        suggested.to_string()
    } else {
        params
            .iter()
            .map(|(n, _)| n.clone())
            .find(|n| free(n))
            .unwrap_or_else(|| suggested.to_string())
    };
    ParamDriver::new(parameter, source)
}

/// Draws the section. Returns whether the animator changed.
pub fn drivers_section(u: &mut Ui, core: &EditorCore, id: EntityId, a: &mut Animator) -> bool {
    let params = if a.graph.is_empty() {
        Vec::new()
    } else {
        graph_parameters(u, core, &a.graph)
    };
    let live = if core.is_playing() {
        core.anim_graph_state(id).ok()
    } else {
        None
    };
    let mut changed = false;
    let title = if a.drivers.is_empty() {
        format!("{}  Drive parameters", icons::GAUGE)
    } else {
        format!("{}  Drive parameters ({})", icons::GAUGE, a.drivers.len())
    };
    egui::CollapsingHeader::new(RichText::new(title).color(PALETTE.text_dim))
        .id_salt(("animator_drivers", id.0))
        .default_open(!a.drivers.is_empty())
        .show(u, |u| {
            widgets::hint(
                u,
                "Set graph parameters from how this object moves, every frame, without a script (scripts can still set the others).",
            );
            let mut remove = None;
            for (i, d) in a.drivers.iter_mut().enumerate() {
                u.push_id(("driver", i), |u| {
                    let known = params.iter().any(|(n, _)| *n == d.parameter);
                    row_with_tip(
                        u,
                        "Parameter",
                        Some("The graph parameter this driver sets every frame"),
                        |u| {
                            u.horizontal(|u| {
                                let text = if known {
                                    RichText::new(&d.parameter)
                                } else {
                                    RichText::new(format!("{}  {}", icons::WARNING, d.parameter))
                                        .color(PALETTE.warning)
                                };
                                egui::ComboBox::from_id_salt("param")
                                    .selected_text(text)
                                    .width((u.available_width() - 34.0).max(60.0))
                                    .show_ui(u, |u| {
                                        for (n, _) in &params {
                                            if u.selectable_label(d.parameter == *n, n).clicked() {
                                                d.parameter = n.clone();
                                                changed = true;
                                            }
                                        }
                                    })
                                    .response
                                    .on_hover_text(if known {
                                        "The graph parameter this driver sets"
                                    } else {
                                        "The graph has no such parameter (add it in the graph editor, or pick another)"
                                    });
                                if widgets::icon_button(u, icons::X, "Remove this driver").clicked() {
                                    remove = Some(i);
                                }
                            });
                        },
                    );
                    row_with_tip(
                        u,
                        "From",
                        Some(
                            "What is measured, from the object's movement between frames: works for character controllers, physics bodies, navigation agents, scripts and root motion alike",
                        ),
                        |u| {
                            egui::ComboBox::from_id_salt("source")
                                .selected_text(d.source.label())
                                .width((u.available_width() - 8.0).max(60.0))
                                .show_ui(u, |u| {
                                    for s in DriverSource::ALL {
                                        if u.selectable_label(d.source == s, s.label()).clicked()
                                            && d.source != s
                                        {
                                            d.source = s;
                                            if s == DriverSource::Grounded {
                                                d.smoothing = 0.0;
                                            }
                                            changed = true;
                                        }
                                    }
                                });
                        },
                    );
                    if d.source != DriverSource::Grounded {
                        row_with_tip(
                            u,
                            "Scale",
                            Some("Multiplies the measured value (−1 for a model that faces backwards, 3.6 for km/h)"),
                            |u| {
                                changed |= widgets::drag_f32(u, &mut d.scale, 0.01, -1000.0..=1000.0)
                                    .changed();
                            },
                        );
                        row_with_tip(
                            u,
                            "Smoothing",
                            Some("Seconds to follow a change (0: none); hides the jitter of physics movement so blends do not flicker"),
                            |u| {
                                changed |= u
                                    .add(
                                        egui::DragValue::new(&mut d.smoothing)
                                            .range(0.0..=MAX_DRIVER_SMOOTHING)
                                            .speed(0.005)
                                            .suffix(" s")
                                            .max_decimals(3),
                                    )
                                    .changed();
                            },
                        );
                    }
                    if let Some(v) = live.as_ref().and_then(|s| {
                        s.parameters.iter().find(|p| p.name == d.parameter).map(|p| p.value)
                    }) {
                        widgets::row(u, "Now", |u| {
                            u.label(
                                RichText::new(format!("{v:.2} {}", d.source.unit()))
                                    .color(PALETTE.accent),
                            );
                        });
                    }
                    u.separator();
                });
            }
            if let Some(i) = remove {
                a.drivers.remove(i);
                changed = true;
            }
            if a.drivers.len() < MAX_DRIVERS {
                u.menu_button(format!("{}  Add driver", icons::PLUS), |m| {
                    for s in DriverSource::ALL {
                        let hint = match s {
                            DriverSource::HorizontalSpeed => "Speed over the ground: walk/run blend spaces",
                            DriverSource::Speed => "Speed in any direction (swimming, flying)",
                            DriverSource::VerticalSpeed => "Up/down velocity: jump and fall states",
                            DriverSource::ForwardSpeed => "Velocity along the object's facing: forward/back blends",
                            DriverSource::RightSpeed => "Sideways velocity: strafing blend spaces",
                            DriverSource::TurnRate => "Degrees per second of turning: turn-in-place, leaning",
                            DriverSource::Grounded => "1 on the ground, 0 in the air",
                        };
                        if m.button(s.label()).on_hover_text(hint).clicked() {
                            a.drivers.push(new_driver(s, &params, &a.drivers));
                            changed = true;
                            m.close();
                        }
                    }
                });
            }
        });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_drivers_pick_a_sensible_parameter() {
        let params = vec![
            ("speed".to_string(), ParamKind::Float),
            ("grounded".to_string(), ParamKind::Bool),
            ("lean".to_string(), ParamKind::Float),
        ];
        let d = new_driver(DriverSource::HorizontalSpeed, &params, &[]);
        assert_eq!(d.parameter, "speed");
        assert_eq!(
            new_driver(DriverSource::Grounded, &params, &[]).parameter,
            "grounded"
        );
        assert_eq!(
            new_driver(DriverSource::Grounded, &params, &[]).smoothing,
            0.0
        );
        // speed is driven already: the next free one.
        let taken = [d];
        assert_eq!(
            new_driver(DriverSource::Speed, &params, &taken).parameter,
            "grounded"
        );
        assert_eq!(
            new_driver(DriverSource::TurnRate, &[], &[]).parameter,
            "turn_rate"
        );
    }
}
