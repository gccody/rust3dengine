//! What the generic inspector should know about individual component fields.
//!
//! [`super::reflect`] edits every component through its JSON form, which only tells it a
//! field's *shape*: an enum is a string, an entity reference is a number and an optional
//! asset path is `null` or a string. That is enough to edit anything, but not to edit it
//! well: a designer should pick `ScreenOverlay` from a list instead of typing it, pick a
//! slider's handle from the scene instead of typing an id, and choose a font from the
//! project's `.ttf` files. This table adds that knowledge per `(owner, field)`, where the
//! owner is the component (`ui_slider`) or the nested object (`fog`) holding the field, so
//! new components get good widgets by adding a line here instead of a hand-made inspector.
//!
//! Enum variant names must match the serialized names exactly; a unit test deserializes
//! every listed variant into its Rust type so the table cannot drift from the engine.

use serde_json::{Value, json};

/// How a field is edited.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FieldHint {
    /// A unit enum: one of these serialized variant names.
    Enum(&'static [&'static str]),
    /// An enum with data (`{"Variant": {...}}`): switching variants starts from the default
    /// value of the new variant.
    Tagged(&'static [(&'static str, fn() -> Value)]),
    /// An [`ember_runtime::core::EntityId`] (0 = none).
    Entity,
    /// A project asset path with one of these extensions (a `String`; none is `""`).
    Asset(&'static [&'static str]),
    /// An optional project asset path (an `Option<String>`; none is `null`, never `""`,
    /// which the engine would try to load).
    OptionalAsset(&'static [&'static str]),
    /// Free text that may span lines.
    Multiline,
    /// A list of strings (a dropdown's options, fallback fonts), edited as text with one
    /// entry per line.
    Lines,
    /// An optional 3-vector (`null` or `[x, y, z]`) that starts at this value when enabled.
    OptionalVec3([f32; 3]),
    /// A light intensity in Ember units, shown with its physical unit as well.
    LightIntensity(super::light_units::LightQuantity),
}

const ALIGN_H: &[&str] = &["Left", "Center", "Right"];
const ALIGN_V: &[&str] = &["Top", "Middle", "Bottom"];
const FIT: &[&str] = &["Unconstrained", "Min", "Preferred"];
const WRAP: &[&str] = &["Repeat", "Clamp", "Mirror"];
const IMAGES: &[&str] = &[".png", ".jpg", ".jpeg"];

fn obstacle_box() -> Value {
    json!({"Box": {"half_extents": [0.5, 0.5, 0.5]}})
}

fn obstacle_cylinder() -> Value {
    json!({"Cylinder": {"radius": 0.5, "height": 2.0}})
}

/// Fields of the object at `path` the inspector shows first, in this
/// order: what people change most. The others follow alphabetically (the
/// JSON form's order), except the [`advanced_fields`].
pub fn primary_fields(path: &str) -> &'static [&'static str] {
    match path.rsplit('.').next().unwrap_or(path) {
        "ui_text" => &[
            "text", "size", "color", "font", "align", "valign", "wrap", "overflow",
        ],
        "ui_text_field" => &["text", "placeholder", "max_length"],
        "sequence_player" => &["sequence", "play_on_start", "looping", "speed"],
        _ => &[],
    }
}

/// Fields of the object at `path` the inspector folds under a collapsed
/// "Advanced" heading at the end: rarely changed fine-tuning that pushed
/// the common fields out of view on small screens.
pub fn advanced_fields(path: &str) -> &'static [&'static str] {
    match path.rsplit('.').next().unwrap_or(path) {
        "ui_text" => &[
            "fallback_fonts",
            "direction",
            "min_size",
            "line_spacing",
            "rich_text",
            "outline_width",
            "outline_color",
            "shadow_offset",
            "shadow_color",
            "raycast_target",
        ],
        _ => &[],
    }
}

