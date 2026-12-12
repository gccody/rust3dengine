//! Double-clicking a number field selects the whole number.
//!
//! An egui `DragValue` (every number field, and the number box of every
//! slider) enters text editing on a click and selects its whole text. A
//! double-click is two clicks, though: the first starts editing with
//! everything selected, and the second lands in the text field, where egui
//! selects only the word under the pointer. In `1.50` that is `1` or `50`,
//! so typing `7` after a double-click left `1.7` (the "first character
//! kept"). Unity, Unreal and Blender all treat that double-click as "edit
//! this number": the whole value is selected and typing replaces it.
//!
//! The fix runs once per frame after every widget ([`end_frame`]), so it
//! covers every number field without each call site opting in: a text field
//! that gained keyboard focus with its whole text selected (how DragValue
//! starts editing) remembers that selection for a moment, and a double- or
//! triple-click inside it during that moment restores it. Later
//! double-clicks, and plain text fields focused by a click, keep egui's
//! word selection.

use egui::text_selection::CCursorRange;
use egui::{Context, Id, PointerButton};

/// How long after a field starts editing a double-click still means "the
/// click that opened it", in seconds: egui's double-click window (0.3 s)
/// plus a frame of slack.
pub const OPENING_WINDOW: f64 = 0.5;

/// The field that last gained focus with all of its text selected.
#[derive(Clone, Copy, Debug)]
struct Opened {
    /// The focused text field.
    id: Id,
    /// Its selection when it gained focus (the whole text).
    whole: CCursorRange,
    /// When it gained focus (`InputState::time`).
    since: f64,
}

/// Where [`Opened`] lives in egui's temporary memory.
fn key() -> Id {
    Id::unique("ember_number_edit_opened")
}

