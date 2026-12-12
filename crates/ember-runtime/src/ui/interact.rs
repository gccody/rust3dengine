//! Pointer and keyboard interaction for the retained UI (see the module docs of
//! [`crate::ui`] for where this runs in the frame).

use ember_core::glam::Vec2;
use ember_core::input::{InputState, Key, MouseButton};
use ember_core::ui::{
    UiDropdown, UiImage, UiNavMode, UiNavigation, UiScrollView, UiSlider, UiSliderDirection,
    UiText, UiTextField, UiToggle,
};
use ember_core::world::Uid;
use ember_core::{EntityId, World};

use super::draw::{FieldVisual, VisualState};
use super::dropdown::{self, OpenList};
use super::layout::{ComputedLayout, LayoutParams, compute_layout};
use super::nav::{NavCandidate, NavDir, neighbor, next_in_order};
use super::{Drag, UiEvent, UiSystem, button_bit, is_widget, widget_interactable};
use crate::hud::MAX_UI_COMMANDS;
use crate::state::GameState;

/// Pointer travel (pixels) before a press inside a scroll view becomes a scroll.
const DRAG_THRESHOLD: f32 = 8.0;
/// Delay before a held key repeats, and the repeat interval (seconds).
const REPEAT_DELAY: f64 = 0.45;
const REPEAT_INTERVAL: f64 = 0.05;

/// Clamps `value` to the slider's range and snaps it to its step.
pub fn quantize_slider(value: f32, min: f32, max: f32, step: f32) -> f32 {
    let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
    if !value.is_finite() || !lo.is_finite() || !hi.is_finite() {
        return if lo.is_finite() { lo } else { 0.0 };
    }
    let mut v = value.clamp(lo, hi);
    if step.is_finite() && step > 0.0 {
        let n = ((v - lo) / step).round();
        v = (lo + n * step).clamp(lo, hi);
    }
    v
}

/// Can node `n` of `world` receive pointer hits?
fn hittable(world: &World, e: EntityId) -> bool {
    world.get::<UiImage>(e).is_some_and(|i| i.raycast_target)
        || world.get::<UiText>(e).is_some_and(|t| t.raycast_target)
        || is_widget(world, e)
        || world.has::<UiScrollView>(e)
}

/// What the pointer is over.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PointerHit {
    /// Any UI hit at all.
    any: bool,
    /// Interactive widget (nearest widget ancestor of the hit element).
    widget: Option<EntityId>,
    /// Nearest scroll view ancestor.
    scroll: Option<EntityId>,
}

fn pointer_hit(world: &World, layout: &ComputedLayout, p: Vec2) -> PointerHit {
    let Some(i) = layout.hit_test(p, |n| n.blocks_raycasts && hittable(world, n.entity)) else {
        return PointerHit::default();
    };
    let mut hit = PointerHit {
        any: true,
        ..PointerHit::default()
    };
    for j in layout.chain(i) {
        let e = layout.nodes[j].entity;
        if hit.widget.is_none() && is_widget(world, e) {
            hit.widget = Some(e);
        }
        if hit.scroll.is_none() && world.has::<UiScrollView>(e) {
            hit.scroll = Some(e);
        }
    }
    hit
}

impl UiSystem {
    /// Would a click at `p` (the space of [`InputState::mouse_position`]) land on an
    /// interactive widget the player sees: a button, toggle, slider, field or dropdown
    /// (its open list included), or an immediate-mode button? The editor's play view
    /// passes the click that gives the game the mouse on to the game when it does, so a
    /// title screen's Play button takes one click, not two.
    pub fn takes_click_at(&self, world: &World, p: Vec2) -> bool {
        if !p.is_finite() {
            return false;
        }
        if self.immediate.rects_prev.iter().any(|r| r.contains(p)) {
            return true;
        }
        let Some(layout) = &self.layout else {
            return false;
        };
        if let Some(open) = &self.dropdown
            && dropdown::hit(world, layout, open, p).is_some()
        {
            return true;
        }
        pointer_hit(world, layout, p)
            .widget
            .is_some_and(|w| interactable(world, layout, w))
    }
}

/// Is widget `e` interactable (its flag and its groups)?
fn interactable(world: &World, layout: &ComputedLayout, e: EntityId) -> bool {
    widget_interactable(world, e).unwrap_or(false) && layout.node(e).is_some_and(|n| n.interactable)
}

