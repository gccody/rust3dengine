//! Generic property editing driven by the components' JSON form, plus the
//! asset and entity reference pickers shared by every inspector.
//!
//! Hand-written inspectors give the best experience for the core
//! components, but every component (including ones added later) must be
//! editable without editor changes. The JSON reflection that already powers
//! scene files and the RPC server gives us the structure; this module turns
//! it into aligned property rows with sensible widgets (vectors, colours,
//! enums, asset paths, nested sections).

use egui::{Color32, CornerRadius, RichText, Sense, Stroke, Ui};
use ember_runtime::core::EntityId;
use ember_runtime::core::glam::{Vec3, Vec4};
use serde_json::Value;

use super::field_hints::{self, FieldHint};
use super::icons;
use super::theme::{PALETTE, ROW_HEIGHT};
use super::widgets::{self, ColorSpace};

/// What a reference field may need from the rest of the editor.
#[derive(Debug)]
pub struct FieldCtx<'a> {
    /// Project files (for asset pickers).
    pub files: &'a [String],
    /// Asset currently dragged from the asset browser (consumed on drop).
    pub dragging_asset: &'a mut Option<String>,
    /// Entities currently dragged from the hierarchy (consumed on drop).
    pub dragging_entities: &'a mut Option<Vec<EntityId>>,
    /// Every entity with its display label (for entity pickers).
    pub entities: &'a [(EntityId, String)],
}

/// "emissive_strength" → "Emissive strength".
pub fn pretty(key: &str) -> String {
    let mut s = key.replace('_', " ");
    if let Some(first) = s.get(0..1) {
        let up = first.to_uppercase();
        s.replace_range(0..1, &up);
    }
    s
}

/// Known enum variants for string-valued fields, keyed by field name.
pub fn enum_variants(key: &str) -> Option<&'static [&'static str]> {
    Some(match key {
        "tonemapping" | "tonemapper" => &["Aces", "AgX", "HuePreserving", "TonyMcMapface", "None"],
        "color_lut_input" => &["Display", "AcesCct"],
        "body_type" => &["Dynamic", "Fixed", "KinematicPosition", "KinematicVelocity"],
        "friction_combine" | "restitution_combine" => &["Average", "Min", "Multiply", "Max"],
        _ => return None,
    })
}

/// File extensions accepted by an asset field, inferred from its name.
pub fn asset_kinds(key: &str) -> Option<&'static [&'static str]> {
    let k = key.to_lowercase();
    if k.contains("texture") || k == "image" || k.ends_with("_image") {
        Some(&[".png", ".jpg", ".jpeg"])
    } else if k == "hdri" || k.contains("environment_map") {
        Some(&[".hdr"])
    } else if k.contains("clip") || k.contains("sound") || k.contains("audio") || k == "music" {
        Some(&[".wav", ".ogg", ".mp3", ".flac"])
    } else if k.contains("script") {
        Some(&[".spk"])
    } else if k.contains("prefab") {
        Some(&[".prefab.ron"])
    } else if k.contains("scene") {
        Some(&[".scene.ron"])
    } else if k.contains("model") || k.contains("mesh_path") || k == "gltf" {
        Some(&[".glb", ".gltf"])
    } else if k == "path" || k.ends_with("_path") || k.ends_with("_asset") {
        Some(&[""])
    } else {
        None
    }
}

fn asset_icon(path: &str) -> &'static str {
    let p = path.to_lowercase();
    if p.ends_with(".spk") {
        icons::FILE_CODE
    } else if p.ends_with(".png")
        || p.ends_with(".jpg")
        || p.ends_with(".jpeg")
        || p.ends_with(".hdr")
    {
        icons::IMAGE
    } else if p.ends_with(".wav")
        || p.ends_with(".ogg")
        || p.ends_with(".mp3")
        || p.ends_with(".flac")
    {
        icons::MUSIC_NOTES
    } else if p.ends_with(".glb") || p.ends_with(".gltf") {
        icons::CUBE_TRANSPARENT
    } else if p.ends_with(".prefab.ron") {
        icons::PACKAGE
    } else if p.ends_with(".scene.ron") {
        icons::GLOBE_HEMISPHERE_WEST
    } else {
        icons::FILE
    }
}

