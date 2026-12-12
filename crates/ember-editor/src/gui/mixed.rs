//! Mixed values in multi-object editing.
//!
//! With several entities selected the inspector draws the primary entity's
//! components. A field whose value differs between the selected entities must
//! not pretend to have the primary's value: typing into it would silently write
//! that value to every object, and the user cannot see that the objects differ.
//! Like Unity's "—", such a field shows a dash instead of a number (per axis for
//! vectors, an indeterminate box for booleans, "—" in dropdowns, colours, text,
//! asset and entity fields), and only a field the user actually sets is written
//! to the other objects.
//!
//! The inspector computes, per component card, which fields differ
//! ([`mixed_rows`]) and installs them ([`set_rows`]); [`super::widgets::row_with_tip`]
//! looks up the row being drawn and exposes its mask ([`current`]) to the value
//! widgets, which draw the dash and report a value set while mixed ([`touch`]).
//! The inspector then copies exactly the touched fields to the other objects.

use serde_json::Value;

/// Mask meaning "the whole value differs" (not a vector axis).
pub const ALL: u8 = 0xFF;

/// What a mixed field shows instead of its value.
pub const DASH: &str = "—";

/// Tooltip of a mixed row's label.
pub const TIP: &str = "The selected objects have different values here (shown as —). Setting a value here sets it on all of them; other fields are left as they are.";

/// A value the user can never type, standing in for a mixed number while it is
/// being typed in, so that typing the primary's own value still counts as a change.
pub const SENTINEL: f32 = f32::MAX;

/// One field that differs between the selected entities.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MixedRow {
    /// The row label (lower case) the field is drawn under.
    pub label: String,
    /// Which axes differ (bit `i` = component `i` of a vector), or [`ALL`].
    pub mask: u8,
    /// JSON pointer paths (without leading `/`) of the differing leaves.
    pub paths: Vec<String>,
}

/// The mixed fields of the component card being drawn.
#[derive(Clone, Debug, Default)]
pub struct MixedRows {
    /// The differing fields.
    pub rows: Vec<MixedRow>,
}

impl MixedRows {
    /// The mask of the row labelled `label` (0 when its value is shared).
    pub fn mask(&self, label: &str) -> u8 {
        let key = normalize(label);
        if key.is_empty() {
            return 0;
        }
        self.rows
            .iter()
            .filter(|r| r.label == key)
            .fold(0, |m, r| m | r.mask)
    }

    /// The JSON paths to copy for a touch of `label` on the axes `mask`.
    pub fn paths_for(&self, label: &str, mask: u8) -> Vec<String> {
        let key = normalize(label);
        let mut out = Vec::new();
        for r in self.rows.iter().filter(|r| r.label == key) {
            for p in &r.paths {
                let axis = axis_of(p);
                let wanted = match axis {
                    Some(i) if r.mask != ALL => mask == ALL || mask & (1 << i) != 0,
                    _ => true,
                };
                if wanted && !out.contains(p) {
                    out.push(p.clone());
                }
            }
        }
        out
    }
}

/// A value set by the user on a mixed row.
#[derive(Clone, Debug, PartialEq)]
pub struct Touch {
    /// Row label (lower case).
    pub label: String,
    /// The axes set ([`ALL`] for the whole value).
    pub mask: u8,
    /// Typed in (an absolute value) rather than dragged.
    pub typed: bool,
}

#[derive(Clone, Debug, Default)]
#[doc(hidden)]
pub struct Current {
    label: String,
    mask: u8,
    next_axis: u8,
}

#[derive(Clone, Debug, Default)]
struct Touched(Vec<Touch>);

fn rows_id() -> egui::Id {
    egui::Id::unique("ember_mixed_rows")
}

fn current_id() -> egui::Id {
    egui::Id::unique("ember_mixed_current")
}

fn touched_id() -> egui::Id {
    egui::Id::unique("ember_mixed_touched")
}

/// A row label reduced to its matching key (lower case, no `≠` marker).
pub fn normalize(label: &str) -> String {
    label.trim_end_matches('≠').trim().to_lowercase()
}

/// Installs (or with `None` clears) the mixed fields of the card drawn next.
pub fn set_rows(ctx: &egui::Context, rows: Option<MixedRows>) {
    ctx.data_mut(|d| match rows {
        Some(r) if !r.rows.is_empty() => {
            d.insert_temp(rows_id(), r);
        }
        _ => d.remove::<MixedRows>(rows_id()),
    });
}

/// The mixed fields installed for the card being drawn.
pub fn rows(ctx: &egui::Context) -> Option<MixedRows> {
    ctx.data(|d| d.get_temp::<MixedRows>(rows_id()))
}

/// The mask of the row labelled `label` in the installed card (0 if shared).
pub fn row_mask(ctx: &egui::Context, label: &str) -> u8 {
    rows(ctx).map_or(0, |r| r.mask(label))
}