fn screen_size(state: &GameState) -> Vec2 {
    let s = state.screen_size;
    if s.is_finite() {
        s.max(Vec2::ONE)
    } else {
        Vec2::new(1280.0, 720.0)
    }
}

/// The display scale factor the host set (physical pixels per logical pixel).
fn scale_factor(state: &GameState) -> f32 {
    let s = state.scale_factor;
    if s.is_finite() && s > 0.0 {
        s.clamp(0.25, 8.0)
    } else {
        1.0
    }
}

fn recompute(state: &mut GameState) -> ComputedLayout {
    let camera = crate::render::game_camera(&state.world);
    let params = LayoutParams {
        screen: screen_size(state),
        dpi: scale_factor(state),
        camera: &camera,
    };
    compute_layout(
        &state.world,
        state.assets.as_ref(),
        &mut state.ui_system.resources,
        &params,
    )
}

/// Processes this frame's pointer and keyboard input against the UI (start of the frame).
pub fn begin_frame(state: &mut GameState) {
    let dt = state.time.unscaled_delta;
    let sys = &mut state.ui_system;
    sys.time += if dt.is_finite() { dt.max(0.0) } else { 0.0 };
    sys.events = std::mem::take(&mut sys.pending);
    sys.captured &= !sys.release_pending;
    sys.release_pending = 0;
    sys.scroll_consumed = false;
    sys.immediate.rects_prev = std::mem::take(&mut sys.immediate.rects_now);
    sys.immediate.hover_now = false;
    if !state.input.mouse_down(MouseButton::Left) && !state.input.mouse_released(MouseButton::Left)
    {
        sys.immediate.pressed = None;
    }

    let screen = screen_size(state);
    let dpi = scale_factor(state);
    let stale = state
        .ui_system
        .layout
        .as_ref()
        .is_none_or(|l| l.screen != screen || l.dpi != dpi);
    if stale {
        let l = recompute(state);
        state.ui_system.layout = Some(l);
    }
    let Some(layout) = state.ui_system.layout.take() else {
        return;
    };
    let mut events = std::mem::take(&mut state.ui_system.events);
    process(state, &layout, &mut events);
    state.ui_system.events = events;
    state.ui_system.layout = Some(layout);
}

fn process(state: &mut GameState, layout: &ComputedLayout, events: &mut Vec<UiEvent>) {
    let GameState {
        world,
        input,
        ui_system: sys,
        cursor_locked,
        ..
    } = state;
    let locked = *cursor_locked;
    // Drop references to elements that disappeared or became hidden.
    if let Some(f) = sys.focus
        && (layout.node(f).is_none() || !interactable(world, layout, f))
    {
        sys.change_focus(world, None, false, events);
    }
    if sys.hovered.is_some_and(|h| layout.node(h).is_none()) {
        sys.hovered = None;
    }
    if sys.pressed.is_some_and(|p| layout.node(p).is_none()) {
        sys.pressed = None;
        sys.drag = None;
    }
    // Text changed by a script while editing.
    if let (Some(f), Some(edit)) = (sys.focus, sys.edit.as_mut())
        && let Some(field) = world.get::<UiTextField>(f)
        && field.text != edit.text()
    {
        edit.set_text(&field.text);
    }

    // A list whose dropdown disappeared or stopped being interactable closes.
    if let Some(open) = &sys.dropdown
        && (layout.node(open.entity).is_none()
            || !world.has::<UiDropdown>(open.entity)
            || !interactable(world, layout, open.entity))
    {
        sys.dropdown = None;
    }

    if sys.dropdown.is_some() {
        list_pointer(world, input, sys, layout, locked, events);
    } else {
        pointer(world, input, sys, layout, locked, events);
    }
    sys.keys_consumed = sys.edit.is_some() || sys.dropdown.is_some();
    if sys.dropdown.is_some() {
        list_keys(world, input, sys, layout, events);
    } else if sys.edit.is_some() {
        edit_text(world, input, sys, layout, events);
    } else {
        navigate(world, input, sys, layout, events);
    }
}