/// Is `path` absent from the project's files? (Unknown while the file
/// list is empty, before the first scan.)
pub fn is_missing(path: &str, files: &[String]) -> bool {
    !files.is_empty() && !files.iter().any(|f| f == path)
}

fn ext_ok(path: &str, exts: &[&str]) -> bool {
    let p = path.to_lowercase();
    exts.iter().any(|e| e.is_empty() || p.ends_with(e))
}

/// A reference field showing an asset path, with a searchable picker and
/// drag-and-drop from the asset browser. Changes apply only when a value is
/// picked (never per keystroke). Returns true when the value changed.
pub fn asset_field(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    value: &mut Option<String>,
    exts: &[&str],
    ctx: &mut FieldCtx<'_>,
) -> bool {
    asset_field_where(ui, id, value, exts, ctx, &|_| true)
}

/// [`asset_field`] offering only the files `keep` accepts (a Script field
/// lists attachable scripts, not modules). A value outside the project
/// shows as missing.
pub fn asset_field_where(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    value: &mut Option<String>,
    exts: &[&str],
    ctx: &mut FieldCtx<'_>,
    keep: &dyn Fn(&str) -> bool,
) -> bool {
    let id = ui.make_persistent_id(id);
    let mut changed = false;
    let width = ui.available_width().max(80.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, ROW_HEIGHT), Sense::click());
    let drop_ok = ctx
        .dragging_asset
        .as_deref()
        .is_some_and(|p| ext_ok(p, exts));
    let hovering_drop = drop_ok && ui.rect_contains_pointer(rect);
    if hovering_drop {
        super::inspector_drop::field_takes_drop(ui.ctx());
    }
    let fill = if hovering_drop {
        PALETTE.accent_bg
    } else if resp.hovered() {
        PALETTE.bg_hover
    } else {
        PALETTE.bg_deep
    };
    let stroke = if hovering_drop {
        Stroke::new(1.5, PALETTE.accent)
    } else if drop_ok {
        Stroke::new(1.0, PALETTE.accent.gamma_multiply(0.6))
    } else {
        Stroke::new(1.0, PALETTE.border)
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(4),
        fill,
        stroke,
        egui::StrokeKind::Inside,
    );
    let missing = value
        .as_deref()
        .is_some_and(|p| !p.is_empty() && is_missing(p, ctx.files));
    let mixed = super::mixed::current(ui) != 0;
    let (icon, text, color) = match value.as_deref() {
        _ if mixed => (
            icons::CIRCLE,
            super::mixed::DASH.to_string(),
            PALETTE.text_dim,
        ),
        Some(p) if !p.is_empty() && missing => (
            icons::WARNING,
            format!("{} (missing)", p.rsplit('/').next().unwrap_or(p)),
            PALETTE.warning,
        ),
        Some(p) if !p.is_empty() => (
            asset_icon(p),
            p.rsplit('/').next().unwrap_or(p).to_string(),
            PALETTE.text,
        ),
        _ => (icons::CIRCLE, "None".to_string(), PALETTE.text_faint),
    };
    let painter = ui.painter_at(rect.shrink(1.0));
    // Long names end in "…" before the caret (the tooltip has the path).
    let galley = widgets::clipped_galley(
        &painter,
        &format!("{icon}  {text}"),
        egui::FontId::proportional(12.5),
        color,
        rect.width() - 30.0,
        1,
    );
    let pos = rect.left_center() + egui::vec2(8.0, -galley.size().y / 2.0);
    painter.galley(pos, galley, color);
    painter.text(
        rect.right_center() - egui::vec2(8.0, 0.0),
        egui::Align2::RIGHT_CENTER,
        icons::CARET_DOWN,
        egui::FontId::proportional(11.0),
        PALETTE.text_faint,
    );
    let resp = resp.on_hover_text(match value.as_deref() {
        Some(p) if missing => format!(
            "{p} does not exist in the project (moved, renamed or deleted).\n\n\
             Click to choose another file, or drag one here from Assets."
        ),
        Some(p) if !p.is_empty() => {
            format!("{p}\n\nClick to choose another file, or drag one here from Assets.")
        }
        _ => "Click to choose a file, or drag one here from Assets.".to_string(),
    });
    if hovering_drop
        && ui.input(|i| i.pointer.any_released())
        && let Some(p) = ctx.dragging_asset.take()
    {
        *value = Some(p);
        changed = true;
    }
    let popup_id = id.with("popup");
    if resp.clicked() {
        // Each opening starts with an empty search.
        ui.data_mut(|d| d.remove_temp::<String>(id.with("search")));
    }
    egui::Popup::from_toggle_button_response(&resp)
        .id(popup_id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(width.max(240.0))
        .show(|u| {
            let search_id = id.with("search");
            let mut q: String = u.data_mut(|d| d.get_temp::<String>(search_id).unwrap_or_default());
            let r = widgets::search_field(u, &mut q, "Search files");
            r.request_focus();
            u.data_mut(|d| d.insert_temp(search_id, q.clone()));
            u.separator();
            let ql = q.to_lowercase();
            let matches: Vec<&String> = ctx
                .files
                .iter()
                .filter(|f| ext_ok(f, exts) && keep(f))
                .filter(|f| ql.is_empty() || f.to_lowercase().contains(&ql))
                .take(400)
                .collect();
            // Up/Down move through the matches and Enter picks one: typing a
            // name and pressing Enter picks its only match.
            let (highlight, enter) = widgets::picker_keys(u, id, &q, matches.len());
            if enter && let Some(f) = highlight.and_then(|i| matches.get(i)) {
                *value = Some((*f).clone());
                changed = true;
                egui::Popup::close_id(u.ctx(), popup_id);
            }
            egui::ScrollArea::vertical().max_height(260.0).show(u, |u| {
                if u.selectable_label(
                    value.is_none(),
                    RichText::new(format!("{}  None", icons::CIRCLE)).color(PALETTE.text_dim),
                )
                .clicked()
                {
                    *value = None;
                    changed = true;
                    egui::Popup::close_id(u.ctx(), popup_id);
                }
                let n = matches.len();
                for (i, f) in matches.iter().enumerate() {
                    let current = if value.as_deref() == Some(f.as_str()) {
                        format!("  {}", icons::CHECK)
                    } else {
                        String::new()
                    };
                    let r = u.selectable_label(
                        highlight == Some(i),
                        format!("{}  {f}{current}", asset_icon(f)),
                    );
                    if highlight == Some(i) {
                        r.scroll_to_me(None);
                    }
                    if r.clicked() {
                        *value = Some((*f).clone());
                        changed = true;
                        egui::Popup::close_id(u.ctx(), popup_id);
                    }
                }
                if n == 400 {
                    u.label(RichText::new("…refine the search to see more").small());
                }
                if n == 0 {
                    u.label(
                        RichText::new("No matching files in the project").color(PALETTE.text_faint),
                    );
                }
            });
        });
    if mixed && changed {
        super::mixed::touch(ui, super::mixed::ALL, false);
    }
    changed
}

