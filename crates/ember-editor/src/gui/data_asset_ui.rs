//! The data asset inspector: a `.data.ron` file selected in Assets shows
//! its struct's fields with a widget per type (numbers, text, check boxes,
//! colour pickers for `color`, dropdowns for enums, file pickers for asset
//! fields, nested structs and lists), like Unity's ScriptableObject
//! inspector.
//!
//! The panel works on the values as the game reads them
//! ([`crate::core::data_assets::DataAssetView`]): a field the file does not
//! set shows its declared default in the normal colour, a field it sets is
//! marked and has a reset button (back to following the struct). Every
//! change goes through [`EditorCore::set_data_fields`], which checks it
//! against the field's type, writes the file and records the undo step; a
//! dragged number is one step. A running game picks the change up at once
//! (`on_data_changed`).

use std::collections::BTreeMap;
use std::time::SystemTime;

use egui::{RichText, Ui};
use ember_runtime::bindings_data::value_to_data;
use ember_runtime::core::EntityId;
use spark::{Type, Value};

use super::icons;
use super::reflect::{self, FieldCtx};
use super::state::UiState;
use super::theme::PALETTE;
use super::widgets::{self, row};
use crate::core::EditorCore;
use crate::core::data_assets::DataAssetView;

/// Longest list the panel draws element by element (longer ones are
/// edited in the file).
pub const MAX_LIST_ROWS: usize = 200;

/// Room at the end of each field row for its reset button.
const RESET_WIDTH: f32 = 26.0;

/// The data asset the inspector shows instead of the entity selection.
#[derive(Debug)]
pub struct DataAssetEdit {
    /// Project path of the file.
    pub path: String,
    /// The entity selection when it was opened: selecting something else
    /// returns the inspector to entities.
    pub selection: Vec<EntityId>,
    /// The view and the modification times of the file and its script it
    /// was read at.
    view: Option<(Stamps, Result<DataAssetView, String>)>,
    /// An entity was clicked since it opened.
    dismissed: bool,
}

type Stamps = (Option<SystemTime>, Option<SystemTime>, u64);

impl DataAssetEdit {
    /// Opens `path` with the current entity selection.
    pub fn new(path: &str, selection: &[EntityId]) -> Self {
        Self {
            path: path.to_string(),
            selection: selection.to_vec(),
            view: None,
            dismissed: false,
        }
    }

    /// Whether the view still applies (the selection did not change and no
    /// entity was clicked).
    pub fn still_current(&self, selection: &[EntityId]) -> bool {
        !self.dismissed && self.selection == selection
    }

    /// Gives way to the entity inspector.
    pub fn dismiss(&mut self) {
        self.dismissed = true;
    }

    /// The view, read again when the file, its script or the undo history
    /// changed.
    fn view(&mut self, core: &EditorCore) -> Result<DataAssetView, String> {
        use ember_runtime::core::assets::AssetSource;
        let script = self
            .view
            .as_ref()
            .and_then(|(_, v)| v.as_ref().ok())
            .map(|v| v.asset.script.clone());
        let stamps = (
            core.assets.modified(&self.path),
            script.and_then(|s| core.assets.modified(&s)),
            core.history.revision(),
        );
        if let Some((s, v)) = &self.view
            && *s == stamps
        {
            return v.clone();
        }
        let v = core.data_asset_view(&self.path).map_err(|e| e.to_string());
        // The script is known now: stamp it too, so its edits re-read.
        let script_stamp = v
            .as_ref()
            .ok()
            .and_then(|v| core.assets.modified(&v.asset.script));
        self.view = Some(((stamps.0, script_stamp, stamps.2), v.clone()));
        v
    }
}

/// Shows a data asset in the inspector (until the entity selection changes).
pub fn open(core: &EditorCore, ui: &mut UiState, path: &str) {
    ui.texture_asset = None;
    if ui.data_asset.as_ref().is_some_and(|d| d.path == path) {
        return;
    }
    ui.data_asset = Some(DataAssetEdit::new(path, core.selection.ids()));
    ui.assets.selected = Some(path.to_string());
}