/// The row state saved by [`begin_row`], restored by [`end_row`].
#[derive(Debug)]
pub struct RowGuard(Option<Current>);

/// Marks the start of a row's value widgets (called by the row helper).
pub fn begin_row(ctx: &egui::Context, label: &str, mask: u8) -> RowGuard {
    ctx.data_mut(|d| {
        let prev = d.get_temp::<Current>(current_id());
        d.insert_temp(
            current_id(),
            Current {
                label: normalize(label),
                mask,
                next_axis: 0,
            },
        );
        RowGuard(prev)
    })
}

/// Marks the end of a row's value widgets.
pub fn end_row(ctx: &egui::Context, guard: RowGuard) {
    ctx.data_mut(|d| match guard.0 {
        Some(c) => {
            d.insert_temp(current_id(), c);
        }
        None => d.remove::<Current>(current_id()),
    });
}

/// The mixed mask of the row whose value widgets are being drawn.
pub fn current(ui: &egui::Ui) -> u8 {
    ui.ctx()
        .data(|d| d.get_temp::<Current>(current_id()))
        .map_or(0, |c| c.mask)
}

/// For a row of separate number fields (a 2- or 4-component vector): the mask
/// of the next field drawn in the current row (its axis bit when that axis is
/// mixed, 0 when it is shared), counting the fields as they are drawn.
pub fn next_field(ui: &egui::Ui) -> u8 {
    ui.ctx().data_mut(|d| {
        let Some(mut c) = d.get_temp::<Current>(current_id()) else {
            return 0;
        };
        let axis = c.next_axis;
        c.next_axis = c.next_axis.saturating_add(1);
        let mask = c.mask;
        d.insert_temp(current_id(), c);
        if axis_mixed(mask, axis) {
            if mask == ALL { ALL } else { 1 << axis }
        } else {
            0
        }
    })
}

/// Whether axis `i` (or the whole value for [`ALL`]) of the current row is mixed.
pub fn axis_mixed(mask: u8, axis: u8) -> bool {
    mask == ALL || (axis < 8 && mask & (1 << axis) != 0)
}

/// Records that the user set `mask` of the current (mixed) row.
pub fn touch(ui: &egui::Ui, mask: u8, typed: bool) {
    let Some(cur) = ui.ctx().data(|d| d.get_temp::<Current>(current_id())) else {
        return;
    };
    if cur.mask == 0 {
        return;
    }
    ui.ctx().data_mut(|d| {
        d.get_temp_mut_or_default::<Touched>(touched_id())
            .0
            .push(Touch {
                label: cur.label,
                mask,
                typed,
            })
    });
}

/// Takes the touches recorded since the last call.
pub fn take_touched(ctx: &egui::Context) -> Vec<Touch> {
    ctx.data_mut(|d| d.remove_temp::<Touched>(touched_id()))
        .map(|t| t.0)
        .unwrap_or_default()
}

/// The axis index of a leaf path ending in a vector component (`scale/1`).
fn axis_of(path: &str) -> Option<u8> {
    path.rsplit('/')
        .next()?
        .parse::<u8>()
        .ok()
        .filter(|i| *i < 4)
}

/// Is `v` a small numeric array (a vector or a colour)?
fn is_vector(v: &Value) -> bool {
    matches!(v, Value::Array(a) if (2..=4).contains(&a.len()) && a.iter().all(Value::is_number))
}

/// The leaf paths at which `a` and `b` differ. Objects are compared key by
/// key (a key only one side has is a difference at that key), arrays of the
/// same length element by element, anything else as a whole. Numbers equal
/// within `1e-5` count as the same.
pub fn differing_paths(a: &Value, b: &Value) -> Vec<String> {
    let mut out = Vec::new();
    diff_into(a, b, String::new(), &mut out);
    out
}

fn join(prefix: &str, seg: &str) -> String {
    if prefix.is_empty() {
        seg.to_string()
    } else {
        format!("{prefix}/{seg}")
    }
}

fn diff_into(a: &Value, b: &Value, path: String, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, av) in x {
                match y.get(k) {
                    Some(bv) => diff_into(av, bv, join(&path, k), out),
                    None => out.push(join(&path, k)),
                }
            }
            for k in y.keys().filter(|k| !x.contains_key(*k)) {
                out.push(join(&path, k));
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (av, bv)) in x.iter().zip(y).enumerate() {
                diff_into(av, bv, join(&path, &i.to_string()), out);
            }
        }
        (Value::Number(x), Value::Number(y)) => {
            let same = match (x.as_f64(), y.as_f64()) {
                (Some(p), Some(q)) => (p - q).abs() <= 1e-5 * p.abs().max(q.abs()).max(1.0),
                _ => x == y,
            };
            if !same {
                out.push(path);
            }
        }
        _ => {
            if a != b {
                out.push(path);
            }
        }
    }
}