/// The pointer while a dropdown list is open: it only talks to the list. A press outside
/// closes the list and is consumed (it neither clicks what is under it nor reaches scripts).
fn list_pointer(
    world: &mut World,
    input: &InputState,
    sys: &mut UiSystem,
    layout: &ComputedLayout,
    locked: bool,
    events: &mut Vec<UiEvent>,
) {
    let Some(mut open) = sys.dropdown.take() else {
        return;
    };
    let pos = input.mouse_position();
    let hit = if locked || !pos.is_finite() {
        None
    } else {
        dropdown::hit(world, layout, &open, pos)
    };
    sys.pointer_over = hit.is_some();
    if let Some(old) = sys.hovered.take() {
        events.push(UiEvent::Hover(old, false));
    }
    sys.pressed = None;
    sys.drag = None;
    let pressed_any = [MouseButton::Left, MouseButton::Right, MouseButton::Middle]
        .into_iter()
        .any(|b| input.mouse_pressed(b));
    for b in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
        if input.mouse_pressed(b) {
            sys.captured |= button_bit(b);
        }
        if input.mouse_released(b) {
            sys.release_pending |= button_bit(b);
        }
    }
    let Some(row) = hit else {
        if pressed_any {
            // Outside the list (the dropdown itself included): close.
            return;
        }
        if input.mouse_released(MouseButton::Left) {
            open.pressed_row = None;
        }
        sys.dropdown = Some(open);
        return;
    };
    // The highlight follows the pointer only when it moves, so a resting pointer does not
    // fight the arrow keys.
    if open.last_pointer != Some(pos) {
        open.last_pointer = Some(pos);
        if let Some(r) = row {
            open.highlighted = r;
        }
    }
    if input.mouse_pressed(MouseButton::Left) {
        open.pressed_row = row;
    }
    if input.mouse_released(MouseButton::Left) {
        let pressed = open.pressed_row.take();
        if let Some(r) = row
            && pressed == Some(r)
        {
            dropdown::select(world, open.entity, r, events);
            return;
        }
    }
    let wheel = input.scroll();
    if wheel.y != 0.0
        && wheel.y.is_finite()
        && let Some(g) = dropdown::geometry(world, layout, &open)
    {
        open.scroll = (g.scroll - wheel.y * g.item_height).clamp(0.0, g.max_scroll);
        sys.scroll_consumed = true;
    }
    sys.dropdown = Some(open);
}

/// Keys and gamepad navigation while a dropdown list is open: up and down move the
/// highlight, submit picks it, cancel closes the list, Tab closes it and moves on.
fn list_keys(
    world: &mut World,
    input: &InputState,
    sys: &mut UiSystem,
    layout: &ComputedLayout,
    events: &mut Vec<UiEvent>,
) {
    let n = sys.nav.read(input);
    let mut dir = n.dir;
    if let Some(d) = n.dir {
        sys.repeat = Some((dir_key(d), sys.time + REPEAT_DELAY));
    } else if let Some(h) = n.held
        && let Some((k, next)) = sys.repeat
        && k == dir_key(h)
        && sys.time >= next
    {
        sys.repeat = Some((k, next.max(sys.time - REPEAT_INTERVAL) + REPEAT_INTERVAL));
        dir = Some(h);
    }
    let Some(mut open) = sys.dropdown.take() else {
        return;
    };
    let count = world.get::<UiDropdown>(open.entity).map_or(0, |d| {
        d.options.len().min(ember_core::ui::MAX_DROPDOWN_OPTIONS)
    });
    if n.cancel {
        return;
    }
    if n.next || n.prev {
        let cands = candidates(world, layout, Some(open.entity));
        let next = next_in_order(&cands, Some(open.entity), n.prev);
        sys.change_focus(world, next, false, events);
        return;
    }
    if n.submit {
        if open.highlighted < count {
            dropdown::select(world, open.entity, open.highlighted, events);
        }
        return;
    }
    let step: i64 = match dir {
        Some(NavDir::Up) => -1,
        Some(NavDir::Down) => 1,
        _ => 0,
    };
    if step != 0 && count > 0 {
        open.highlighted = (open.highlighted as i64 + step).clamp(0, count as i64 - 1) as usize;
        if let Some(g) = dropdown::geometry(world, layout, &open) {
            open.scroll = g.scroll_to(open.highlighted);
        }
    }
    sys.dropdown = Some(open);
}