/// A reference field naming an entity, with a searchable picker and
/// drag-and-drop from the hierarchy.
pub fn entity_field(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    value: &mut Option<EntityId>,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let id = ui.make_persistent_id(id);
    let mut changed = false;
    let width = ui.available_width().max(80.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, ROW_HEIGHT), Sense::click());
    let dragging = ctx.dragging_entities.as_ref().is_some_and(|v| v.len() == 1);
    let hovering_drop = dragging && ui.rect_contains_pointer(rect);
    let fill = if hovering_drop {
        PALETTE.accent_bg
    } else if resp.hovered() {
        PALETTE.bg_hover
    } else {
        PALETTE.bg_deep
    };
    let stroke = if hovering_drop {
        Stroke::new(1.5, PALETTE.accent)
    } else if dragging {
        Stroke::new(1.0, PALETTE.accent.gamma_multiply(0.6))
    } else {
        Stroke::new(1.0, PALETTE.border)
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(4),
        fill,
        stroke,
        egui::StrokeKind::Inside,
    );
    let label = value.and_then(|e| {
        ctx.entities
            .iter()
            .find(|(x, _)| *x == e)
            .map(|(_, l)| l.clone())
    });
    let mixed = super::mixed::current(ui) != 0;
    let (text, color) = match (*value, label) {
        _ if mixed => (super::mixed::DASH.to_string(), PALETTE.text_dim),
        (Some(e), Some(l)) => (format!("{}  {l}  #{}", icons::CROSSHAIR, e.0), PALETTE.text),
        (Some(e), None) => (
            format!("{}  missing #{}", icons::WARNING, e.0),
            PALETTE.warning,
        ),
        (None, _) => (format!("{}  None", icons::CIRCLE), PALETTE.text_faint),
    };
    ui.painter_at(rect.shrink(1.0)).text(
        rect.left_center() + egui::vec2(8.0, 0.0),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(12.5),
        color,
    );
    let resp = resp.on_hover_text("Click to pick an entity, or drag one here from the Hierarchy.");
    if hovering_drop
        && ui.input(|i| i.pointer.any_released())
        && let Some(ids) = ctx.dragging_entities.take()
    {
        *value = ids.first().copied();
        changed = true;
    }
    let popup_id = id.with("popup");
    egui::Popup::from_toggle_button_response(&resp)
        .id(popup_id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(width.max(220.0))
        .show(|u| {
            let search_id = id.with("search");
            let mut q: String = u.data_mut(|d| d.get_temp::<String>(search_id).unwrap_or_default());
            widgets::search_field(u, &mut q, "Search entities").request_focus();
            u.data_mut(|d| d.insert_temp(search_id, q.clone()));
            u.separator();
            egui::ScrollArea::vertical().max_height(260.0).show(u, |u| {
                if u.selectable_label(value.is_none(), format!("{}  None", icons::CIRCLE))
                    .clicked()
                {
                    *value = None;
                    changed = true;
                    egui::Popup::close_id(u.ctx(), popup_id);
                }
                let ql = q.to_lowercase();
                for (e, l) in ctx
                    .entities
                    .iter()
                    .filter(|(_, l)| ql.is_empty() || l.to_lowercase().contains(&ql))
                    .take(400)
                {
                    if u.selectable_label(*value == Some(*e), format!("{}  #{}", l, e.0))
                        .clicked()
                    {
                        *value = Some(*e);
                        changed = true;
                        egui::Popup::close_id(u.ctx(), popup_id);
                    }
                }
            });
        });
    if mixed && changed {
        super::mixed::touch(ui, super::mixed::ALL, false);
    }
    changed
}