/// The hint for field `key` of the object at `path` (`"ui_slider"`, `"env.fog"`, ...):
/// only the last path segment names the owner, so a struct nested anywhere (a material
/// inside a mesh renderer, fog inside the environment) is recognised.
pub fn hint(path: &str, key: &str) -> Option<FieldHint> {
    let owner = path.rsplit('.').next().unwrap_or(path);
    use FieldHint::*;
    Some(match (owner, key) {
        ("ui_canvas", "render_mode") => Enum(&["ScreenOverlay", "WorldSpace"]),
        ("ui_canvas", "scale_mode") => Enum(&[
            "ConstantPixelSize",
            "ScaleWithScreenSize",
            "ConstantPhysicalSize",
        ]),
        ("ui_image", "fill_method") => Enum(&["None", "Horizontal", "Vertical", "Radial"]),
        ("ui_image", "fill_origin") => Enum(&["Start", "End"]),
        ("ui_image", "image") => Asset(IMAGES),
        ("ui_text", "align") => Enum(ALIGN_H),
        ("ui_text", "valign") => Enum(ALIGN_V),
        ("ui_text", "overflow") => Enum(&["Overflow", "Clip", "Ellipsis", "Shrink"]),
        ("ui_text", "font") => Asset(&[".ttf", ".otf"]),
        ("ui_text", "fallback_fonts") => Lines,
        ("ui_text", "text") => Multiline,
        ("ui_text", "direction") => Enum(&["Auto", "LeftToRight", "RightToLeft"]),
        ("ui_dropdown", "options") => Lines,
        ("ui_dropdown", "option_icons") => Lines,
        // The script variables a networked entity sends, one per line.
        ("network_sync", "fields") => Lines,
        ("ui_dropdown", "list_image") => Asset(IMAGES),
        ("ui_dropdown", "item_image") => Asset(IMAGES),
        ("ui_dropdown", "item_align") => Enum(ALIGN_H),
        ("ui_dropdown", "label") => Entity,
        ("transition", "hover_image" | "pressed_image" | "disabled_image") => Asset(IMAGES),
        ("ui_toggle", "graphic") => Entity,
        ("ui_slider", "direction") => {
            Enum(&["LeftToRight", "RightToLeft", "TopToBottom", "BottomToTop"])
        }
        ("ui_slider", "fill" | "handle") => Entity,
        ("ui_text_field", "content") => Enum(&["Standard", "Integer", "Decimal"]),
        ("ui_text_field", "text_entity") => Entity,
        ("ui_scroll_view", "content") => Entity,
        ("ui_layout", "kind") => Enum(&["Horizontal", "Vertical", "Grid"]),
        ("ui_layout", "child_align") => Enum(&[
            "TopLeft",
            "Top",
            "TopRight",
            "Left",
            "Center",
            "Right",
            "BottomLeft",
            "Bottom",
            "BottomRight",
        ]),
        ("ui_content_fit", "horizontal" | "vertical") => Enum(FIT),
        ("ui_navigation", "mode") => Enum(&["Automatic", "Explicit", "None"]),
        ("ui_navigation", "up" | "down" | "left" | "right") => Entity,
        ("nav_mesh_surface", "geometry") => Enum(&["Colliders", "Meshes", "Both"]),
        ("nav_mesh_surface", "baked_path") => Asset(&[".navmesh"]),
        ("sequence_player", "sequence") => Asset(&[".sequence"]),
        ("nav_obstacle", "shape") => {
            Tagged(&[("Box", obstacle_box), ("Cylinder", obstacle_cylinder)])
        }
        ("nav_area", "volume") => OptionalVec3([1.0, 1.0, 1.0]),
        ("nav_area", "shape") => Enum(&["Box", "Cylinder", "Polygon"]),
        ("nav_link", "kind") => Enum(&["Straight", "Jump"]),
        ("spot_light" | "point_light", "intensity") => {
            LightIntensity(super::light_units::LightQuantity::LuminousIntensity)
        }
        ("directional_light", "intensity") => {
            LightIntensity(super::light_units::LightQuantity::Illuminance)
        }
        ("fog", "mode") => Enum(&["Linear", "Exponential", "ExponentialSquared"]),
        ("material", "filter") => Enum(&["Linear", "Nearest"]),
        ("material", "wrap_u" | "wrap_v") => Enum(WRAP),
        ("mesh_renderer", "material_asset") => OptionalAsset(&[MATERIAL_EXT]),
        (_, "color_lut") => OptionalAsset(LUT_EXTS),
        _ => return None,
    })
}