/// Opens dropdown `e`'s list, or closes it when it is open.
fn toggle_list(world: &World, layout: &ComputedLayout, sys: &mut UiSystem, e: EntityId) {
    if sys.dropdown.as_ref().is_some_and(|d| d.entity == e) {
        sys.dropdown = None;
        return;
    }
    let Some(dd) = world.get::<UiDropdown>(e) else {
        return;
    };
    let mut open = OpenList::new(e, &dd);
    drop(dd);
    if let Some(g) = dropdown::geometry(world, layout, &open) {
        open.scroll = g.scroll_to(open.highlighted);
    }
    sys.dropdown = Some(open);
}

fn pointer(
    world: &mut World,
    input: &InputState,
    sys: &mut UiSystem,
    layout: &ComputedLayout,
    locked: bool,
    events: &mut Vec<UiEvent>,
) {
    let pos = input.mouse_position();
    let hit = if locked || !pos.is_finite() {
        PointerHit::default()
    } else {
        pointer_hit(world, layout, pos)
    };
    let over_immediate = sys.immediate.rects_prev.iter().any(|r| r.contains(pos));
    sys.pointer_over = hit.any || over_immediate;

    // Hover.
    let hovered = hit.widget.filter(|&w| interactable(world, layout, w));
    if hovered != sys.hovered {
        if let Some(old) = sys.hovered {
            events.push(UiEvent::Hover(old, false));
        }
        if let Some(new) = hovered {
            events.push(UiEvent::Hover(new, true));
        }
        sys.hovered = hovered;
    }

    // Capture: a press on UI hides the button from scripts until it is released.
    for b in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
        if input.mouse_pressed(b) && sys.pointer_over {
            sys.captured |= button_bit(b);
        }
        if input.mouse_released(b) {
            sys.release_pending |= button_bit(b);
        }
    }

    // Press.
    if input.mouse_pressed(MouseButton::Left) {
        let target = hovered;
        let focusable = target.filter(|&t| is_widget(world, t));
        if hit.any || sys.focus.is_some() {
            sys.change_focus(world, focusable, true, events);
        }
        sys.pressed = target;
        sys.drag = None;
        if let Some(t) = target {
            if world.has::<UiSlider>(t) {
                sys.drag = Some(Drag::Slider(t));
                slider_from_pointer(world, layout, t, pos, events);
            } else if world.has::<UiTextField>(t) {
                place_caret(sys, layout, pos, false);
                sys.drag = Some(Drag::Select(t));
            }
        }
        if sys.drag.is_none()
            && let Some(view) = hit.scroll
            && world.get::<UiScrollView>(view).is_some_and(|v| v.drag)
        {
            let start_offset = layout.scroll.get(&view).map_or(Vec2::ZERO, |s| s.offset);
            sys.drag = Some(Drag::Scroll {
                view,
                start: pos,
                start_offset,
                active: false,
            });
        }
    }

    // Drag.
    if input.mouse_down(MouseButton::Left) {
        match sys.drag.clone() {
            Some(Drag::Slider(s)) => slider_from_pointer(world, layout, s, pos, events),
            Some(Drag::Select(_)) => place_caret(sys, layout, pos, true),
            Some(Drag::Scroll {
                view,
                start,
                start_offset,
                active,
            }) if active || (pos - start).length() >= DRAG_THRESHOLD => {
                if !active {
                    // The press turns into a scroll: no click.
                    sys.pressed = None;
                    sys.drag = Some(Drag::Scroll {
                        view,
                        start,
                        start_offset,
                        active: true,
                    });
                }
                if let Some(n) = layout.node(view) {
                    let scale = layout.canvases[n.canvas].scale.max(1e-4);
                    set_scroll(world, layout, view, start_offset - (pos - start) / scale);
                }
            }
            Some(Drag::Scroll { .. }) => {}
            None => {}
        }
    }

    // Release.
    if input.mouse_released(MouseButton::Left) {
        if let Some(p) = sys.pressed.take()
            && hovered == Some(p)
            && interactable(world, layout, p)
        {
            activate(world, sys, layout, p, events);
        }
        sys.drag = None;
    }

    // Wheel.
    let scroll = input.scroll();
    let view_cfg = hit.scroll.and_then(|view| {
        world
            .get::<UiScrollView>(view)
            .map(|v| (view, (v.wheel_speed, v.vertical)))
    });
    if scroll != Vec2::ZERO
        && let Some((view, (wheel_speed, vertical))) = view_cfg
        && let Some(info) = layout.scroll.get(&view)
    {
        let speed = if wheel_speed.is_finite() {
            wheel_speed
        } else {
            40.0
        };
        let mut offset = info.offset;
        if vertical {
            offset.y -= scroll.y * speed;
            offset.x -= scroll.x * speed;
        } else {
            offset.x -= (scroll.y + scroll.x) * speed;
        }
        set_scroll(world, layout, view, offset);
        sys.scroll_consumed = true;
    }
}