fn as_f32s<const N: usize>(v: &Value) -> Option<[f32; N]> {
    let a = v.as_array()?;
    if a.len() != N || !a.iter().all(Value::is_number) {
        return None;
    }
    let mut out = [0.0f32; N];
    for (o, x) in out.iter_mut().zip(a) {
        *o = x.as_f64()? as f32;
    }
    Some(out)
}

fn set_f32s(v: &mut Value, xs: &[f32]) {
    *v = Value::Array(xs.iter().map(|x| Value::from(*x as f64)).collect());
}

/// Edits a JSON value in place. Returns true when it changed.
pub fn edit_value(
    ui: &mut Ui,
    path: &str,
    key: &str,
    v: &mut Value,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    // The field's meaning and unit on its label (taken by the row drawn
    // next; cleared after, so it never lands on another row).
    widgets::set_next_row_tip(ui.ctx(), super::field_docs::field_doc(path, key));
    let changed = edit_value_inner(ui, path, key, v, ctx);
    widgets::set_next_row_tip(ui.ctx(), None);
    changed
}

fn edit_value_inner(
    ui: &mut Ui,
    path: &str,
    key: &str,
    v: &mut Value,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    let label = pretty(key);
    let id = format!("{path}.{key}");
    if let Some(h) = field_hints::hint(path, key)
        && let Some(changed) = edit_hinted(ui, &label, &id, h, v, ctx)
    {
        return changed;
    }
    match v {
        Value::Bool(b) => widgets::bool_row(ui, &label, b),
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                let mut i = n.as_i64().unwrap_or(0);
                let changed = widgets::row(ui, &label, |ui| {
                    let m = super::mixed::current(ui);
                    widgets::add_number(ui, egui::DragValue::new(&mut i), (m != 0).then_some(m))
                        .changed()
                });
                if changed {
                    *v = Value::from(i);
                }
                changed
            } else {
                let mut f = n.as_f64().unwrap_or(0.0) as f32;
                let changed = widgets::f32_row(ui, &label, &mut f, 0.01, f32::MIN..=f32::MAX);
                if changed && f.is_finite() {
                    *v = Value::from(f as f64);
                }
                changed
            }
        }
        Value::String(s) => {
            if let Some(vars) = enum_variants(key) {
                let mut idx = vars.iter().position(|x| x == s).unwrap_or(usize::MAX);
                let mut opts: Vec<&str> = vars.to_vec();
                if idx == usize::MAX {
                    opts.push(s.as_str());
                    idx = opts.len() - 1;
                }
                let opts_owned: Vec<String> = opts.iter().map(|o| o.to_string()).collect();
                let refs: Vec<&str> = opts_owned.iter().map(String::as_str).collect();
                let changed = widgets::combo_row(ui, &label, &id, &mut idx, &refs);
                if changed {
                    *s = opts_owned[idx].clone();
                }
                changed
            } else if let Some(exts) = asset_kinds(key) {
                let mut val = (!s.is_empty()).then(|| s.clone());
                let changed =
                    widgets::row(ui, &label, |ui| asset_field(ui, &id, &mut val, exts, ctx));
                if changed {
                    *s = val.unwrap_or_default();
                }
                changed
            } else {
                // Apply text on Enter / focus loss, not per keystroke.
                widgets::row(ui, &label, |ui| commit_text(ui, &id, s))
            }
        }
        Value::Null => {
            if let Some(exts) = asset_kinds(key) {
                let mut val = None;
                let changed =
                    widgets::row(ui, &label, |ui| asset_field(ui, &id, &mut val, exts, ctx));
                if changed && let Some(p) = val {
                    *v = Value::String(p);
                }
                changed
            } else {
                widgets::row(ui, &label, |ui| {
                    ui.label(RichText::new("None").color(PALETTE.text_faint));
                    false
                })
            }
        }
        Value::Array(_) => {
            let lower = key.to_lowercase();
            if let Some(xs) = as_f32s::<3>(v) {
                let mut vec = Vec3::from_array(xs);
                let changed = if lower.contains("color")
                    || lower.contains("colour")
                    || lower.contains("emissive")
                {
                    widgets::color3_row_in(ui, &label, &mut vec, ColorSpace::of_field(path))
                } else {
                    widgets::vec3_row(ui, &label, &mut vec, 0.01)
                };
                if changed {
                    set_f32s(v, &vec.to_array());
                }
                changed
            } else if let Some(xs) = as_f32s::<4>(v) {
                let mut c = Vec4::from_array(xs);
                let changed = if lower.contains("color")
                    || lower.contains("colour")
                    || lower.contains("tint")
                {
                    widgets::color4_row_in(ui, &label, &mut c, ColorSpace::of_field(path))
                } else {
                    widgets::row(ui, &label, |ui| {
                        let mut arr = c.to_array();
                        let ch = widgets::floats_fields(ui, &mut arr, 0.01);
                        c = Vec4::from_array(arr);
                        ch
                    })
                };
                if changed && c.is_finite() {
                    set_f32s(v, &c.to_array());
                }
                changed
            } else if let Some(xs) = as_f32s::<2>(v) {
                let mut a = xs;
                let changed =
                    widgets::row(ui, &label, |ui| widgets::floats_fields(ui, &mut a, 0.01));
                if changed {
                    set_f32s(v, &a);
                }
                changed
            } else {
                let mut changed = false;
                let Value::Array(items) = v else { return false };
                egui::CollapsingHeader::new(format!("{label}  ({})", items.len()))
                    .id_salt(&id)
                    .show(ui, |ui| {
                        for (i, item) in items.iter_mut().enumerate() {
                            changed |= edit_value(ui, &id, &format!("{key} {i}"), item, ctx);
                        }
                    });
                changed
            }
        }
        Value::Object(map) => {
            // Externally tagged enum with data: {"Variant": {...}}.
            if map.len() == 1 {
                let (variant, inner) = map.iter_mut().next().expect("one entry");
                let mut changed = false;
                widgets::row(ui, &label, |ui| {
                    ui.label(RichText::new(variant.as_str()).color(PALETTE.text));
                });
                if inner.is_object() {
                    ui.indent(&id, |ui| changed |= edit_object(ui, &id, inner, ctx));
                } else {
                    changed |= edit_value(ui, &id, variant, inner, ctx);
                }
                return changed;
            }
            let mut changed = false;
            egui::CollapsingHeader::new(RichText::new(&label).color(PALETTE.text_dim))
                .id_salt(&id)
                .default_open(true)
                .show(ui, |ui| {
                    changed = edit_object(ui, &id, v, ctx);
                });
            changed
        }
    }
}