/// The value at a `/`-separated path (array elements by index).
pub fn get_path<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return Some(v);
    }
    path.split('/').try_fold(v, |cur, seg| match cur {
        Value::Object(m) => m.get(seg),
        Value::Array(a) => seg.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    })
}

/// Sets the value at a `/`-separated path, creating missing object keys on
/// the way. An array index that does not exist is not created. Returns
/// whether the value was set.
pub fn set_path(v: &mut Value, path: &str, value: Value) -> bool {
    if path.is_empty() {
        *v = value;
        return true;
    }
    let mut cur = v;
    let segs: Vec<&str> = path.split('/').collect();
    for (i, seg) in segs.iter().enumerate() {
        let last = i + 1 == segs.len();
        cur = match cur {
            Value::Object(m) => {
                if last {
                    m.insert((*seg).to_string(), value);
                    return true;
                }
                m.entry((*seg).to_string())
                    .or_insert_with(|| Value::Object(Default::default()))
            }
            Value::Array(a) => {
                let Some(slot) = seg.parse::<usize>().ok().and_then(|i| a.get_mut(i)) else {
                    return false;
                };
                if last {
                    *slot = value;
                    return true;
                }
                slot
            }
            _ => return false,
        };
    }
    false
}

/// Removes the value at a path (an object key). Returns whether it existed.
pub fn remove_path(v: &mut Value, path: &str) -> bool {
    let (parent, key) = match path.rsplit_once('/') {
        Some((p, k)) => (p, k),
        None => ("", path),
    };
    let Some(Value::Object(m)) = get_path_mut(v, parent) else {
        return false;
    };
    m.remove(key).is_some()
}

fn get_path_mut<'a>(v: &'a mut Value, path: &str) -> Option<&'a mut Value> {
    if path.is_empty() {
        return Some(v);
    }
    path.split('/').try_fold(v, |cur, seg| match cur {
        Value::Object(m) => m.get_mut(seg),
        Value::Array(a) => seg.parse::<usize>().ok().and_then(|i| a.get_mut(i)),
        _ => None,
    })
}

/// The leaves the primary changed from `before` to `after`, with their new
/// value (`None` when the key was removed). Arrays whose length changed are
/// replaced as a whole.
pub fn leaf_changes(before: &Value, after: &Value) -> Vec<(String, Option<Value>)> {
    let mut out = Vec::new();
    changes_into(before, after, String::new(), &mut out);
    out
}

fn changes_into(b: &Value, a: &Value, path: String, out: &mut Vec<(String, Option<Value>)>) {
    if a == b {
        return;
    }
    match (b, a) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, av) in y {
                match x.get(k) {
                    Some(bv) => changes_into(bv, av, join(&path, k), out),
                    None => out.push((join(&path, k), Some(av.clone()))),
                }
            }
            for k in x.keys().filter(|k| !y.contains_key(*k)) {
                out.push((join(&path, k), None));
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() && !path.is_empty() => {
            for (i, (bv, av)) in x.iter().zip(y).enumerate() {
                changes_into(bv, av, join(&path, &i.to_string()), out);
            }
        }
        _ => out.push((path, Some(a.clone()))),
    }
}

/// Applies the primary's changes (and the touched mixed paths, copied from the
/// primary's new value `primary`) to another entity's component `target`.
pub fn apply_changes(
    target: &mut Value,
    changes: &[(String, Option<Value>)],
    forced: &[String],
    primary: &Value,
) {
    for (path, v) in changes {
        match v {
            Some(v) => {
                // An enum variant (`shape/Sphere/radius`) the other entity
                // does not have: the whole enum value follows the primary
                // (a box collider made a sphere), never a mix of variants.
                if let Some(enum_path) = missing_variant(target, path) {
                    if let Some(pv) = get_path(primary, &enum_path) {
                        set_path(target, &enum_path, pv.clone());
                    }
                    continue;
                }
                // A change inside a list element the other entity does not
                // have (a shorter list) is not forced onto it.
                let parent = path.rsplit_once('/').map_or("", |(p, _)| p);
                if parent.is_empty() || get_path(target, parent).is_some() || !is_indexed(path) {
                    set_path(target, path, v.clone());
                }
            }
            None => {
                remove_path(target, path);
            }
        }
    }
    for path in forced {
        match get_path(primary, path) {
            Some(v) => {
                set_path(target, path, v.clone());
            }
            None => {
                remove_path(target, path);
            }
        }
    }
}