fn set_scroll(world: &mut World, layout: &ComputedLayout, view: EntityId, offset: Vec2) {
    let max = layout.scroll.get(&view).map_or(Vec2::ZERO, |s| s.max);
    if let Some(mut v) = world.get_mut::<UiScrollView>(view) {
        v.offset = offset.clamp(Vec2::ZERO, max);
    }
}

/// Clicks a button, flips a toggle or opens a dropdown.
fn activate(
    world: &mut World,
    sys: &mut UiSystem,
    layout: &ComputedLayout,
    e: EntityId,
    events: &mut Vec<UiEvent>,
) {
    if world.has::<UiDropdown>(e) {
        toggle_list(world, layout, sys, e);
    } else if world.has::<UiToggle>(e) {
        flip_toggle(world, layout, e, events);
        events.push(UiEvent::Click(e));
    } else if world.has::<ember_core::ui::UiButton>(e) {
        events.push(UiEvent::Click(e));
    }
}

fn flip_toggle(world: &mut World, layout: &ComputedLayout, e: EntityId, events: &mut Vec<UiEvent>) {
    let Some(t) = world.get::<UiToggle>(e).map(|t| (*t).clone()) else {
        return;
    };
    let grouped = !t.group.is_empty();
    if grouped && t.is_on {
        // A radio group always keeps one option on.
        return;
    }
    let on = !t.is_on;
    set_toggle(world, e, on, events);
    if grouped && on {
        let canvas = layout.node(e).map(|n| n.canvas);
        let others: Vec<EntityId> = world
            .ecs()
            .query::<(&Uid, &UiToggle)>()
            .iter()
            .filter(|(u, o)| u.0 != e && o.group == t.group && o.is_on)
            .map(|(u, _)| u.0)
            .filter(|o| layout.node(*o).map(|n| n.canvas) == canvas)
            .collect();
        let mut others = others;
        others.sort_unstable();
        for o in others {
            set_toggle(world, o, false, events);
        }
    }
}

fn set_toggle(world: &mut World, e: EntityId, on: bool, events: &mut Vec<UiEvent>) {
    if let Some(mut t) = world.get_mut::<UiToggle>(e)
        && t.is_on != on
    {
        t.is_on = on;
        events.push(UiEvent::ValueChanged(e, if on { 1.0 } else { 0.0 }));
    }
}

fn set_slider(world: &mut World, e: EntityId, value: f32, events: &mut Vec<UiEvent>) {
    if let Some(mut s) = world.get_mut::<UiSlider>(e) {
        let v = quantize_slider(value, s.min, s.max, s.step);
        if v != s.value {
            s.value = v;
            events.push(UiEvent::ValueChanged(e, v));
        }
    }
}

fn slider_from_pointer(
    world: &mut World,
    layout: &ComputedLayout,
    e: EntityId,
    pos: Vec2,
    events: &mut Vec<UiEvent>,
) {
    let Some(s) = world.get::<UiSlider>(e).map(|s| (*s).clone()) else {
        return;
    };
    if !interactable(world, layout, e) {
        return;
    }
    // The handle moves inside its parent (the slide area); without one, the slider itself.
    let area = [s.handle, s.fill]
        .into_iter()
        .filter(|h| h.is_valid())
        .find_map(|h| layout.node(h).and_then(|n| n.parent))
        .or_else(|| layout.index_of(e));
    let Some(area) = area else { return };
    let Some(local) = layout.from_screen(area, pos) else {
        return;
    };
    let r = layout.nodes[area].rect;
    let size = r.size().max(Vec2::splat(1e-3));
    let rel = (local - r.min) / size;
    let t = match s.direction {
        UiSliderDirection::LeftToRight => rel.x,
        UiSliderDirection::RightToLeft => 1.0 - rel.x,
        UiSliderDirection::TopToBottom => rel.y,
        UiSliderDirection::BottomToTop => 1.0 - rel.y,
    }
    .clamp(0.0, 1.0);
    set_slider(world, e, s.min + (s.max - s.min) * t, events);
}