/// Restores the whole-text selection of a number field the user just
/// opened with a double-click. Call once per frame after every widget.
pub fn end_frame(ctx: &Context) {
    let Some(id) = ctx.memory(|m| m.focused()) else {
        ctx.data_mut(|d| d.remove::<Opened>(key()));
        return;
    };
    let now = ctx.input(|i| i.time);
    let state = egui::TextEdit::load_state(ctx, id);
    let opened = ctx.data(|d| d.get_temp::<Opened>(key()));
    match opened {
        Some(o) if o.id == id => {
            let clicked = ctx.input(|i| {
                i.pointer.button_double_clicked(PointerButton::Primary)
                    || i.pointer.button_triple_clicked(PointerButton::Primary)
            });
            if clicked
                && now - o.since <= OPENING_WINDOW
                && let Some(mut s) = state
                && s.cursor.char_range() != Some(o.whole)
            {
                s.cursor.set_char_range(Some(o.whole));
                s.store(ctx, id);
                ctx.request_repaint();
            }
        }
        _ => {
            // A field that just took focus: remember it only when all of its
            // text is selected (a number field opening), not a caret placed
            // by a click in a text field.
            let whole = state
                .and_then(|s| s.cursor.char_range())
                .filter(|r| r.as_sorted_char_range().start.0 == 0 && !r.is_empty());
            ctx.data_mut(|d| {
                if let Some(whole) = whole {
                    d.insert_temp(
                        key(),
                        Opened {
                            id,
                            whole,
                            since: now,
                        },
                    );
                } else {
                    d.remove::<Opened>(key());
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Key, Pos2, RawInput, Rect, Ui};

    /// A tiny egui app with a running clock and one widget.
    struct App {
        ctx: Context,
        time: f64,
        rect: Rect,
    }

    impl App {
        fn new() -> Self {
            Self {
                ctx: Context::default(),
                time: 0.0,
                rect: Rect::NOTHING,
            }
        }

        /// Runs one frame of `widget` (returning its rect) with `events`,
        /// then the per-frame fix.
        fn frame(&mut self, events: Vec<Event>, widget: &mut dyn FnMut(&mut Ui) -> Rect) {
            self.time += 1.0 / 60.0;
            let mut rect = self.rect;
            let mut out = self.ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 200.0))),
                    time: Some(self.time),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |u| {
                    rect = widget(u);
                    end_frame(u.ctx());
                },
            );
            out.textures_delta.clear();
            self.rect = rect;
        }

        /// Primary press or release at `p`.
        fn button(&mut self, p: Pos2, pressed: bool, widget: &mut dyn FnMut(&mut Ui) -> Rect) {
            let ev = Event::PointerButton {
                pos: p,
                button: PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            self.frame(vec![ev], widget);
        }

        /// Clicks `count` times in a row at `p` (a double-click is 2), then
        /// types `text` and presses Enter.
        fn clicks_then_type(
            &mut self,
            p: Pos2,
            count: usize,
            text: &str,
            widget: &mut dyn FnMut(&mut Ui) -> Rect,
        ) {
            self.frame(vec![Event::PointerMoved(p)], widget);
            for _ in 0..count {
                self.button(p, true, widget);
                self.button(p, false, widget);
            }
            self.frame(vec![Event::Text(text.into())], widget);
            let enter = Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            };
            self.frame(vec![enter], widget);
            self.frame(Vec::new(), widget);
        }
    }

    /// A point in the right part of `r` (over the decimals of a number).
    fn right_of(r: Rect) -> Pos2 {
        Pos2::new(r.left() + r.width() * 0.8, r.center().y)
    }

    #[test]
    fn double_click_then_typing_replaces_the_whole_number() {
        for count in [1, 2, 3] {
            let mut v = 1.5f32;
            let mut app = App::new();
            let mut w =
                |u: &mut Ui| super::super::widgets::drag_f32(u, &mut v, 0.01, -100.0..=100.0).rect;
            app.frame(Vec::new(), &mut w);
            let p = right_of(app.rect);
            app.clicks_then_type(p, count, "7", &mut w);
            assert_eq!(v, 7.0, "{count} click(s), then typing 7");
        }
    }

    #[test]
    fn every_kind_of_number_field_is_covered() {
        // A plain egui DragValue (not through the editor's helpers), an
        // integer one and a slider's number box.
        let mut a = 0.25f64;
        let mut app = App::new();
        let mut w = |u: &mut Ui| u.add(egui::DragValue::new(&mut a).speed(0.01)).rect;
        app.frame(Vec::new(), &mut w);
        app.clicks_then_type(right_of(app.rect), 2, "3", &mut w);
        assert_eq!(a, 3.0, "plain DragValue");

        let mut n = 128u32;
        let mut app = App::new();
        let mut w = |u: &mut Ui| u.add(egui::DragValue::new(&mut n)).rect;
        app.frame(Vec::new(), &mut w);
        app.clicks_then_type(right_of(app.rect), 2, "64", &mut w);
        assert_eq!(n, 64, "integer field");

        let mut s = 0.5f32;
        let mut app = App::new();
        let mut w = |u: &mut Ui| {
            u.add(egui::Slider::new(&mut s, 0.0..=10.0));
            // The slider's number box is the last widget in the row.
            u.min_rect()
        };
        app.frame(Vec::new(), &mut w);
        let p = Pos2::new(app.rect.right() - 6.0, app.rect.center().y);
        app.clicks_then_type(p, 2, "9", &mut w);
        assert_eq!(s, 9.0, "slider number box");
    }

    #[test]
    fn text_fields_keep_word_selection() {
        // A name field focused by a double-click selects the word under
        // the pointer, as everywhere else.
        let mut name = String::from("Wall Doorway");
        let mut app = App::new();
        let mut w = |u: &mut Ui| u.add(egui::TextEdit::singleline(&mut name)).rect;
        app.frame(Vec::new(), &mut w);
        let r = app.rect;
        // Over "Doorway" (well right of "Wall ").
        let p = Pos2::new(r.left() + 60.0, r.center().y);
        app.clicks_then_type(p, 2, "Arch", &mut w);
        assert_eq!(name, "Wall Arch");
    }

    #[test]
    fn a_later_double_click_while_editing_selects_a_word() {
        // Editing already: the double-click is not the one that opened the
        // field, so it selects a word as in any text box.
        let mut v = 12.25f32;
        let mut app = App::new();
        let mut w =
            |u: &mut Ui| super::super::widgets::drag_f32(u, &mut v, 0.01, -100.0..=100.0).rect;
        app.frame(Vec::new(), &mut w);
        let p = right_of(app.rect);
        app.frame(vec![Event::PointerMoved(p)], &mut w);
        app.button(p, true, &mut w);
        app.button(p, false, &mut w);
        for _ in 0..60 {
            app.frame(Vec::new(), &mut w);
        }
        app.clicks_then_type(p, 2, "5", &mut w);
        assert_eq!(v, 12.5, "only the decimals were replaced");
    }
}