/// What a field's widget asks for.
enum FieldAction {
    /// The edited value of the field.
    Set(Value),
    /// Back to the struct's default.
    Reset,
}

/// Draws the data asset inspector. Returns `false` when it was closed (the
/// inspector then shows the entity selection).
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) -> bool {
    egui::Frame::NONE
        .inner_margin(super::material_ui::ASSET_INSPECTOR_MARGIN)
        .show(u, |u| show_body(u, core, ui))
        .inner
}

fn show_body(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) -> bool {
    let Some(mut edit) = ui.data_asset.take() else {
        return false;
    };
    let mut close = false;
    let mut open_script = None;
    u.horizontal(|u| {
        u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| {
            if widgets::icon_button(u, icons::X, "Close the data asset").clicked() {
                close = true;
            }
            if widgets::icon_button(u, icons::FOLDER_OPEN, "Show in Assets").clicked() {
                super::assets::reveal(ui, &edit.path);
            }
            u.with_layout(egui::Layout::left_to_right(egui::Align::Center), |u| {
                u.add(
                    egui::Label::new(
                        RichText::new(format!("{}  {}", icons::LIST_BULLETS, edit.path)).strong(),
                    )
                    .truncate(),
                );
            });
        });
    });
    if close {
        return false;
    }
    let view = match edit.view(core) {
        Ok(v) => v,
        Err(e) => {
            u.label(RichText::new(format!("{}  {e}", icons::WARNING)).color(PALETTE.error));
            ui.data_asset = Some(edit);
            return true;
        }
    };
    u.horizontal_wrapped(|u| {
        u.label(
            RichText::new(format!("Data asset of {}", view.asset.schema)).color(PALETTE.text_dim),
        );
        if u.link(RichText::new(&view.asset.script).small())
            .on_hover_text("Open the script declaring the struct (its fields and defaults)")
            .clicked()
        {
            open_script = Some(view.asset.script.clone());
        }
    });
    for p in &view.problems {
        u.add(
            egui::Label::new(
                RichText::new(format!("{}  {p}", icons::WARNING)).color(PALETTE.warning),
            )
            .wrap(),
        );
    }
    u.add_space(4.0);
    let (Some(schema), Some(Value::Struct(value))) = (&view.schema, &view.value) else {
        widgets::hint(
            u,
            "Fix the struct (or the script and schema named in the file) to edit the values here.",
        );
        ui.data_asset = Some(edit);
        if let Some(s) = open_script {
            super::external_editor::open_script(core, ui, &s, None);
        }
        return true;
    };
    let files = ui.assets.files.clone();
    let mut no_drag = None;
    let mut ctx = FieldCtx {
        files: &files,
        dragging_asset: &mut ui.dragging_asset,
        dragging_entities: &mut no_drag,
        entities: &[],
    };
    let mut actions: Vec<(String, FieldAction)> = Vec::new();
    for (i, f) in schema.fields().iter().enumerate() {
        let Some(current) = value.fields().get(i) else {
            continue;
        };
        let set = view.asset.values.contains_key(f.name());
        let mut v = current.clone();
        let salt = format!("data.{}.{}", edit.path, f.name());
        let mut reset = false;
        // Every row keeps room for the reset button, so the value columns
        // line up whether a field is set or not; the button sits at the
        // top of its field (a list or struct header).
        let changed = u
            .with_layout(egui::Layout::left_to_right(egui::Align::Min), |u| {
                let w = u.available_width() - RESET_WIDTH;
                let changed = u
                    .allocate_ui(egui::vec2(w.max(60.0), 0.0), |u| {
                        u.vertical(|u| {
                            edit_value(
                                u,
                                &salt,
                                &field_label(f.name(), set),
                                f.ty(),
                                f.asset(),
                                &mut v,
                                &mut ctx,
                            )
                        })
                        .inner
                    })
                    .inner;
                if !set {
                    u.add_space(RESET_WIDTH - u.spacing().item_spacing.x);
                } else if widgets::icon_button(
                    u,
                    icons::ARROW_COUNTER_CLOCKWISE,
                    "Reset to the struct's default (the field then follows it)",
                )
                .clicked()
                {
                    reset = true;
                }
                changed
            })
            .inner;
        if reset {
            actions.push((f.name().to_string(), FieldAction::Reset));
        } else if changed {
            actions.push((f.name().to_string(), FieldAction::Set(v)));
        }
    }
    for (name, action) in actions {
        let Some(f) = schema.fields().iter().find(|f| f.name() == name) else {
            continue;
        };
        let (value, coalesce) = match action {
            FieldAction::Reset => (None, false),
            FieldAction::Set(v) => match value_to_data(&v, f.ty()) {
                Ok(d) => (Some(d), true),
                Err(e) => {
                    ui.error(format!("{name}: {e}"));
                    continue;
                }
            },
        };
        let fields = BTreeMap::from([(name.clone(), value)]);
        if let Err(e) = core.set_data_fields(&edit.path, &fields, coalesce) {
            ui.error(format!("{}: {e}", edit.path));
        }
    }
    ui.data_asset = Some(edit);
    if let Some(s) = open_script {
        super::external_editor::open_script(core, ui, &s, None);
    }
    true
}