/// Puts the caret of the focused text field under the pointer.
fn place_caret(sys: &mut UiSystem, layout: &ComputedLayout, pos: Vec2, select: bool) {
    let (Some(edit), Some(place)) = (sys.edit.as_mut(), sys.field_placement.as_ref()) else {
        return;
    };
    let Some(i) = layout.index_of(place.text_entity) else {
        return;
    };
    let Some(local) = layout.from_screen(i, pos) else {
        return;
    };
    let x_px = (local.x - layout.nodes[i].rect.min.x) * place.px_per_unit - place.start_px;
    // The character boundary nearest to the pointer on the (visual) line as drawn.
    let shown: String = if sys.field_password {
        "•".repeat(edit.text().chars().count())
    } else {
        edit.text().to_string()
    };
    let line = super::bidi::FieldLine::new(&shown, sys.field_direction);
    let font_px = sys.field_font_px;
    let font = sys.field_font.clone();
    let measurer = &mut sys.resources.measurer;
    let caret = line.caret_at(x_px, &mut |t: &str| {
        measurer.raw_width(font.as_ref(), font_px, 1.0, t)
    });
    measurer.finish();
    edit.set_caret(caret, select);
    sys.caret_epoch = sys.time;
}

fn repeat_key(sys: &mut UiSystem, input: &InputState, key: Key) -> bool {
    if input.key_pressed(key) {
        sys.repeat = Some((key, sys.time + REPEAT_DELAY));
        return true;
    }
    if let Some((k, next)) = sys.repeat
        && k == key
        && input.key_down(key)
        && sys.time >= next
    {
        sys.repeat = Some((key, next.max(sys.time - REPEAT_INTERVAL) + REPEAT_INTERVAL));
        return true;
    }
    false
}

fn edit_text(
    world: &mut World,
    input: &InputState,
    sys: &mut UiSystem,
    layout: &ComputedLayout,
    events: &mut Vec<UiEvent>,
) {
    let Some(field) = sys.focus else { return };
    // `text()` leaves out Backspace characters: the Backspace key is handled below.
    let typed = input.text();
    let ctrl = input.key_down(Key::Control) || input.key_down(Key::Super);
    let shift = input.key_down(Key::Shift);
    let mut changed = false;
    let mut moved = false;
    let mut submit = false;
    let mut cancel = false;
    let mut tab: Option<bool> = None;
    let mut nav_dir: Option<NavDir> = None;
    {
        let backspace = repeat_key(sys, input, Key::Backspace);
        let delete = repeat_key(sys, input, Key::Delete);
        let mut left = repeat_key(sys, input, Key::Left);
        let mut right = repeat_key(sys, input, Key::Right);
        let direction = sys.field_direction;
        let Some(edit) = sys.edit.as_mut() else {
            return;
        };
        // In right-to-left text the arrows move the caret the way they point.
        if super::bidi::base_is_rtl(edit.text(), direction) {
            std::mem::swap(&mut left, &mut right);
        }
        if !ctrl && !typed.is_empty() {
            changed |= edit.insert(&typed);
        }
        if backspace {
            changed |= edit.backspace();
        }
        if delete {
            changed |= edit.delete();
        }
        if left {
            edit.left(shift);
            moved = true;
        }
        if right {
            edit.right(shift);
            moved = true;
        }
        if input.key_pressed(Key::Home) {
            edit.home(shift);
            moved = true;
        }
        if input.key_pressed(Key::End) {
            edit.end(shift);
            moved = true;
        }
        if ctrl && input.key_pressed(Key::A) {
            edit.select_all();
            moved = true;
        }
        if ctrl && (input.key_pressed(Key::C) || input.key_pressed(Key::X)) && edit.has_selection()
        {
            sys.clipboard = edit.selected_text().to_string();
            if input.key_pressed(Key::X) {
                changed |= edit.delete_selection();
            }
        }
        if ctrl && input.key_pressed(Key::V) {
            let clip: String = sys.clipboard.chars().filter(|c| !c.is_control()).collect();
            changed |= edit.insert(&clip);
        }
        if input.key_pressed(Key::Enter) {
            submit = true;
        }
        if input.key_pressed(Key::Escape) {
            cancel = true;
        }
        if input.key_pressed(Key::Tab) {
            tab = Some(shift);
        }
        if input.key_pressed(Key::Up) {
            nav_dir = Some(NavDir::Up);
        } else if input.key_pressed(Key::Down) {
            nav_dir = Some(NavDir::Down);
        }
    }
    if changed || moved {
        sys.caret_epoch = sys.time;
    }
    let text = sys
        .edit
        .as_ref()
        .map(|e| e.text().to_string())
        .unwrap_or_default();
    if changed {
        if let Some(mut f) = world.get_mut::<UiTextField>(field) {
            f.text = text.clone();
        }
        events.push(UiEvent::TextChanged(field, text.clone()));
    }
    if submit {
        events.push(UiEvent::Submit(field, text));
        sys.change_focus(world, None, false, events);
    } else if cancel {
        events.push(UiEvent::Cancel(field));
        sys.change_focus(world, None, false, events);
    } else if let Some(back) = tab {
        let cands = candidates(world, layout, Some(field));
        let next = next_in_order(&cands, Some(field), back);
        sys.change_focus(world, next, false, events);
    } else if let Some(d) = nav_dir {
        let cands = candidates(world, layout, Some(field));
        if let Some(n) = neighbor(&cands, field, d) {
            sys.change_focus(world, Some(n), false, events);
        }
    }
}

