//! Keyboard/gamepad navigation between interactive UI elements.
//!
//! Focus moves by geometry: from the focused element's centre, the best candidate in the
//! pressed direction is the one that minimizes the distance along the direction plus twice the
//! sideways gap between the two rects (so neighbours in line win over closer diagonal ones,
//! and a wide element below counts as in line). Explicit targets of a
//! [`UiNavigation`] override this per direction. Tab cycles through the elements in reading
//! order (top to bottom, left to right).
//!
//! Which keys mean "up", "submit" or "cancel" is decided by [`NavBindings`], the single place to
//! remap when input actions and gamepads arrive.

use ember_core::EntityId;
use ember_core::glam::Vec2;
use ember_core::input::{InputState, Key};
use ember_core::ui::{UiNavMode, UiNavigation};

use super::layout::Rect2;

/// A navigation direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NavDir {
    /// Up.
    Up,
    /// Down.
    Down,
    /// Left.
    Left,
    /// Right.
    Right,
}

impl NavDir {
    /// Unit vector on screen (y down).
    pub fn vector(self) -> Vec2 {
        match self {
            NavDir::Up => Vec2::new(0.0, -1.0),
            NavDir::Down => Vec2::new(0.0, 1.0),
            NavDir::Left => Vec2::new(-1.0, 0.0),
            NavDir::Right => Vec2::new(1.0, 0.0),
        }
    }
}

/// An element focus can move to.
#[derive(Clone, Debug, PartialEq)]
pub struct NavCandidate {
    /// The element.
    pub entity: EntityId,
    /// Its screen rect.
    pub rect: Rect2,
    /// Index of its canvas (navigation stays within one canvas).
    pub canvas: usize,
    /// Explicit overrides.
    pub nav: Option<UiNavigation>,
}

/// The element focused by moving from `from` in `dir` (`None`: stay).
pub fn neighbor(cands: &[NavCandidate], from: EntityId, dir: NavDir) -> Option<EntityId> {
    let cur = cands.iter().find(|c| c.entity == from)?;
    if let Some(nav) = &cur.nav {
        let explicit = match dir {
            NavDir::Up => nav.up,
            NavDir::Down => nav.down,
            NavDir::Left => nav.left,
            NavDir::Right => nav.right,
        };
        if explicit.is_valid() && cands.iter().any(|c| c.entity == explicit) {
            return Some(explicit);
        }
        if nav.mode == UiNavMode::Explicit {
            return None;
        }
    }
    let origin = cur.rect.center();
    let d = dir.vector();
    let mut best: Option<(f32, EntityId)> = None;
    for c in cands {
        if c.entity == from || c.canvas != cur.canvas {
            continue;
        }
        let v = c.rect.center() - origin;
        let along = v.dot(d);
        if along <= 0.5 {
            continue;
        }
        // Sideways distance between the two rects' extents (0 when they overlap across the
        // direction), so a wide element right below wins over a narrow one further away.
        let (lo_a, hi_a, lo_b, hi_b) = if d.x == 0.0 {
            (cur.rect.min.x, cur.rect.max.x, c.rect.min.x, c.rect.max.x)
        } else {
            (cur.rect.min.y, cur.rect.max.y, c.rect.min.y, c.rect.max.y)
        };
        let gap = (lo_b - hi_a).max(lo_a - hi_b).max(0.0);
        let side = v.perp_dot(d).abs();
        let score = along + 2.0 * gap + 0.1 * side;
        let better = match best {
            None => true,
            Some((s, e)) => score < s - 1e-4 || ((score - s).abs() <= 1e-4 && c.entity < e),
        };
        if better {
            best = Some((score, c.entity));
        }
    }
    best.map(|(_, e)| e)
}

/// Candidates in reading order: canvases from top (highest index) down, then rows from top to
/// bottom (centres within half a row height count as one row) and left to right.
pub fn reading_order(cands: &[NavCandidate]) -> Vec<EntityId> {
    let mut v: Vec<&NavCandidate> = cands.iter().collect();
    v.sort_by(|a, b| {
        b.canvas
            .cmp(&a.canvas)
            .then_with(|| {
                let (ca, cb) = (a.rect.center(), b.rect.center());
                let row = (a.rect.size().y.min(b.rect.size().y) * 0.5).max(1.0);
                if (ca.y - cb.y).abs() < row {
                    ca.x.total_cmp(&cb.x)
                } else {
                    ca.y.total_cmp(&cb.y)
                }
            })
            .then_with(|| a.entity.cmp(&b.entity))
    });
    v.into_iter().map(|c| c.entity).collect()
}

