//! Spark bindings of the retained UI (`ui.*` functions taking UI entities), the UI event hooks,
//! and the immediate-mode helpers `ui.image`, `ui.text_font` and `ui.button`.
//!
//! Setters change the components directly (no `on_ui_*` events: those report what the *player*
//! did, so a script reacting to `on_ui_value_changed` by setting the value cannot loop).
//! Every argument is validated: entities must be alive and carry the right component, floats
//! must be finite, asset paths must be valid project paths.

use ember_core::assets::normalize_path;
use ember_core::glam::{Vec2, Vec3, Vec4};
use ember_core::input::MouseButton;
use ember_core::ui::{
    MAX_DROPDOWN_OPTIONS, UiCanvas, UiDropdown, UiHAlign, UiImage, UiRect, UiScrollView, UiSlider,
    UiText, UiTextField, UiToggle,
};
use ember_core::world::Uid;
use ember_core::{EntityId, World};
use spark::{HostRegistry, Type, Value};

use crate::bindings::{
    R, alive, boolean, color4, ent_value, entity, finite_f32, float, int, push_ui, string, unit,
    vec2, vec3,
};
use crate::hud::{MAX_UI_TEXT, UiCommand, UiMesh, UiVertex};
use crate::state::GameState;
use crate::ui::layout::Rect2;
use crate::ui::text::TextStyle;
use crate::ui::text_edit::MAX_FIELD_CHARS;

/// `on_ui_click(e: entity)`: a button or toggle was clicked (or submitted from the keyboard).
pub const CLICK_HOOK: &str = "on_ui_click";
/// `on_ui_hover(e: entity, entered: bool)`.
pub const HOVER_HOOK: &str = "on_ui_hover";
/// `on_ui_value_changed(e: entity, value: float)`: a slider moved or a toggle flipped (1/0).
pub const VALUE_CHANGED_HOOK: &str = "on_ui_value_changed";
/// `on_ui_text_changed(e: entity, text: str)`: a text field was edited.
pub const TEXT_CHANGED_HOOK: &str = "on_ui_text_changed";
/// `on_ui_submit(e: entity, text: str)`: Enter in a text field.
pub const SUBMIT_HOOK: &str = "on_ui_submit";
/// `on_ui_focus(e: entity, focused: bool)`.
pub const FOCUS_HOOK: &str = "on_ui_focus";
/// `on_ui_cancel(e: entity)`: Escape while a widget has focus.
pub const CANCEL_HOOK: &str = "on_ui_cancel";
/// `on_ui_selection_changed(e: entity, index: int, text: str)`: the player picked another
/// option of a dropdown (`-1` and `""` when a script cleared it).
pub const SELECTION_CHANGED_HOOK: &str = "on_ui_selection_changed";

macro_rules! reg {
    ($e:expr) => {
        $e.map_err(|e| e.to_string())?
    };
}

fn ui_entity(s: &GameState, a: &[Value], i: usize) -> Result<EntityId, String> {
    let e = entity(a, i)?;
    alive(s, e)?;
    Ok(e)
}

fn missing(e: EntityId, what: &str) -> String {
    format!("entity {e} has no {what}")
}

fn edit<T: Send + Sync + 'static>(
    world: &mut World,
    e: EntityId,
    what: &str,
    f: impl FnOnce(&mut T) -> Result<(), String>,
) -> R {
    let mut c = world.get_mut::<T>(e).ok_or_else(|| missing(e, what))?;
    f(&mut c)?;
    unit()
}

fn unit_range(v: f64, what: &str) -> Result<f32, String> {
    Ok(finite_f32(v, what)?.clamp(0.0, 1.0))
}

fn asset_path(p: &str) -> Result<String, String> {
    if p.is_empty() {
        return Ok(String::new());
    }
    normalize_path(p).map_err(|e| format!("invalid asset path `{p}`: {e}"))
}

fn bounded_text(t: &str) -> String {
    crate::ui::text::bounded(t).to_string()
}

/// Turns other toggles of `e`'s radio group off (same group name, same canvas).
fn clear_radio_group(s: &mut GameState, e: EntityId) {
    let Some(group) = s.world.get::<UiToggle>(e).map(|t| t.group.clone()) else {
        return;
    };
    if group.is_empty() {
        return;
    }
    let canvas = canvas_of(&s.world, e);
    let others: Vec<EntityId> = s
        .world
        .ecs()
        .query::<(&Uid, &UiToggle)>()
        .iter()
        .filter(|(u, t)| u.0 != e && t.group == group)
        .map(|(u, _)| u.0)
        .collect();
    for o in others {
        if canvas_of(&s.world, o) == canvas
            && let Some(mut t) = s.world.get_mut::<UiToggle>(o)
        {
            t.is_on = false;
        }
    }
}