/// Elements keyboard navigation can focus (in the focused element's canvas, or every canvas).
fn candidates(
    world: &World,
    layout: &ComputedLayout,
    focus: Option<EntityId>,
) -> Vec<NavCandidate> {
    let canvas = focus.and_then(|f| layout.node(f)).map(|n| n.canvas);
    let mut out = Vec::new();
    for (i, n) in layout.nodes.iter().enumerate() {
        if canvas.is_some_and(|c| c != n.canvas) {
            continue;
        }
        if !is_widget(world, n.entity) || !interactable(world, layout, n.entity) {
            continue;
        }
        let nav = world.get::<UiNavigation>(n.entity).map(|v| (*v).clone());
        if nav.as_ref().is_some_and(|v| v.mode == UiNavMode::None) {
            continue;
        }
        out.push(NavCandidate {
            entity: n.entity,
            rect: layout.screen_rect(i),
            canvas: n.canvas,
            nav,
        });
    }
    out
}

fn navigate(
    world: &mut World,
    input: &InputState,
    sys: &mut UiSystem,
    layout: &ComputedLayout,
    events: &mut Vec<UiEvent>,
) {
    let n = sys.nav.read(input);
    let mut dir = n.dir;
    if let Some(d) = n.dir {
        sys.repeat = Some((dir_key(d), sys.time + REPEAT_DELAY));
    } else if let Some(h) = n.held
        && let Some((k, next)) = sys.repeat
        && k == dir_key(h)
        && sys.time >= next
    {
        sys.repeat = Some((k, next.max(sys.time - REPEAT_INTERVAL) + REPEAT_INTERVAL));
        dir = Some(h);
    }
    let Some(focus) = sys.focus else {
        // Tab starts keyboard navigation; arrows do not steal focus from gameplay.
        if n.next || n.prev {
            let cands = candidates(world, layout, None);
            let first = next_in_order(&cands, None, n.prev);
            sys.change_focus(world, first, false, events);
        }
        return;
    };
    if let Some(d) = dir {
        if slider_step(world, layout, focus, d, events) {
            return;
        }
        let cands = candidates(world, layout, Some(focus));
        if let Some(next) = neighbor(&cands, focus, d) {
            sys.change_focus(world, Some(next), false, events);
        }
        return;
    }
    if n.next || n.prev {
        let cands = candidates(world, layout, Some(focus));
        let next = next_in_order(&cands, Some(focus), n.prev);
        sys.change_focus(world, next, false, events);
        return;
    }
    if n.submit && interactable(world, layout, focus) {
        activate(world, sys, layout, focus, events);
    }
    if n.cancel {
        events.push(UiEvent::Cancel(focus));
    }
}

fn dir_key(d: NavDir) -> Key {
    match d {
        NavDir::Up => Key::Up,
        NavDir::Down => Key::Down,
        NavDir::Left => Key::Left,
        NavDir::Right => Key::Right,
    }
}