/// The next (or previous) element in reading order after `from`, wrapping around; the first
/// one when nothing is focused.
pub fn next_in_order(
    cands: &[NavCandidate],
    from: Option<EntityId>,
    backwards: bool,
) -> Option<EntityId> {
    let order = reading_order(cands);
    if order.is_empty() {
        return None;
    }
    let Some(i) = from.and_then(|f| order.iter().position(|&e| e == f)) else {
        return Some(if backwards {
            order[order.len() - 1]
        } else {
            order[0]
        });
    };
    let n = order.len();
    Some(if backwards {
        order[(i + n - 1) % n]
    } else {
        order[(i + 1) % n]
    })
}

/// Navigation intent read from the input this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NavInput {
    /// A direction key went down.
    pub dir: Option<NavDir>,
    /// The direction key that is held (for key repeat).
    pub held: Option<NavDir>,
    /// Tab: next element.
    pub next: bool,
    /// Shift+Tab: previous element.
    pub prev: bool,
    /// Submit (Enter, Space).
    pub submit: bool,
    /// Cancel (Escape).
    pub cancel: bool,
}

/// Which keys navigate the UI. Defaults: arrows, Tab / Shift+Tab, Enter or Space to submit,
/// Escape to cancel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavBindings {
    /// Up.
    pub up: Vec<Key>,
    /// Down.
    pub down: Vec<Key>,
    /// Left.
    pub left: Vec<Key>,
    /// Right.
    pub right: Vec<Key>,
    /// Next element (with Shift: previous).
    pub next: Vec<Key>,
    /// Submit.
    pub submit: Vec<Key>,
    /// Cancel.
    pub cancel: Vec<Key>,
}

impl Default for NavBindings {
    fn default() -> Self {
        Self {
            up: vec![Key::Up],
            down: vec![Key::Down],
            left: vec![Key::Left],
            right: vec![Key::Right],
            next: vec![Key::Tab],
            submit: vec![Key::Enter, Key::Space],
            cancel: vec![Key::Escape],
        }
    }
}