/// Edits a field with a [`FieldHint`]. `None` when the value does not have the shape the
/// hint expects (e.g. a file written by another engine version); the caller then falls back
/// to the generic editor so nothing becomes uneditable.
fn edit_hinted(
    ui: &mut Ui,
    label: &str,
    id: &str,
    hint: FieldHint,
    v: &mut Value,
    ctx: &mut FieldCtx<'_>,
) -> Option<bool> {
    match (hint, &mut *v) {
        (FieldHint::Enum(vars), Value::String(s)) => {
            let mut names: Vec<String> = vars.iter().map(|x| x.to_string()).collect();
            let mut idx = vars.iter().position(|x| x == s);
            if idx.is_none() {
                // Keep an unknown value visible instead of silently replacing it.
                names.push(s.clone());
                idx = Some(names.len() - 1);
            }
            let mut idx = idx.unwrap_or(0);
            let labels: Vec<String> = names
                .iter()
                .map(|n| field_hints::variant_label(n))
                .collect();
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let changed = widgets::combo_row(ui, label, id, &mut idx, &refs);
            if changed {
                *s = names[idx].clone();
            }
            Some(changed)
        }
        (FieldHint::Tagged(vars), Value::Object(map)) if map.len() == 1 => {
            let current = map.keys().next().cloned().unwrap_or_default();
            let mut idx = vars.iter().position(|(n, _)| *n == current)?;
            let labels: Vec<String> = vars
                .iter()
                .map(|(n, _)| field_hints::variant_label(n))
                .collect();
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let mut changed = widgets::combo_row(ui, label, id, &mut idx, &refs);
            if changed {
                *v = (vars[idx].1)();
            }
            if let Value::Object(map) = v
                && let Some((variant, inner)) = map.iter_mut().next()
            {
                let path = format!("{id}.{variant}");
                ui.indent(&path, |ui| changed |= edit_object(ui, &path, inner, ctx));
            }
            Some(changed)
        }
        (FieldHint::Entity, Value::Number(n)) => {
            let mut e = field_hints::entity_of(&Value::Number(n.clone()));
            let changed = widgets::row(ui, label, |ui| entity_field(ui, id, &mut e, ctx));
            if changed {
                *v = Value::from(e.map_or(0, |e| e.0));
            }
            Some(changed)
        }
        (FieldHint::Asset(exts), Value::String(_))
        | (FieldHint::OptionalAsset(exts), Value::String(_) | Value::Null) => {
            let optional = matches!(hint, FieldHint::OptionalAsset(_));
            let mut val = v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
            let changed = widgets::row(ui, label, |ui| asset_field(ui, id, &mut val, exts, ctx));
            if changed {
                *v = field_hints::asset_value(val, optional);
            }
            Some(changed)
        }
        (FieldHint::Multiline, Value::String(s)) => {
            Some(widgets::row(ui, label, |ui| commit_multiline(ui, id, s)))
        }
        (FieldHint::Lines, Value::Array(_)) => {
            let mut text = field_hints::lines_text(v)?;
            let changed = widgets::row(ui, label, |ui| {
                commit_multiline_with(ui, id, &mut text, LINES_HINT)
            });
            if changed {
                *v = field_hints::lines_value(&text, ember_runtime::core::ui::MAX_DROPDOWN_OPTIONS);
            }
            Some(changed)
        }
        (FieldHint::OptionalVec3(default), Value::Null | Value::Array(_)) => {
            let current = as_f32s::<3>(v);
            if current.is_none() && !v.is_null() {
                return None;
            }
            let mut on = current.is_some();
            let mut changed = widgets::row(ui, label, |ui| ui.checkbox(&mut on, "").changed());
            if changed {
                *v = if on {
                    serde_json::json!(default)
                } else {
                    Value::Null
                };
            }
            if let Some(xs) = as_f32s::<3>(v) {
                let mut vec = Vec3::from_array(xs);
                if widgets::vec3_row(ui, "", &mut vec, 0.01) && vec.is_finite() {
                    set_f32s(v, &vec.to_array());
                    changed = true;
                }
            }
            Some(changed)
        }
        (FieldHint::LightIntensity(quantity), Value::Number(n)) => {
            let mut x = n.as_f64().unwrap_or(0.0) as f32;
            let changed = super::light_units::intensity_row(ui, quantity, &mut x);
            if changed && x.is_finite() {
                *v = Value::from(f64::from(x));
            }
            Some(changed)
        }
        _ => None,
    }
}

