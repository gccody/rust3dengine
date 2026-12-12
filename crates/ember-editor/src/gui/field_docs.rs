//! What every component field means, for the inspector's tooltips.
//!
//! The generic inspector ([`super::reflect`]) draws any component from its
//! JSON form, so a field's label is all it knows ("Bounds", "Cell size").
//! Hovering a label shows the entry here: what the field does and in which
//! unit, the way Unity's and Godot's property tooltips do. Entries are
//! keyed by the path the inspector draws a field at
//! (`collider.shape`, `nav_mesh_surface`) and the field, falling back to the
//! path's last segment like [`super::field_hints`] does (`shape`). A unit test walks the default value of every
//! component and fails for any field without an entry, so new fields
//! cannot ship without one.

/// The tooltip of field `key` of the object at `path` (its last segment is
/// the owner, see the module docs).
pub fn field_doc(path: &str, key: &str) -> Option<&'static str> {
    let owner = path.rsplit('.').next().unwrap_or(path);
    manual(owner, key)
        .or_else(|| generated(path, key))
        .or_else(|| generated(owner, key))
}

/// The tooltip of the field of `component` a hand-made inspector row
/// labelled `label` edits: the label in snake case ("Cell size" →
/// `cell_size`), plus the few labels named differently from their field
/// ("Position" is the transform's `translation`).
pub fn label_doc(component: &str, label: &str) -> Option<&'static str> {
    let key: String = label
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let key = key.trim_matches('_');
    let key = match (component, key) {
        ("transform", "position") => "translation",
        _ => key,
    };
    field_doc(component, key)
}

fn generated(owner: &str, key: &str) -> Option<&'static str> {
    FIELD_DOCS
        .binary_search_by(|(o, k, _)| (*o, *k).cmp(&(owner, key)))
        .ok()
        .map(|i| FIELD_DOCS[i].2)
}

/// Hand-written tooltips: fields whose doc comment does not say enough to
/// someone who never read the engine's code, and fields the generator
/// cannot reach.
fn manual(owner: &str, key: &str) -> Option<&'static str> {
    Some(match (owner, key) {
        ("transform", "translation") => "Position relative to the parent (metres).",
        ("transform", "rotation") => "Rotation relative to the parent (degrees in the inspector).",
        ("transform", "scale") => {
            "Size multiplier per axis relative to the parent (1 = unchanged)."
        }
        ("morph_weights", "value") => {
            "Weight of each blend shape (morph target) of the mesh, 0 to 1, in the model's order; animations drive them."
        }
        _ => return None,
    })
}

#[path = "field_docs_table.rs"]
mod table;
use table::FIELD_DOCS;

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::core::{ComponentKind, World};
    use serde_json::Value;

    /// Every `(path, key)` the generic inspector draws for `v` at `path`,
    /// following [`super::super::reflect::edit_value`]'s walk.
    fn walk(path: &str, v: &Value, out: &mut Vec<(String, String)>) {
        let Value::Object(map) = v else {
            return;
        };
        for (k, val) in map {
            out.push((path.to_string(), k.clone()));
            let id = format!("{path}.{k}");
            match val {
                Value::Object(inner) if inner.len() == 1 => {
                    let (variant, x) = inner.iter().next().unwrap();
                    if x.is_object() {
                        walk(&id, x, out);
                    } else if !x.is_null() {
                        out.push((id.clone(), variant.clone()));
                    }
                }
                Value::Object(_) => walk(&id, val, out),
                _ => {}
            }
        }
    }

    #[test]
    fn the_generated_table_is_sorted_for_lookup() {
        assert!(
            FIELD_DOCS
                .windows(2)
                .all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1))
        );
        assert!(field_doc("nav_mesh_surface", "bounds").is_some());
        assert!(field_doc("nav_mesh_surface.bounds", "nope").is_none());
    }

    #[test]
    fn every_component_field_has_a_tooltip() {
        let mut missing = Vec::new();
        for &kind in ComponentKind::ALL {
            if super::super::inspector::hidden_kind(kind) {
                continue;
            }
            let mut w = World::new();
            let id = w.spawn();
            w.add_default_component(id, kind).unwrap();
            let Some(Ok(v)) = w.record(id).unwrap().get_json(kind) else {
                continue;
            };
            let mut fields = Vec::new();
            if v.is_object() {
                walk(kind.name(), &v, &mut fields);
            } else {
                fields.push((kind.name().to_string(), "value".to_string()));
            }
            for (path, key) in fields {
                if field_doc(&path, &key).is_none() {
                    let owner = path.rsplit('.').next().unwrap_or(&path).to_string();
                    let pair = format!("({owner:?}, {key:?})");
                    if !missing.contains(&pair) {
                        missing.push(pair);
                    }
                }
            }
        }
        assert!(
            missing.is_empty(),
            "{} fields without a tooltip:\n{}",
            missing.len(),
            missing.join("\n")
        );
    }
}