/// The canvas entity above `e` (itself if it is one).
pub fn canvas_of(world: &World, e: EntityId) -> Option<EntityId> {
    let mut cur = Some(e);
    let mut guard = 0;
    let mut found = None;
    while let Some(c) = cur {
        if world.has::<UiCanvas>(c) {
            found = Some(c);
        }
        guard += 1;
        if guard > 1024 {
            break;
        }
        cur = world.parent(c);
    }
    found
}

/// Registers the UI hooks and functions.
pub fn register(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.hook(CLICK_HOOK, &[Type::Entity]));
    reg!(r.hook(HOVER_HOOK, &[Type::Entity, Type::Bool]));
    reg!(r.hook(VALUE_CHANGED_HOOK, &[Type::Entity, Type::Float]));
    reg!(r.hook(TEXT_CHANGED_HOOK, &[Type::Entity, Type::Str]));
    reg!(r.hook(SUBMIT_HOOK, &[Type::Entity, Type::Str]));
    reg!(r.hook(FOCUS_HOOK, &[Type::Entity, Type::Bool]));
    reg!(r.hook(CANCEL_HOOK, &[Type::Entity]));
    reg!(r.hook(
        SELECTION_CHANGED_HOOK,
        &[Type::Entity, Type::Int, Type::Str]
    ));
    register_state(r)?;
    register_content(r)?;
    register_widgets(r)?;
    register_rects(r)?;
    register_immediate(r)?;
    Ok(())
}

fn register_state(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "ui",
        "pointer_over_ui",
        &[],
        Type::Bool,
        |s: &mut GameState, _a: &[Value]| { Ok(Value::Bool(s.ui_system.pointer_over_ui())) }
    ));
    reg!(r.function(
        "ui",
        "focus",
        &[Type::Entity],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            s.ui_system.set_focus(&s.world, Some(e))?;
            unit()
        }
    ));
    reg!(r.function(
        "ui",
        "clear_focus",
        &[],
        Type::Unit,
        |s: &mut GameState, _a: &[Value]| {
            s.ui_system.set_focus(&s.world, None)?;
            unit()
        }
    ));
    reg!(r.function(
        "ui",
        "focused",
        &[],
        Type::Entity,
        |s: &mut GameState, _a: &[Value]| {
            Ok(ent_value(
                s.ui_system.focused().unwrap_or(EntityId::INVALID),
            ))
        }
    ));
    reg!(r.function(
        "ui",
        "clicked",
        &[Type::Entity],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let e = entity(a, 0)?;
            Ok(Value::Bool(s.ui_system.clicked(e)))
        }
    ));
    reg!(r.function(
        "ui",
        "hovered",
        &[Type::Entity],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let e = entity(a, 0)?;
            Ok(Value::Bool(s.ui_system.hovered() == Some(e)))
        }
    ));
    reg!(r.function(
        "ui",
        "pressed",
        &[Type::Entity],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let e = entity(a, 0)?;
            Ok(Value::Bool(s.ui_system.pressed() == Some(e)))
        }
    ));
    Ok(())
}