/// Shown in an empty text box: an empty UI text is how a text the game fills at runtime
/// starts (the scene view previews it as a faint `‹name›`).
pub const EMPTY_TEXT_HINT: &str = "Empty: a script fills it (ui.set_text)";

/// Shown in an empty list edited as lines (a dropdown's options).
pub const LINES_HINT: &str = "One option per line";

/// A multi-line text edit that applies when it loses focus (Enter inserts a line break).
pub fn commit_multiline(ui: &mut Ui, id: &str, value: &mut String) -> bool {
    commit_multiline_with(ui, id, value, EMPTY_TEXT_HINT)
}

/// [`commit_multiline`] showing `hint` while empty.
pub fn commit_multiline_with(ui: &mut Ui, id: &str, value: &mut String, hint: &str) -> bool {
    let buf_id = ui.make_persistent_id(("commit_ml", id));
    let mixed = super::mixed::current(ui) != 0;
    let mut buf: String = ui
        .data_mut(|d| d.get_temp::<String>(buf_id))
        .unwrap_or_else(|| if mixed { String::new() } else { value.clone() });
    let r = ui.add(
        egui::TextEdit::multiline(&mut buf)
            .desired_rows(2)
            .desired_width(f32::INFINITY)
            .hint_text(if mixed { super::mixed::DASH } else { hint }),
    );
    commit_buffer(ui, &r, buf_id, buf, value, mixed)
}