impl NavBindings {
    /// Reads this frame's navigation intent.
    pub fn read(&self, input: &InputState) -> NavInput {
        let pressed = |keys: &[Key]| keys.iter().any(|k| input.key_pressed(*k));
        let down = |keys: &[Key]| keys.iter().any(|k| input.key_down(*k));
        let dirs = [
            (NavDir::Up, &self.up),
            (NavDir::Down, &self.down),
            (NavDir::Left, &self.left),
            (NavDir::Right, &self.right),
        ];
        let tab = pressed(&self.next);
        let shift = input.key_down(Key::Shift);
        NavInput {
            dir: dirs.iter().find(|(_, k)| pressed(k)).map(|(d, _)| *d),
            held: dirs.iter().find(|(_, k)| down(k)).map(|(d, _)| *d),
            next: tab && !shift,
            prev: tab && shift,
            submit: pressed(&self.submit),
            cancel: pressed(&self.cancel),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(id: u64, x: f32, y: f32) -> NavCandidate {
        NavCandidate {
            entity: EntityId(id),
            rect: Rect2::from_min_size(Vec2::new(x, y), Vec2::new(100.0, 40.0)),
            canvas: 0,
            nav: None,
        }
    }

    #[test]
    fn geometric_neighbors() {
        // A column of three buttons and one off to the right of the middle one.
        let c = [
            cand(1, 0.0, 0.0),
            cand(2, 0.0, 60.0),
            cand(3, 0.0, 120.0),
            cand(4, 200.0, 70.0),
        ];
        assert_eq!(neighbor(&c, EntityId(1), NavDir::Down), Some(EntityId(2)));
        assert_eq!(neighbor(&c, EntityId(2), NavDir::Down), Some(EntityId(3)));
        assert_eq!(
            neighbor(&c, EntityId(3), NavDir::Down),
            None,
            "no wrap-around"
        );
        assert_eq!(neighbor(&c, EntityId(3), NavDir::Up), Some(EntityId(2)));
        assert_eq!(neighbor(&c, EntityId(2), NavDir::Right), Some(EntityId(4)));
        assert_eq!(neighbor(&c, EntityId(4), NavDir::Left), Some(EntityId(2)));
        assert_eq!(neighbor(&c, EntityId(1), NavDir::Left), None);
        assert_eq!(neighbor(&c, EntityId(99), NavDir::Left), None);
        // A wide button above a half-width slider and a wide field further down: the slider
        // overlaps the button horizontally, so it is the neighbour below.
        let wide = |id: u64, x: f32, y: f32, w: f32| NavCandidate {
            entity: EntityId(id),
            rect: Rect2::from_min_size(Vec2::new(x, y), Vec2::new(w, 40.0)),
            canvas: 0,
            nav: None,
        };
        let c = [
            wide(1, 0.0, 0.0, 400.0),
            wide(2, 200.0, 60.0, 200.0),
            wide(3, 0.0, 120.0, 400.0),
        ];
        assert_eq!(neighbor(&c, EntityId(1), NavDir::Down), Some(EntityId(2)));
        assert_eq!(neighbor(&c, EntityId(2), NavDir::Down), Some(EntityId(3)));
        assert_eq!(neighbor(&c, EntityId(3), NavDir::Up), Some(EntityId(2)));
    }

    #[test]
    fn explicit_overrides() {
        let mut c = vec![cand(1, 0.0, 0.0), cand(2, 0.0, 60.0), cand(3, 0.0, 120.0)];
        c[0].nav = Some(UiNavigation {
            down: EntityId(3),
            ..UiNavigation::default()
        });
        assert_eq!(neighbor(&c, EntityId(1), NavDir::Down), Some(EntityId(3)));
        // Automatic falls back to geometry for unset directions...
        c[2].nav = Some(UiNavigation::default());
        assert_eq!(neighbor(&c, EntityId(3), NavDir::Up), Some(EntityId(2)));
        // ...explicit mode does not.
        c[2].nav = Some(UiNavigation {
            mode: UiNavMode::Explicit,
            ..UiNavigation::default()
        });
        assert_eq!(neighbor(&c, EntityId(3), NavDir::Up), None);
        // Targets that are not candidates are ignored.
        c[1].nav = Some(UiNavigation {
            up: EntityId(42),
            ..UiNavigation::default()
        });
        assert_eq!(neighbor(&c, EntityId(2), NavDir::Up), Some(EntityId(1)));
    }

    #[test]
    fn other_canvases_are_not_neighbors() {
        let mut c = vec![cand(1, 0.0, 0.0), cand(2, 0.0, 60.0)];
        c[1].canvas = 1;
        assert_eq!(neighbor(&c, EntityId(1), NavDir::Down), None);
    }

    #[test]
    fn tab_order_is_reading_order() {
        // Two rows; the second row's left item has a lower id than the first row's right one.
        let c = [
            cand(5, 200.0, 0.0),
            cand(2, 0.0, 2.0),
            cand(1, 0.0, 100.0),
            cand(9, 200.0, 100.0),
        ];
        assert_eq!(
            reading_order(&c),
            vec![EntityId(2), EntityId(5), EntityId(1), EntityId(9)]
        );
        assert_eq!(next_in_order(&c, None, false), Some(EntityId(2)));
        assert_eq!(next_in_order(&c, None, true), Some(EntityId(9)));
        assert_eq!(
            next_in_order(&c, Some(EntityId(5)), false),
            Some(EntityId(1))
        );
        assert_eq!(
            next_in_order(&c, Some(EntityId(9)), false),
            Some(EntityId(2)),
            "wraps"
        );
        assert_eq!(
            next_in_order(&c, Some(EntityId(2)), true),
            Some(EntityId(9))
        );
        assert_eq!(next_in_order(&[], None, false), None);
    }

    #[test]
    fn bindings_read_input() {
        let b = NavBindings::default();
        let mut input = InputState::new();
        assert_eq!(b.read(&input), NavInput::default());
        input.press_key(Key::Down);
        let n = b.read(&input);
        assert_eq!((n.dir, n.held), (Some(NavDir::Down), Some(NavDir::Down)));
        input.end_frame();
        let n = b.read(&input);
        assert_eq!((n.dir, n.held), (None, Some(NavDir::Down)));
        input.press_key(Key::Shift);
        input.press_key(Key::Tab);
        let n = b.read(&input);
        assert!(n.prev && !n.next);
        input.press_key(Key::Enter);
        input.press_key(Key::Escape);
        let n = b.read(&input);
        assert!(n.submit && n.cancel);
    }
}