fn register_content(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "ui",
        "get_text",
        &[Type::Entity],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            if let Some(f) = s.world.get::<UiTextField>(e) {
                return Ok(Value::str(&f.text));
            }
            let t = s
                .world
                .get::<UiText>(e)
                .ok_or_else(|| missing(e, "ui_text or ui_text_field"))?;
            Ok(Value::str(&t.text))
        }
    ));
    reg!(r.function(
        "ui",
        "set_text",
        &[Type::Entity, Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let text = bounded_text(string(a, 1)?);
            if let Some(mut f) = s.world.get_mut::<UiTextField>(e) {
                let max = if f.max_length == 0 {
                    MAX_FIELD_CHARS
                } else {
                    (f.max_length as usize).min(MAX_FIELD_CHARS)
                };
                f.text = text.chars().filter(|c| !c.is_control()).take(max).collect();
                return unit();
            }
            edit::<UiText>(&mut s.world, e, "ui_text or ui_text_field", |t| {
                t.text = text;
                Ok(())
            })
        }
    ));
    reg!(r.function(
        "ui",
        "get_color",
        &[Type::Entity],
        Type::Vec3,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let c = graphic_color(&s.world, e)?;
            Ok(Value::Vec3(c.truncate()))
        }
    ));
    reg!(r.function(
        "ui",
        "set_color",
        &[Type::Entity, Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let c = crate::bindings::finite3(vec3(a, 1)?, "color")?;
            set_graphic_color(&mut s.world, e, |old| c.extend(old.w))
        }
    ));
    reg!(r.function(
        "ui",
        "get_alpha",
        &[Type::Entity],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            Ok(Value::Float(f64::from(graphic_color(&s.world, e)?.w)))
        }
    ));
    reg!(r.function(
        "ui",
        "set_alpha",
        &[Type::Entity, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let alpha = unit_range(float(a, 1)?, "alpha")?;
            set_graphic_color(&mut s.world, e, |old| old.truncate().extend(alpha))
        }
    ));
    reg!(r.function(
        "ui",
        "get_image",
        &[Type::Entity],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let i = s
                .world
                .get::<UiImage>(e)
                .ok_or_else(|| missing(e, "ui_image"))?;
            Ok(Value::str(&i.image))
        }
    ));
    reg!(r.function(
        "ui",
        "set_image",
        &[Type::Entity, Type::Str],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let path = asset_path(string(a, 1)?)?;
            edit::<UiImage>(&mut s.world, e, "ui_image", |i| {
                i.image = path;
                Ok(())
            })
        }
    ));
    reg!(r.function(
        "ui",
        "get_fill",
        &[Type::Entity],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let i = s
                .world
                .get::<UiImage>(e)
                .ok_or_else(|| missing(e, "ui_image"))?;
            Ok(Value::Float(f64::from(i.fill_amount)))
        }
    ));
    reg!(r.function(
        "ui",
        "set_fill",
        &[Type::Entity, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let v = unit_range(float(a, 1)?, "fill amount")?;
            edit::<UiImage>(&mut s.world, e, "ui_image", |i| {
                i.fill_amount = v;
                Ok(())
            })
        }
    ));
    Ok(())
}

/// Color of an element's image, or of its text when it has no image.
fn graphic_color(world: &World, e: EntityId) -> Result<Vec4, String> {
    if let Some(i) = world.get::<UiImage>(e) {
        return Ok(i.color);
    }
    world
        .get::<UiText>(e)
        .map(|t| t.color)
        .ok_or_else(|| missing(e, "ui_image or ui_text"))
}

fn set_graphic_color(world: &mut World, e: EntityId, f: impl FnOnce(Vec4) -> Vec4) -> R {
    if let Some(mut i) = world.get_mut::<UiImage>(e) {
        i.color = f(i.color);
        return unit();
    }
    edit::<UiText>(world, e, "ui_image or ui_text", |t| {
        t.color = f(t.color);
        Ok(())
    })
}

