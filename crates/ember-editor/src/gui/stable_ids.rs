//! Position-independent widget ids for property rows.
//!
//! egui gives a widget without an explicit id one derived from how many
//! widgets its parent created before it. When a toggle shows or hides rows
//! above a field the user is typing in, the field's id changes between two
//! frames and the keyboard focus (with the half-typed text) moves to
//! whatever widget now has the old id: users saw values land in the wrong
//! field after a section moved. Rows therefore run their value widgets in a
//! scope whose id comes from the parent scope and the row's label, numbered
//! by occurrence so two rows with the same label in one scope stay apart.

use std::collections::HashMap;

use egui::{Id, Ui};

/// Occurrences of each row key in the current pass.
#[derive(Clone, Debug, Default)]
struct RowCounts {
    pass: u64,
    seen: HashMap<Id, u32>,
}

/// The stable scope id of a row labelled `label` drawn in `ui`: the same on
/// every frame as long as the rows of the same label before it in this
/// scope are the same, whatever other rows come and go around it.
pub fn row_scope(ui: &Ui, label: &str) -> Id {
    let base = ui.scope_id().with(("ember_row", label));
    let pass = ui.ctx().cumulative_pass_nr();
    let n = ui.ctx().data_mut(|d| {
        let counts = d.get_temp_mut_or_default::<RowCounts>(Id::unique("ember_row_counts"));
        if counts.pass != pass {
            counts.pass = pass;
            counts.seen.clear();
        }
        let e = counts.seen.entry(base).or_insert(0);
        let n = *e;
        *e += 1;
        n
    });
    base.with(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ids of rows `labels` drawn in one pass.
    fn ids(ctx: &egui::Context, labels: &[&str]) -> Vec<Id> {
        let mut out = Vec::new();
        let mut frame = ctx.run_ui(egui::RawInput::default(), |root| {
            egui::CentralPanel::default().show(root, |u| {
                for l in labels {
                    out.push(row_scope(u, l));
                }
            });
        });
        frame.textures_delta.clear();
        out
    }

    #[test]
    fn rows_keep_their_ids_when_others_appear() {
        let ctx = egui::Context::default();
        let a = ids(&ctx, &["Global", "Temperature", "Tint"]);
        let b = ids(
            &ctx,
            &["Global", "Size", "Blend distance", "Temperature", "Tint"],
        );
        assert_eq!(a[1], b[3], "Temperature keeps its id");
        assert_eq!(a[2], b[4]);
        assert_eq!(a[0], b[0]);
    }

    #[test]
    fn repeated_labels_get_distinct_ids_every_frame() {
        let ctx = egui::Context::default();
        let a = ids(&ctx, &["Color", "Color", "Radius"]);
        assert_ne!(a[0], a[1]);
        let b = ids(&ctx, &["Color", "Color", "Radius"]);
        assert_eq!(a, b, "counts restart every pass");
    }
}