/// The path of the enum value holding the first variant segment of `path`
/// (a segment starting with an upper-case letter) that `target` lacks.
fn missing_variant(target: &Value, path: &str) -> Option<String> {
    let segs: Vec<&str> = path.split('/').collect();
    for (i, seg) in segs.iter().enumerate() {
        if seg.chars().next().is_some_and(char::is_uppercase) {
            let upto = segs[..=i].join("/");
            if get_path(target, &upto).is_none() {
                return Some(segs[..i].join("/"));
            }
        }
    }
    None
}

/// Does the path go through an array index (which [`set_path`] cannot create)?
fn is_indexed(path: &str) -> bool {
    path.split('/').any(|s| s.parse::<usize>().is_ok())
}

/// The mixed fields of one component between the primary's JSON and the
/// others' JSON, each differing leaf named by the inspector row `label_of`
/// gives for its path (`None` = no row).
pub fn mixed_rows(
    primary: &Value,
    others: &[Value],
    label_of: impl Fn(&str) -> Option<String>,
) -> MixedRows {
    let mut out = MixedRows::default();
    for o in others {
        for path in differing_paths(primary, o) {
            // A vector component: the axis bit of the vector's row.
            let (row_path, mask) = match path.rsplit_once('/') {
                Some((parent, last))
                    if last.parse::<u8>().is_ok_and(|i| i < 4)
                        && get_path(primary, parent).is_some_and(is_vector) =>
                {
                    (parent.to_string(), 1u8 << last.parse::<u8>().unwrap_or(0))
                }
                _ => (path.clone(), ALL),
            };
            let Some(label) = label_of(&row_path) else {
                continue;
            };
            let label = normalize(&label);
            match out.rows.iter_mut().find(|r| r.label == label) {
                Some(r) => {
                    r.mask = if r.mask == ALL || mask == ALL {
                        ALL
                    } else {
                        r.mask | mask
                    };
                    if !r.paths.contains(&path) {
                        r.paths.push(path);
                    }
                }
                None => out.rows.push(MixedRow {
                    label,
                    mask,
                    paths: vec![path],
                }),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn differing_leaves_and_axes() {
        let a = json!({"size": [1.0, 2.0, 3.0], "on": true, "name": "a", "fields": {"x": {"Float": 1.0}}});
        let b = json!({"size": [1.0, 5.0, 3.0], "on": true, "name": "b", "fields": {}});
        let mut d = differing_paths(&a, &b);
        d.sort();
        assert_eq!(d, vec!["fields/x", "name", "size/1"]);
        let rows = mixed_rows(&a, &[b], |p| Some(p.split('/').next().unwrap().to_string()));
        assert_eq!(rows.mask("Size"), 0b010);
        assert_eq!(rows.mask("name"), ALL);
        assert_eq!(rows.mask("on"), 0);
        assert_eq!(rows.paths_for("size", 0b010), vec!["size/1".to_string()]);
        assert!(rows.paths_for("size", 0b001).is_empty());
    }

    #[test]
    fn tiny_float_noise_is_not_mixed() {
        let a = json!({"v": 0.1f32 as f64});
        let b = json!({"v": 0.1});
        assert!(differing_paths(&a, &b).is_empty());
    }

    #[test]
    fn changes_apply_per_axis_and_keep_other_fields() {
        let before = json!({"half": [1.0, 1.0, 1.0], "r": 2.0});
        let after = json!({"half": [3.0, 1.0, 1.0], "r": 2.0});
        let changes = leaf_changes(&before, &after);
        let mut other = json!({"half": [1.0, 7.0, 9.0], "r": 5.0});
        apply_changes(&mut other, &changes, &[], &after);
        assert_eq!(other, json!({"half": [3.0, 7.0, 9.0], "r": 5.0}));
    }

    #[test]
    fn forced_paths_copy_even_unchanged_values() {
        // The primary already had 110; the user typed 110 into the mixed field.
        let primary = json!({"fields": {"swing": {"Float": 110.0}}});
        let mut other = json!({"fields": {}});
        apply_changes(&mut other, &[], &["fields/swing".to_string()], &primary);
        assert_eq!(other, primary);
    }

    #[test]
    fn a_new_enum_variant_replaces_the_whole_enum() {
        let before = json!({"shape": {"Box": {"half": [1.0, 1.0, 1.0]}}});
        let after = json!({"shape": {"Sphere": {"radius": 0.5}}});
        let changes = leaf_changes(&before, &after);
        let mut other = json!({"shape": {"Capsule": {"radius": 1.0}}});
        apply_changes(&mut other, &changes, &[], &after);
        assert_eq!(other, after);
    }

    #[test]
    fn set_path_creates_keys_but_not_indices() {
        let mut v = json!({"a": [1]});
        assert!(set_path(&mut v, "b/c", json!(2)));
        assert!(!set_path(&mut v, "a/3", json!(2)));
        assert_eq!(v, json!({"a": [1], "b": {"c": 2}}));
        assert!(remove_path(&mut v, "b/c"));
    }
}