/// A field's row label: fields the file sets are marked (bold, accent),
/// like prefab overrides.
fn field_label(name: &str, set: bool) -> String {
    let label = reflect::pretty(name);
    if set { format!("{label} •") } else { label }
}

/// Edits one value of type `ty` (recursively for structs, lists and enum
/// values). Returns whether it changed.
#[allow(clippy::too_many_lines)]
fn edit_value(
    u: &mut Ui,
    salt: &str,
    label: &str,
    ty: &Type,
    asset: Option<&str>,
    value: &mut Value,
    ctx: &mut FieldCtx<'_>,
) -> bool {
    if let (Some(kind), Type::Str, Value::Str(s)) = (asset, ty, &*value)
        && let Some(exts) = ember_runtime::bindings::asset_type_extensions(kind)
    {
        let mut path = (!s.is_empty()).then(|| s.to_string());
        let changed = row(u, label, |u| {
            reflect::asset_field(u, salt, &mut path, exts, ctx)
        });
        if changed {
            *value = Value::str(&path.unwrap_or_default());
        }
        return changed;
    }
    if let (Some("color"), Value::Vec3(v)) = (asset, &mut *value) {
        return row(u, label, |u| {
            super::color_field::color3(u, salt, v, super::color_field::ColorSpace::Linear)
        });
    }
    match (ty, &mut *value) {
        (Type::Bool, Value::Bool(b)) => widgets::bool_row(u, label, b),
        (Type::Int, Value::Int(i)) => row(u, label, |u| {
            widgets::number(u, egui::DragValue::new(i)).changed()
        }),
        (Type::Float, Value::Float(f)) => {
            let mut x = *f as f32;
            let ch = row(u, label, |u| {
                widgets::drag_f32(u, &mut x, 0.05, f32::MIN..=f32::MAX).changed()
            });
            if ch {
                *f = widgets::short_f64(x);
            }
            ch
        }
        (Type::Str, Value::Str(s)) => {
            let mut text = s.to_string();
            let changed = row(u, label, |u| reflect::commit_text(u, salt, &mut text));
            if changed {
                *s = text.as_str().into();
            }
            changed
        }
        (Type::Vec2, Value::Vec2(v)) => row(u, label, |u| {
            widgets::drag_f32(u, &mut v.x, 0.05, f32::MIN..=f32::MAX).changed()
                | widgets::drag_f32(u, &mut v.y, 0.05, f32::MIN..=f32::MAX).changed()
        }),
        (Type::Vec3, Value::Vec3(v)) => widgets::vec3_row(u, label, v, 0.05),
        (Type::Enum(en), Value::Enum(cur)) => {
            let names: Vec<&str> = en.variants().iter().map(|v| v.name()).collect();
            let mut idx = cur.tag() as usize;
            let payload: Vec<Value> = cur.payload().to_vec();
            let mut changed = widgets::combo_row(u, label, salt, &mut idx, &names);
            let mut new_payload = payload.clone();
            if changed {
                // Another variant: its values start at their defaults.
                new_payload = en
                    .variants()
                    .get(idx)
                    .map(|v| v.fields().iter().map(Type::default_value).collect())
                    .unwrap_or_default();
            } else if let Some(def) = en.variants().get(idx)
                && !def.fields().is_empty()
            {
                u.indent(salt, |u| {
                    for (k, t) in def.fields().iter().enumerate() {
                        if let Some(p) = new_payload.get_mut(k) {
                            changed |= edit_value(
                                u,
                                &format!("{salt}.{k}"),
                                &format!("Value {}", k + 1),
                                t,
                                None,
                                p,
                                ctx,
                            );
                        }
                    }
                });
            }
            if changed && let Some(v) = Value::new_enum(en, idx, &new_payload) {
                *value = v;
                return true;
            }
            false
        }
        (Type::Struct(st), Value::Struct(s)) => {
            let mut fields: Vec<Value> = s.fields().to_vec();
            let mut changed = false;
            egui::CollapsingHeader::new(RichText::new(label))
                .id_salt(salt)
                .default_open(true)
                .show(u, |u| {
                    for (k, f) in st.fields().iter().enumerate() {
                        if let Some(v) = fields.get_mut(k) {
                            changed |= edit_value(
                                u,
                                &format!("{salt}.{}", f.name()),
                                &reflect::pretty(f.name()),
                                f.ty(),
                                f.asset(),
                                v,
                                ctx,
                            );
                        }
                    }
                });
            if changed && let Some(v) = Value::new_struct(st, &fields) {
                *value = v;
                return true;
            }
            false
        }
        (Type::Array(elem), Value::Array(items)) => {
            let mut list: Vec<Value> = items.borrow().to_vec();
            let mut changed = false;
            let mut remove = None;
            let mut swap = None;
            egui::CollapsingHeader::new(RichText::new(format!("{label}  ({})", list.len())))
                .id_salt(salt)
                .default_open(list.len() <= 8)
                .show(u, |u| {
                    if list.len() > MAX_LIST_ROWS {
                        widgets::hint(
                            u,
                            &format!(
                                "{} entries: edit long lists in the file (or with data.set)",
                                list.len()
                            ),
                        );
                        return;
                    }
                    for (k, item) in list.iter_mut().enumerate() {
                        u.horizontal(|u| {
                            let w = u.available_width() - 52.0;
                            u.allocate_ui(egui::vec2(w.max(60.0), 0.0), |u| {
                                u.vertical(|u| {
                                    changed |= edit_value(
                                        u,
                                        &format!("{salt}[{k}]"),
                                        &format!("{}", k + 1),
                                        elem,
                                        None,
                                        item,
                                        ctx,
                                    );
                                });
                            });
                            if k > 0
                                && widgets::icon_button(u, icons::CARET_UP, "Move up").clicked()
                            {
                                swap = Some((k - 1, k));
                            }
                            if widgets::icon_button(u, icons::X, "Remove").clicked() {
                                remove = Some(k);
                            }
                        });
                    }
                    if u.button(format!("{}  Add", icons::PLUS))
                        .on_hover_text("Add an entry at its type's default")
                        .clicked()
                    {
                        list.push(elem.default_value());
                        changed = true;
                    }
                });
            if let Some(k) = remove {
                list.remove(k);
                changed = true;
            }
            if let Some((a, b)) = swap {
                list.swap(a, b);
                changed = true;
            }
            if changed {
                *value = Value::array(list);
            }
            changed
        }
        (_, v) => {
            row(u, label, |u| {
                u.label(RichText::new(v.to_string()).color(PALETTE.text_faint))
                    .on_hover_text("Edit this value in the file (or with data.set over RPC)");
            });
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::harness::Harness;
    use crate::gui::state::{Dialog, Tab};

    #[test]
    fn set_fields_are_marked() {
        assert_eq!(field_label("max_speed", false), "Max speed");
        assert_eq!(field_label("max_speed", true), "Max speed •");
    }

    const ITEMS: &str = "enum Rarity { Common, Rare }\nstruct Item {\n    name: str = \"Item\"\n    damage: int = 1\n    magic: bool = false\n    tint: color = vec3(1, 1, 1)\n    rarity: Rarity = Rarity.Common\n    tags: [str]\n}\n";

    fn read(h: &Harness, path: &str) -> String {
        std::fs::read_to_string(h.core.project_dir.join(path)).unwrap()
    }

    /// Assets → New → Data Asset… picks the struct and opens the new file
    /// in the inspector, whose widgets write typed values and reset them.
    #[test]
    fn a_new_data_asset_is_made_and_edited_in_the_inspector() {
        let mut h = Harness::new();
        h.core
            .write_script("scripts/items.spk", ITEMS, false)
            .unwrap();
        h.ui.dialog = Some(crate::gui::dialogs::new_data_asset(""));
        h.idle();
        h.idle();
        assert!(
            h.find("Item  (scripts/items.spk)").is_some(),
            "the struct is offered: {:?}",
            h.texts_containing("Item")
        );
        assert!(
            matches!(&h.ui.dialog, Some(Dialog::NewDataAsset { name, dir, .. }) if name == "new_item" && dir == "assets/data")
        );
        let create = h
            .texts()
            .iter()
            .filter(|(t, _)| t == "Create")
            .map(|(_, r)| *r)
            .max_by(|a, b| a.min.y.total_cmp(&b.min.y))
            .expect("the Create button");
        h.click(create.center());
        h.idle();
        assert!(
            h.ui.dialog.is_none(),
            "created: {:?} {:?}",
            h.ui.dialog,
            h.texts_containing("Create")
        );
        let path = "assets/data/new_item.data.ron";
        assert!(
            read(&h, path).contains("schema: \"Item\""),
            "{}",
            read(&h, path)
        );
        assert_eq!(
            h.ui.data_asset.as_ref().map(|d| d.path.as_str()),
            Some(path)
        );
        h.ui.focus_tab(Tab::Inspector);
        h.idle();
        h.idle();
        let inspector = h.panel(&Tab::Inspector);
        for label in ["Name", "Damage", "Magic", "Tint", "Rarity", "Tags  (0)"] {
            let r = h.find_in(label, inspector);
            assert!(r.is_some(), "{label} is shown: {:?}", h.texts());
        }
        // A check box writes a typed value and marks the field as set. It
        // sits in the row's value column (where depends on the panel's
        // width): try along the row until it ticks.
        let magic = h.find_in("Magic", inspector).unwrap();
        let mut x = magic.max.x + 10.0;
        while x < inspector.max.x && !read(&h, path).contains("magic") {
            h.click(egui::pos2(x, magic.center().y));
            h.idle();
            x += 8.0;
        }
        let text = read(&h, path);
        assert!(text.contains("\"magic\": true"), "{text}");
        h.idle();
        assert!(
            h.find_in("Magic •", inspector).is_some(),
            "{:?}",
            h.texts_containing("Magic")
        );
        // Undo puts the file back.
        h.core.undo().unwrap();
        h.idle();
        assert!(!read(&h, path).contains("magic"), "{}", read(&h, path));
        // Adding a list entry writes the list.
        let plus = h
            .find_in(&format!("{}  Add", icons::PLUS), inspector)
            .expect("an empty list is open with its Add button");
        h.click(plus.center());
        h.idle();
        assert!(read(&h, path).contains("\"tags\": ["), "{}", read(&h, path));
        h.idle();
        assert!(
            h.find_in("Tags •  (1)", inspector).is_some(),
            "{:?}",
            h.texts_containing("Tags")
        );
    }
}