/// The dropdown bindings: selection, options and the open list.
fn register_dropdown(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "ui",
        "get_selected",
        &[Type::Entity],
        Type::Int,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let d = s
                .world
                .get::<UiDropdown>(e)
                .ok_or_else(|| missing(e, "ui_dropdown"))?;
            let valid = d.selected_text().is_some();
            Ok(Value::Int(if valid { i64::from(d.value) } else { -1 }))
        }
    ));
    reg!(r.function(
        "ui",
        "set_selected",
        &[Type::Entity, Type::Int],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let i = int(a, 1)?;
            edit::<UiDropdown>(&mut s.world, e, "ui_dropdown", |d| {
                if i < -1 || i >= d.options.len() as i64 {
                    return Err(format!(
                        "option {i} is out of range (the dropdown has {} options; -1 clears)",
                        d.options.len()
                    ));
                }
                d.value = i as i32;
                Ok(())
            })
        }
    ));
    reg!(r.function(
        "ui",
        "selected_text",
        &[Type::Entity],
        Type::Str,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let d = s
                .world
                .get::<UiDropdown>(e)
                .ok_or_else(|| missing(e, "ui_dropdown"))?;
            Ok(Value::str(d.selected_text().unwrap_or("")))
        }
    ));
    reg!(r.function(
        "ui",
        "get_options",
        &[Type::Entity],
        Type::Array(Box::new(Type::Str)),
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let d = s
                .world
                .get::<UiDropdown>(e)
                .ok_or_else(|| missing(e, "ui_dropdown"))?;
            Ok(Value::array(
                d.options.iter().map(|o| Value::str(o)).collect(),
            ))
        }
    ));
    reg!(r.function(
        "ui",
        "set_options",
        &[Type::Entity, Type::Array(Box::new(Type::Str))],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let list = a
                .get(1)
                .and_then(Value::as_array)
                .ok_or("argument 1 must be a [str]")?;
            let list = list
                .try_borrow()
                .map_err(|_| "the option array is in use".to_string())?;
            if list.len() > MAX_DROPDOWN_OPTIONS {
                return Err(format!(
                    "a dropdown holds at most {MAX_DROPDOWN_OPTIONS} options, got {}",
                    list.len()
                ));
            }
            let mut options = Vec::with_capacity(list.len());
            for (i, v) in list.iter().enumerate() {
                let o = v
                    .as_str()
                    .ok_or_else(|| format!("option {i} is not a str"))?;
                options.push(crate::ui::text::bounded(o).to_string());
            }
            drop(list);
            edit::<UiDropdown>(&mut s.world, e, "ui_dropdown", |d| {
                // The selection survives when its index still exists.
                if d.value >= options.len() as i32 {
                    d.value = -1;
                }
                d.options = options;
                Ok(())
            })
        }
    ));
    reg!(r.function(
        "ui",
        "get_option_icons",
        &[Type::Entity],
        Type::Array(Box::new(Type::Str)),
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let d = s
                .world
                .get::<UiDropdown>(e)
                .ok_or_else(|| missing(e, "ui_dropdown"))?;
            Ok(Value::array(
                d.option_icons.iter().map(|o| Value::str(o)).collect(),
            ))
        }
    ));
    reg!(r.function(
        "ui",
        "set_option_icons",
        &[Type::Entity, Type::Array(Box::new(Type::Str))],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let list = a
                .get(1)
                .and_then(Value::as_array)
                .ok_or("argument 1 must be a [str]")?;
            let list = list
                .try_borrow()
                .map_err(|_| "the icon array is in use".to_string())?;
            if list.len() > MAX_DROPDOWN_OPTIONS {
                return Err(format!(
                    "a dropdown holds at most {MAX_DROPDOWN_OPTIONS} icons, got {}",
                    list.len()
                ));
            }
            let mut icons = Vec::with_capacity(list.len());
            for (i, v) in list.iter().enumerate() {
                let p = v.as_str().ok_or_else(|| format!("icon {i} is not a str"))?;
                icons.push(asset_path(p)?);
            }
            drop(list);
            edit::<UiDropdown>(&mut s.world, e, "ui_dropdown", |d| {
                d.option_icons = icons;
                Ok(())
            })
        }
    ));
    reg!(r.function(
        "ui",
        "is_open",
        &[Type::Entity],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            if !s.world.has::<UiDropdown>(e) {
                return Err(missing(e, "ui_dropdown"));
            }
            Ok(Value::Bool(s.ui_system.open_dropdown() == Some(e)))
        }
    ));
    reg!(r.function(
        "ui",
        "set_open",
        &[Type::Entity, Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let open = boolean(a, 1)?;
            s.ui_system.set_dropdown_open(&s.world, e, open)?;
            unit()
        }
    ));
    Ok(())
}