/// Arrow keys along a focused slider's axis change its value. Returns whether they did.
fn slider_step(
    world: &mut World,
    layout: &ComputedLayout,
    e: EntityId,
    d: NavDir,
    events: &mut Vec<UiEvent>,
) -> bool {
    let Some(s) = world.get::<UiSlider>(e).map(|s| (*s).clone()) else {
        return false;
    };
    let sign = match (s.direction, d) {
        (UiSliderDirection::LeftToRight, NavDir::Right)
        | (UiSliderDirection::RightToLeft, NavDir::Left)
        | (UiSliderDirection::BottomToTop, NavDir::Up)
        | (UiSliderDirection::TopToBottom, NavDir::Down) => 1.0,
        (UiSliderDirection::LeftToRight, NavDir::Left)
        | (UiSliderDirection::RightToLeft, NavDir::Right)
        | (UiSliderDirection::BottomToTop, NavDir::Down)
        | (UiSliderDirection::TopToBottom, NavDir::Up) => -1.0,
        _ => return false,
    };
    if !interactable(world, layout, e) {
        return true;
    }
    let step = if s.step > 0.0 && s.step.is_finite() {
        s.step
    } else {
        (s.max - s.min).abs() / 10.0
    };
    set_slider(world, e, s.value + sign * step, events);
    true
}

/// Lays out and draws the UI after the frame's scripts (end of the frame) and merges it with
/// the immediate-mode commands.
pub fn end_frame(state: &mut GameState) {
    let layout = recompute(state);
    let GameState {
        world,
        assets,
        ui_system: sys,
        ui,
        log,
        input,
        ..
    } = state;
    // Remember the focused field's text style for click-to-caret mapping.
    sys.field_font = None;
    sys.field_password = false;
    sys.field_direction = ember_core::ui::UiTextDirection::Auto;
    if let Some(f) = sys.focus
        && let Some(field) = world.get::<UiTextField>(f)
    {
        sys.field_password = field.password;
        if let Some(t) = world.get::<UiText>(field.text_entity) {
            sys.field_direction = t.direction;
            sys.field_font = sys.resources.fonts.for_text(assets.as_ref(), &t);
            let px = layout
                .node(field.text_entity)
                .map_or(1.0, |n| layout.canvases[n.canvas].scale)
                * layout.dpi;
            sys.field_font_px = t.size.max(0.0) * px;
        }
    }
    let field = match (sys.focus, sys.edit.as_ref()) {
        (Some(f), Some(edit)) => Some(FieldVisual {
            field: f,
            caret: edit.caret(),
            selection: edit.selection(),
            caret_visible: (sys.time - sys.caret_epoch).rem_euclid(1.0) < 0.5,
            scroll_x: sys.field_scroll,
            composition: input.composition().to_string(),
            composition_cursor: input
                .composition_cursor()
                .map(|b| input.composition()[..b].chars().count()),
        }),
        _ => None,
    };
    let vs = VisualState {
        hovered: sys.hovered,
        pressed: sys.pressed,
        focused: sys.focus,
        field,
        placeholders: false,
        dropdown: sys.dropdown.clone(),
    };
    let out = super::draw::draw(world, assets.as_ref(), &mut sys.resources, &layout, &vs);
    sys.field_scroll = out.field_scroll.unwrap_or(0.0);
    sys.field_placement = out.field_placement;
    for e in sys.resources.take_errors() {
        log.warn("ui", e);
    }
    if !out.below.is_empty() || !out.above.is_empty() {
        let immediate = std::mem::take(ui);
        *ui = out.below;
        ui.extend(immediate);
        ui.extend(out.above);
        ui.truncate(MAX_UI_COMMANDS);
    }
    sys.layout = Some(layout);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_quantization() {
        assert_eq!(quantize_slider(0.37, 0.0, 1.0, 0.25), 0.25);
        assert_eq!(quantize_slider(0.38, 0.0, 1.0, 0.25), 0.5);
        assert_eq!(quantize_slider(7.0, 0.0, 10.0, 0.0), 7.0);
        assert_eq!(
            quantize_slider(12.0, 0.0, 10.0, 3.0),
            9.0,
            "max off the grid"
        );
        assert_eq!(quantize_slider(-5.0, 0.0, 10.0, 3.0), 0.0);
        assert_eq!(quantize_slider(5.0, 10.0, 0.0, 0.0), 5.0, "inverted range");
        assert_eq!(quantize_slider(f32::NAN, 2.0, 4.0, 0.0), 2.0);
        assert_eq!(quantize_slider(3.0, 2.0, 4.0, f32::NAN), 3.0);
        assert_eq!(quantize_slider(3.3, -1.0, 4.0, 1.0), 3.0);
    }
}