/// Keeps the text being typed in `buf_id` while `r` has the focus and applies it
/// when the focus leaves (not on Escape). A mixed field (shown empty) applies
/// whatever was typed, even the primary's own text, and nothing when left empty.
fn commit_buffer(
    ui: &Ui,
    r: &egui::Response,
    buf_id: egui::Id,
    buf: String,
    value: &mut String,
    mixed: bool,
) -> bool {
    let mut changed = false;
    if r.has_focus() {
        ui.data_mut(|d| d.insert_temp(buf_id, buf));
    } else {
        let typed = if mixed {
            !buf.is_empty()
        } else {
            buf != *value
        };
        if r.lost_focus() && typed && !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            *value = buf;
            changed = true;
            if mixed {
                super::mixed::touch(ui, super::mixed::ALL, true);
            }
        }
        ui.data_mut(|d| d.remove::<String>(buf_id));
    }
    changed
}

/// Edits every field of a JSON object.
pub fn edit_object(ui: &mut Ui, path: &str, v: &mut Value, ctx: &mut FieldCtx<'_>) -> bool {
    let Value::Object(map) = v else {
        return edit_value(ui, path, "value", v, ctx);
    };
    let primary = field_hints::primary_fields(path);
    let advanced = field_hints::advanced_fields(path);
    let mut changed = false;
    if primary.is_empty() && advanced.is_empty() {
        for (k, val) in map.iter_mut() {
            changed |= edit_value(ui, path, k, val, ctx);
        }
        return changed;
    }
    // The common fields first, the rest alphabetically, the fine-tuning
    // under a collapsed heading.
    for k in primary {
        if let Some(val) = map.get_mut(*k) {
            changed |= edit_value(ui, path, k, val, ctx);
        }
    }
    for (k, val) in map.iter_mut() {
        if !primary.contains(&k.as_str()) && !advanced.contains(&k.as_str()) {
            changed |= edit_value(ui, path, k, val, ctx);
        }
    }
    if advanced.iter().any(|k| map.contains_key(*k)) {
        egui::CollapsingHeader::new(RichText::new("Advanced").color(PALETTE.text_dim))
            .id_salt((path, "advanced"))
            .default_open(false)
            .show(ui, |ui| {
                for k in advanced {
                    if let Some(val) = map.get_mut(*k) {
                        changed |= edit_value(ui, path, k, val, ctx);
                    }
                }
            });
    }
    changed
}