fn register_widgets(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "ui",
        "get_value",
        &[Type::Entity],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let v = s
                .world
                .get::<UiSlider>(e)
                .ok_or_else(|| missing(e, "ui_slider"))?;
            Ok(Value::Float(f64::from(v.value)))
        }
    ));
    reg!(r.function(
        "ui",
        "set_value",
        &[Type::Entity, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let v = finite_f32(float(a, 1)?, "slider value")?;
            edit::<UiSlider>(&mut s.world, e, "ui_slider", |sl| {
                sl.value = crate::ui::quantize_slider(v, sl.min, sl.max, sl.step);
                Ok(())
            })
        }
    ));
    reg!(r.function(
        "ui",
        "is_on",
        &[Type::Entity],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let t = s
                .world
                .get::<UiToggle>(e)
                .ok_or_else(|| missing(e, "ui_toggle"))?;
            Ok(Value::Bool(t.is_on))
        }
    ));
    reg!(r.function(
        "ui",
        "set_on",
        &[Type::Entity, Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let on = boolean(a, 1)?;
            edit::<UiToggle>(&mut s.world, e, "ui_toggle", |t| {
                t.is_on = on;
                Ok(())
            })?;
            if on {
                clear_radio_group(s, e);
            }
            unit()
        }
    ));
    reg!(r.function(
        "ui",
        "is_interactable",
        &[Type::Entity],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            crate::ui::widget_interactable(&s.world, e)
                .map(Value::Bool)
                .ok_or_else(|| missing(e, "button, toggle, slider, text field or dropdown"))
        }
    ));
    reg!(r.function(
        "ui",
        "set_interactable",
        &[Type::Entity, Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let on = boolean(a, 1)?;
            let w = &mut s.world;
            if let Some(mut b) = w.get_mut::<ember_core::ui::UiButton>(e) {
                b.interactable = on;
            } else if let Some(mut t) = w.get_mut::<UiToggle>(e) {
                t.interactable = on;
            } else if let Some(mut sl) = w.get_mut::<UiSlider>(e) {
                sl.interactable = on;
            } else if let Some(mut f) = w.get_mut::<UiTextField>(e) {
                f.interactable = on;
            } else if let Some(mut d) = w.get_mut::<UiDropdown>(e) {
                d.interactable = on;
            } else {
                return Err(missing(e, "button, toggle, slider, text field or dropdown"));
            }
            unit()
        }
    ));
    register_dropdown(r)?;
    reg!(r.function(
        "ui",
        "get_scroll",
        &[Type::Entity],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let v = s
                .world
                .get::<UiScrollView>(e)
                .ok_or_else(|| missing(e, "ui_scroll_view"))?;
            Ok(Value::Vec2(v.offset))
        }
    ));
    reg!(r.function(
        "ui",
        "set_scroll",
        &[Type::Entity, Type::Vec2],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let offset = vec2(a, 1)?.max(Vec2::ZERO);
            let max = s
                .ui_system
                .layout()
                .and_then(|l| l.scroll.get(&e))
                .map(|i| i.max);
            edit::<UiScrollView>(&mut s.world, e, "ui_scroll_view", |v| {
                v.offset = match max {
                    Some(m) => offset.min(m),
                    None => offset,
                };
                Ok(())
            })
        }
    ));
    Ok(())
}

fn register_rects(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "ui",
        "is_visible",
        &[Type::Entity],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let rect = s
                .world
                .get::<UiRect>(e)
                .ok_or_else(|| missing(e, "ui_rect"))?;
            Ok(Value::Bool(rect.visible))
        }
    ));
    reg!(r.function(
        "ui",
        "set_visible",
        &[Type::Entity, Type::Bool],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let v = boolean(a, 1)?;
            edit::<UiRect>(&mut s.world, e, "ui_rect", |r| {
                r.visible = v;
                Ok(())
            })
        }
    ));
    reg!(r.function(
        "ui",
        "get_position",
        &[Type::Entity],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let rect = s
                .world
                .get::<UiRect>(e)
                .ok_or_else(|| missing(e, "ui_rect"))?;
            Ok(Value::Vec2(rect.position))
        }
    ));
    reg!(r.function(
        "ui",
        "set_position",
        &[Type::Entity, Type::Vec2],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let p = vec2(a, 1)?;
            edit::<UiRect>(&mut s.world, e, "ui_rect", |r| {
                r.position = p;
                Ok(())
            })
        }
    ));
    reg!(r.function(
        "ui",
        "get_size",
        &[Type::Entity],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let rect = s
                .world
                .get::<UiRect>(e)
                .ok_or_else(|| missing(e, "ui_rect"))?;
            Ok(Value::Vec2(rect.size))
        }
    ));
    reg!(r.function(
        "ui",
        "set_size",
        &[Type::Entity, Type::Vec2],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let v = vec2(a, 1)?;
            edit::<UiRect>(&mut s.world, e, "ui_rect", |r| {
                r.size = v;
                Ok(())
            })
        }
    ));
    reg!(r.function(
        "ui",
        "rect_position",
        &[Type::Entity],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            Ok(Value::Vec2(screen_rect(s, e).min))
        }
    ));
    reg!(r.function(
        "ui",
        "rect_size",
        &[Type::Entity],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            Ok(Value::Vec2(screen_rect(s, e).size()))
        }
    ));
    reg!(r.function(
        "ui",
        "screen_to_canvas",
        &[Type::Entity, Type::Vec2],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let p = vec2(a, 1)?;
            let map = canvas_map(s, e)?;
            map.from_screen(p)
                .map(Value::Vec2)
                .ok_or_else(|| "the point does not hit the canvas plane".to_string())
        }
    ));
    reg!(r.function(
        "ui",
        "canvas_to_screen",
        &[Type::Entity, Type::Vec2],
        Type::Vec2,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let p = vec2(a, 1)?;
            let map = canvas_map(s, e)?;
            Ok(Value::Vec2(map.to_screen(p).unwrap_or(Vec2::splat(-1.0))))
        }
    ));
    reg!(r.function(
        "ui",
        "canvas_scale",
        &[Type::Entity],
        Type::Float,
        |s: &mut GameState, a: &[Value]| {
            let e = ui_entity(s, a, 0)?;
            let c =
                canvas_of(&s.world, e).ok_or_else(|| format!("entity {e} is not on a canvas"))?;
            let laid_out = s
                .ui_system
                .layout()
                .and_then(|l| l.canvases.iter().find(|ci| ci.entity == c))
                .map(|ci| ci.scale);
            let scale = match (laid_out, canvas_map(s, e)?) {
                (Some(scale), _) => scale,
                (None, crate::ui::layout::CanvasMap::Screen { scale }) => scale,
                (None, crate::ui::layout::CanvasMap::World(_)) => 1.0,
            };
            Ok(Value::Float(f64::from(scale)))
        }
    ));
    Ok(())
}