/// Extension of material assets.
pub const MATERIAL_EXT: &str = ember_runtime::core::lookdev::MATERIAL_EXTENSION;

/// Files accepted as a color LUT: an Adobe `.cube` file or a PNG strip.
pub const LUT_EXTS: &[&str] = &[".cube", ".png"];

/// The text a [`FieldHint::Lines`] list is edited as (one entry per line); `None` when the
/// value is not a list of strings.
pub fn lines_text(v: &Value) -> Option<String> {
    let items = v.as_array()?;
    let lines: Option<Vec<&str>> = items.iter().map(Value::as_str).collect();
    Some(lines?.join("\n"))
}

/// The list a [`FieldHint::Lines`] text stands for: one entry per non-empty line (trailing
/// whitespace and `\r` trimmed, at most `max` entries).
pub fn lines_value(text: &str, max: usize) -> Value {
    Value::Array(
        text.lines()
            .map(str::trim_end)
            .filter(|l| !l.is_empty())
            .take(max)
            .map(|l| Value::String(l.to_string()))
            .collect(),
    )
}

/// Display label of a serialized variant name: `"ScreenOverlay"` → `"Screen overlay"`.
pub fn variant_label(variant: &str) -> String {
    let mut out = String::with_capacity(variant.len() + 4);
    let mut prev_lower = false;
    for (i, ch) in variant.chars().enumerate() {
        if ch.is_uppercase() && prev_lower && i > 0 {
            out.push(' ');
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
        prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
    }
    out
}

/// The JSON value an asset picker stores: the path, or "none" as `null` for optional fields
/// and `""` for plain string fields.
pub fn asset_value(path: Option<String>, optional: bool) -> Value {
    match path {
        Some(p) if !p.is_empty() => Value::String(p),
        _ if optional => Value::Null,
        _ => Value::String(String::new()),
    }
}

/// Interprets a JSON entity reference (a non-negative integer; 0 is "none").
pub fn entity_of(v: &Value) -> Option<ember_runtime::core::EntityId> {
    v.as_u64()
        .filter(|&n| n != 0)
        .map(ember_runtime::core::EntityId)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::lookdev::{FogMode, TextureFilter, TextureWrap};
    use ember_runtime::core::navigation::{NavGeometrySource, NavLinkKind, NavObstacleShape};
    use ember_runtime::core::ui::*;
    use serde::de::DeserializeOwned;

    fn variants(path: &str, key: &str) -> &'static [&'static str] {
        match hint(path, key) {
            Some(FieldHint::Enum(v)) => v,
            other => panic!("{path}.{key}: expected an enum hint, got {other:?}"),
        }
    }

    /// Every listed variant deserializes, and there are exactly `count` of them (the
    /// number of variants of the Rust enum), so the table neither misspells nor misses one.
    fn check<T: DeserializeOwned + std::fmt::Debug + PartialEq>(
        path: &str,
        key: &str,
        count: usize,
    ) {
        let vs = variants(path, key);
        assert_eq!(vs.len(), count, "{path}.{key}");
        let mut seen: Vec<T> = Vec::new();
        for v in vs {
            let t: T = serde_json::from_value(Value::String((*v).into()))
                .unwrap_or_else(|e| panic!("{path}.{key}: `{v}` is not a variant: {e}"));
            assert!(!seen.contains(&t), "{path}.{key}: `{v}` listed twice");
            seen.push(t);
        }
    }

    #[test]
    fn enum_hints_match_the_engine_types() {
        check::<UiRenderMode>("ui_canvas", "render_mode", 2);
        check::<UiScaleMode>("ui_canvas", "scale_mode", 3);
        check::<UiFillMethod>("ui_image", "fill_method", 4);
        check::<UiFillOrigin>("ui_image", "fill_origin", 2);
        check::<UiHAlign>("ui_text", "align", 3);
        check::<UiVAlign>("ui_text", "valign", 3);
        check::<UiTextOverflow>("ui_text", "overflow", 4);
        check::<UiTextDirection>("ui_text", "direction", 3);
        check::<UiSliderDirection>("ui_slider", "direction", 4);
        check::<UiContentType>("ui_text_field", "content", 3);
        check::<UiLayoutKind>("ui_layout", "kind", 3);
        check::<UiAlign>("ui_layout", "child_align", 9);
        check::<UiFit>("ui_content_fit", "horizontal", 3);
        check::<UiFit>("ui_content_fit", "vertical", 3);
        check::<UiNavMode>("ui_navigation", "mode", 3);
        check::<NavGeometrySource>("nav_mesh_surface", "geometry", 3);
        check::<NavLinkKind>("nav_link", "kind", 2);
        check::<FogMode>("env.fog", "mode", 3);
        check::<TextureFilter>("mesh_renderer.material", "filter", 2);
        check::<TextureWrap>("mesh_renderer.material", "wrap_u", 3);
        check::<TextureWrap>("material", "wrap_v", 3);
    }

    #[test]
    fn light_intensities_have_units() {
        use super::super::light_units::LightQuantity;
        assert_eq!(
            hint("spot_light", "intensity"),
            Some(FieldHint::LightIntensity(LightQuantity::LuminousIntensity))
        );
        assert_eq!(
            hint("directional_light", "intensity"),
            Some(FieldHint::LightIntensity(LightQuantity::Illuminance))
        );
        assert_eq!(hint("ui_image", "intensity"), None);
    }

    #[test]
    fn tagged_defaults_deserialize() {
        let Some(FieldHint::Tagged(vs)) = hint("nav_obstacle", "shape") else {
            panic!("nav_obstacle.shape is tagged");
        };
        for (name, make) in vs {
            let v = make();
            assert!(v.get(name).is_some(), "{name} default is tagged {name}");
            serde_json::from_value::<NavObstacleShape>(v).unwrap();
        }
    }

    #[test]
    fn nav_area_shapes_are_listed_by_their_serde_names() {
        use ember_runtime::core::NavAreaShape;
        let Some(FieldHint::Enum(names)) = hint("nav_area", "shape") else {
            panic!("nav_area.shape is an enum");
        };
        for name in names {
            serde_json::from_value::<NavAreaShape>(serde_json::json!(name)).unwrap();
        }
        assert_eq!(names.len(), 3);
    }

    #[test]
    fn entity_and_asset_hints() {
        for (path, key) in [
            ("ui_toggle", "graphic"),
            ("ui_slider", "fill"),
            ("ui_slider", "handle"),
            ("ui_text_field", "text_entity"),
            ("ui_dropdown", "label"),
            ("ui_scroll_view", "content"),
            ("ui_navigation", "left"),
        ] {
            assert_eq!(hint(path, key), Some(FieldHint::Entity), "{path}.{key}");
        }
        assert_eq!(
            hint("ui_text", "font"),
            Some(FieldHint::Asset(&[".ttf", ".otf"]))
        );
        assert_eq!(
            hint("env", "color_lut"),
            Some(FieldHint::OptionalAsset(LUT_EXTS))
        );
        assert_eq!(
            hint("mesh_renderer", "material_asset"),
            Some(FieldHint::OptionalAsset(&[".material.ron"]))
        );
        assert_eq!(
            hint("ui_button.transition", "hover_image"),
            Some(FieldHint::Asset(IMAGES))
        );
        assert_eq!(hint("ui_text", "text"), Some(FieldHint::Multiline));
        assert_eq!(hint("ui_text_field", "text"), None, "single line");
        assert_eq!(hint("ui_canvas", "sort_order"), None);
        // The owner is the last path segment only.
        assert_eq!(hint("fog.material", "mode"), None);
    }

    #[test]
    fn option_lists_edit_as_lines() {
        assert_eq!(hint("ui_dropdown", "options"), Some(FieldHint::Lines));
        assert_eq!(hint("ui_dropdown", "option_icons"), Some(FieldHint::Lines));
        assert_eq!(
            hint("ui_dropdown", "item_image"),
            Some(FieldHint::Asset(IMAGES))
        );
        assert_eq!(hint("ui_text", "fallback_fonts"), Some(FieldHint::Lines));
        assert_eq!(hint("network_sync", "fields"), Some(FieldHint::Lines));
        let v = json!(["Low", "High"]);
        assert_eq!(lines_text(&v).as_deref(), Some("Low\nHigh"));
        assert_eq!(lines_text(&json!([1, 2])), None, "not strings");
        assert_eq!(lines_text(&json!("Low")), None, "not a list");
        assert_eq!(
            lines_value("Low\r\n\n High  \n", 10),
            json!(["Low", " High"])
        );
        assert_eq!(lines_value("a\nb\nc", 2), json!(["a", "b"]));
        // The engine reads the list back.
        let d: UiDropdown =
            serde_json::from_value(json!({"options": lines_value("x\ny", 10)})).unwrap();
        assert_eq!(d.options, ["x", "y"]);
    }

    #[test]
    fn clearing_an_optional_asset_writes_null() {
        assert_eq!(asset_value(None, true), Value::Null);
        assert_eq!(asset_value(Some(String::new()), true), Value::Null);
        assert_eq!(asset_value(None, false), json!(""));
        assert_eq!(asset_value(Some("a.cube".into()), true), json!("a.cube"));
        // The optional fields really are options: null loads as "no asset".
        let env: ember_runtime::core::scene::EnvironmentSettings =
            serde_json::from_value(json!({"color_lut": null})).unwrap();
        assert!(env.color_lut.is_none());
        let mr: ember_runtime::core::MeshRenderer =
            serde_json::from_value(json!({"material_asset": null})).unwrap();
        assert!(mr.material_asset.is_none());
    }

    #[test]
    fn labels_and_entity_values() {
        assert_eq!(variant_label("ScreenOverlay"), "Screen overlay");
        assert_eq!(variant_label("LeftToRight"), "Left to right");
        assert_eq!(variant_label("None"), "None");
        assert_eq!(variant_label(""), "");
        assert_eq!(entity_of(&json!(7)), Some(ember_runtime::core::EntityId(7)));
        assert_eq!(entity_of(&json!(0)), None);
        assert_eq!(entity_of(&json!(-3)), None);
        assert_eq!(entity_of(&json!("x")), None);
    }

    #[test]
    fn ui_text_orders_common_fields_first_and_folds_the_rest() {
        let fields: Vec<String> = serde_json::to_value(UiText::default())
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        let primary = primary_fields("ui_text");
        let advanced = advanced_fields("ui_text");
        for f in primary.iter().chain(advanced) {
            assert!(fields.iter().any(|k| k == f), "{f} is a UiText field");
            assert!(!(primary.contains(f) && advanced.contains(f)), "{f} twice");
        }
        assert_eq!(primary[0], "text");
        let field: Vec<String> = serde_json::to_value(UiTextField::default())
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        for f in primary_fields("ui_text_field") {
            assert!(field.iter().any(|k| k == f), "{f} is a UiTextField field");
        }
    }
}