/// A single-line text edit that applies on Enter or when it loses focus.
pub fn commit_text(ui: &mut Ui, id: &str, value: &mut String) -> bool {
    let buf_id = ui.make_persistent_id(("commit", id));
    let mixed = super::mixed::current(ui) != 0;
    let mut buf: String = ui
        .data_mut(|d| d.get_temp::<String>(buf_id))
        .unwrap_or_else(|| if mixed { String::new() } else { value.clone() });
    let mut edit = egui::TextEdit::singleline(&mut buf).desired_width(f32::INFINITY);
    if mixed {
        edit = edit.hint_text(super::mixed::DASH);
    }
    let r = ui.add(edit);
    commit_buffer(ui, &r, buf_id, buf, value, mixed)
}

/// Minimal JSON patch from `before` to `after`: only changed object keys
/// (recursively). `None` when equal.
pub fn diff_patch(before: &Value, after: &Value) -> Option<Value> {
    if before == after {
        return None;
    }
    match (before, after) {
        (Value::Object(b), Value::Object(a)) => {
            let mut out = serde_json::Map::new();
            for (k, av) in a {
                match b.get(k) {
                    Some(bv) => {
                        if let Some(p) = diff_patch(bv, av) {
                            out.insert(k.clone(), p);
                        }
                    }
                    None => {
                        out.insert(k.clone(), av.clone());
                    }
                }
            }
            Some(Value::Object(out))
        }
        _ => Some(after.clone()),
    }
}

/// Colour used to flag a value that differs between selected entities.
pub const MIXED: Color32 = Color32::from_rgb(0x9a, 0x9e, 0xa8);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_tonemapper_is_offered() {
        use ember_runtime::core::scene::Tonemapping;
        let offered = enum_variants("tonemapping").unwrap();
        for t in [
            Tonemapping::Aces,
            Tonemapping::AgX,
            Tonemapping::None,
            Tonemapping::HuePreserving,
            Tonemapping::TonyMcMapface,
        ] {
            let name = serde_json::to_value(t).unwrap();
            assert!(offered.contains(&name.as_str().unwrap()), "{name}");
        }
        assert_eq!(offered.len(), 5);
        use ember_runtime::core::scene::ColorLutInput;
        let inputs = enum_variants("color_lut_input").unwrap();
        for i in [ColorLutInput::Display, ColorLutInput::AcesCct] {
            let name = serde_json::to_value(i).unwrap();
            assert!(inputs.contains(&name.as_str().unwrap()), "{name}");
        }
    }

    #[test]
    fn pretty_labels() {
        assert_eq!(pretty("emissive_strength"), "Emissive strength");
        assert_eq!(pretty("x"), "X");
        assert_eq!(pretty(""), "");
    }

    #[test]
    fn asset_kinds_from_names() {
        assert!(asset_kinds("base_color_texture").unwrap().contains(&".png"));
        assert_eq!(asset_kinds("hdri"), Some(&[".hdr"][..]));
        assert!(asset_kinds("clip").unwrap().contains(&".ogg"));
        assert!(asset_kinds("speed").is_none());
        assert!(ext_ok("a/B.PNG", &[".png"]));
        assert!(!ext_ok("a/b.wav", &[".png"]));
        assert!(ext_ok("anything", &[""]));
    }

    #[test]
    fn diff_patch_keeps_only_changes() {
        let b = json!({"a": 1, "m": {"x": 1, "y": 2}, "c": [1, 2]});
        let a = json!({"a": 1, "m": {"x": 5, "y": 2}, "c": [1, 3]});
        assert_eq!(
            diff_patch(&b, &a),
            Some(json!({"m": {"x": 5}, "c": [1, 3]}))
        );
        assert_eq!(diff_patch(&b, &b), None);
        assert_eq!(diff_patch(&json!(1), &json!(2)), Some(json!(2)));
    }

    #[test]
    fn float_arrays() {
        let v = json!([1.0, 2, 3.5]);
        assert_eq!(as_f32s::<3>(&v), Some([1.0, 2.0, 3.5]));
        assert_eq!(as_f32s::<4>(&v), None);
        assert_eq!(as_f32s::<3>(&json!([1, "x", 2])), None);
        let mut w = json!(null);
        set_f32s(&mut w, &[1.0, 2.0]);
        assert_eq!(w, json!([1.0, 2.0]));
    }
}