/// The on-screen bounding rect of a laid-out element (zero before its first layout).
fn screen_rect(s: &GameState, e: EntityId) -> Rect2 {
    s.ui_system
        .layout()
        .and_then(|l| l.index_of(e).map(|i| l.screen_rect(i)))
        .unwrap_or_default()
}

fn canvas_map(s: &GameState, e: EntityId) -> Result<crate::ui::layout::CanvasMap, String> {
    let c = canvas_of(&s.world, e).ok_or_else(|| format!("entity {e} is not on a canvas"))?;
    if let Some(info) = s
        .ui_system
        .layout()
        .and_then(|l| l.canvases.iter().find(|ci| ci.entity == c))
    {
        return Ok(info.map);
    }
    // Not laid out yet (first frame): screen canvases can still be computed.
    let canvas = s
        .world
        .get::<UiCanvas>(c)
        .map(|c| (*c).clone())
        .unwrap_or_default();
    if canvas.render_mode == ember_core::ui::UiRenderMode::WorldSpace {
        return Err(format!(
            "world-space canvas {c} is not on screen (behind the camera or not laid out yet)"
        ));
    }
    let scale = crate::ui::layout::canvas_scale(&canvas, s.screen_size, s.scale_factor);
    Ok(crate::ui::layout::CanvasMap::Screen { scale })
}

fn quad_mesh(
    pos: Vec2,
    size: Vec2,
    color: Vec4,
    texture: Option<crate::ui::image::UiTexture>,
) -> UiMesh {
    let r = Rect2::from_min_size(pos, size);
    let uv = Rect2::from_min_size(Vec2::ZERO, Vec2::ONE).corners();
    let vertices = r
        .corners()
        .iter()
        .zip(uv)
        .map(|(p, uv)| UiVertex { pos: *p, uv, color })
        .collect();
    UiMesh {
        vertices,
        indices: vec![0, 1, 2, 0, 2, 3],
        texture,
        clip: None,
        clip_shape: None,
    }
}

fn register_immediate(r: &mut HostRegistry<GameState>) -> Result<(), String> {
    reg!(r.function(
        "ui",
        "image",
        &[Type::Str, Type::Vec2, Type::Vec2, Type::Vec3, Type::Float],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let path = asset_path(string(a, 0)?)?;
            let pos = vec2(a, 1)?;
            let size = vec2(a, 2)?;
            let alpha = finite_f32(float(a, 4)?, "alpha")?.clamp(0.0, 1.0);
            let color = color4(a, 3, alpha)?;
            let assets = s.assets.clone();
            let tex = s.ui_system.resources.images.get(assets.as_ref(), &path);
            for e in s.ui_system.resources.take_errors() {
                s.log.warn("ui", e);
            }
            let tex = tex.ok_or_else(|| format!("cannot load image `{path}` (see the log)"))?;
            let mut cmds = std::mem::take(&mut s.ui);
            crate::hud::push_mesh(&mut cmds, quad_mesh(pos, size, color, Some(tex)));
            s.ui = cmds;
            unit()
        }
    ));
    reg!(r.function(
        "ui",
        "text_font",
        &[Type::Str, Type::Str, Type::Vec2, Type::Float, Type::Vec3],
        Type::Unit,
        |s: &mut GameState, a: &[Value]| {
            let mut text = string(a, 0)?.to_string();
            if text.len() > MAX_UI_TEXT {
                let mut cut = MAX_UI_TEXT;
                while !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.truncate(cut);
            }
            let font_path = asset_path(string(a, 1)?)?;
            let pos = vec2(a, 2)?;
            let size = finite_f32(float(a, 3)?, "size")?.clamp(1.0, 512.0);
            let color = color4(a, 4, 1.0)?;
            let assets = s.assets.clone();
            let font = s.ui_system.resources.fonts.get(assets.as_ref(), &font_path);
            for e in s.ui_system.resources.take_errors() {
                s.log.warn("ui", e);
            }
            if !font_path.is_empty() && font.is_none() {
                return Err(format!("cannot load font `{font_path}` (see the log)"));
            }
            let mut style = TextStyle::plain(&text, size, color);
            style.font = font;
            if crate::ui::bidi::needs_bidi(&style) {
                // Right-to-left text in its visual order (egui draws runs as given).
                style = s.ui_system.resources.measurer.visual(&style);
                s.ui_system.resources.measurer.finish();
            }
            push_ui(
                s,
                UiCommand::TextBox(Box::new(crate::ui::draw::immediate_text(style, pos))),
            )
        }
    ));
    reg!(r.function(
        "ui",
        "button",
        &[Type::Str, Type::Str, Type::Vec2, Type::Vec2],
        Type::Bool,
        |s: &mut GameState, a: &[Value]| {
            let id = string(a, 0)?.to_string();
            if id.is_empty() || id.len() > 256 {
                return Err("button id must be 1 to 256 bytes".to_string());
            }
            let label = string(a, 1)?.to_string();
            let pos = vec2(a, 2)?;
            let size = vec2(a, 3)?.max(Vec2::ZERO);
            let clicked = immediate_button(s, &id, &label, pos, size);
            Ok(Value::Bool(clicked))
        }
    ));
    Ok(())
}

/// The immediate-mode button: draws itself and returns whether it was clicked this frame.
fn immediate_button(s: &mut GameState, id: &str, label: &str, pos: Vec2, size: Vec2) -> bool {
    let rect = Rect2::from_min_size(pos, size);
    let mouse = s.input.mouse_position();
    // Retained UI drawn above the HUD (non-negative sort order) covers immediate buttons.
    let covered = s.ui_system.layout().is_some_and(|l| {
        l.hit_test(mouse, |n| {
            n.blocks_raycasts && l.canvases[n.canvas].sort_order >= 0
        })
        .is_some_and(|i| {
            let e = l.nodes[i].entity;
            s.world
                .get::<UiImage>(e)
                .is_some_and(|im| im.raycast_target)
                || crate::ui::is_widget(&s.world, e)
        })
    });
    let hovered = !s.cursor_locked && !covered && rect.contains(mouse);
    let ui = &mut s.ui_system;
    if hovered {
        ui.immediate_hover();
    }
    ui.immediate_rect(rect);
    let input = &s.input;
    if hovered && input.mouse_pressed(MouseButton::Left) {
        ui.immediate_press(id);
    }
    let held = ui.immediate_pressed() == Some(id);
    let clicked = held && hovered && input.mouse_released(MouseButton::Left);
    let base = Vec3::new(0.18, 0.2, 0.25);
    let color = if held && hovered {
        base * 0.7
    } else if hovered {
        base * 1.5
    } else {
        base
    };
    let _ = push_ui(
        s,
        UiCommand::Rect {
            pos,
            size,
            color: color.extend(0.92),
        },
    );
    let text_size = (size.y * 0.5).clamp(8.0, 64.0);
    let mut style = TextStyle::plain(label, text_size, Vec4::ONE);
    style.align = UiHAlign::Center;
    let tb = crate::hud::UiTextBox {
        style,
        origin: pos,
        size,
        angle: 0.0,
        valign: ember_core::ui::UiVAlign::Middle,
        scroll_x: 0.0,
        outline: None,
        shadow: None,
        clip: Some(rect),
        clip_shape: None,
    };
    let _ = push_ui(s, UiCommand::TextBox(Box::new(tb)));
    clicked
}
