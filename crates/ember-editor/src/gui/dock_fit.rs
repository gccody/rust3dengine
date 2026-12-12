//! Making the dock fit a small screen: collapsible panels and tab bars that
//! never cut titles off.
//!
//! On a 1366×768 laptop every pixel of the scene view counts. A panel stacked
//! above or below another (the Assets / Starter Content / Console strip under
//! the scene view) can be collapsed to its tab bar with the chevron at the end
//! of its tab bar, View › Collapse Bottom Panel or by clicking one of its tabs
//! while it is collapsed, which opens it again (Unreal's content drawer, Godot's
//! bottom panel). A collapsed panel stays collapsed while the window is resized;
//! dragging its separator opens it.
//!
//! A tab bar too narrow for its titles shows the inactive tabs as icons (the
//! name in a tooltip) instead of scrolling titles out of sight, so "Starter
//! Conte" never appears. Documents (scripts, graphs, sequences) are the
//! exception: their icons are all alike, so a row of them told nothing
//! apart. They keep the start of their name instead ("enemy_sp…"), as
//! short as the bar needs but never nameless. Such a crowded bar also gets a tab list button
//! (VS Code's and Unreal's "open editors" drop-down) naming every tab, so
//! icons that look alike are one click from their names.
//!
//! Close buttons show on the active tab and the tab under the pointer only
//! (as in VS Code and Rider): a row of ✕s is easy to hit when picking a tab.
//! An inactive tab keeps the room of its hidden ✕, so tabs never shift as the
//! pointer moves over them; an icon-only tab has no ✕ until it is opened
//! (middle-click and its context menu still close it).

use egui::{Rect, Vec2};
use egui_dock::{DockState, Node, NodeIndex};

use super::state::{Tab, UiState};

/// The width of an icon-only tab (no close button).
pub const ICON_TAB_WIDTH: f32 = 34.0;
/// Room egui_dock gives a tab's close button.
pub const CLOSE_BUTTON_WIDTH: f32 = 24.0;
/// egui_dock's padding on each side of a tab title.
pub const TITLE_PADDING: f32 = 8.0;

/// What the tab bars remember from one frame to the next.
#[derive(Debug, Default)]
pub struct TabBars {
    /// The tab under the pointer last frame.
    pub hovered: Option<Tab>,
    /// Every tab's full title as drawn last frame (for the tab list).
    pub names: Vec<(Tab, String)>,
    /// The width of each tab's full title text (measured when drawn).
    pub text_widths: Vec<(Tab, f32)>,
    /// The tab whose context menu was open last frame (its Close item needs
    /// the close button).
    pub menu_for: Option<Tab>,
    /// The tab whose context menu is drawn this frame.
    pub menu_now: Option<Tab>,
    /// The tabs that show their close button this frame.
    pub with_close: Vec<Tab>,
}

impl TabBars {
    /// The minimum width of `tab`'s button when its close button is hidden:
    /// the room the button takes when shown, so the tab keeps its width.
    pub fn reserved_width(&self, compact: &[Tab], tab: &Tab) -> Option<f32> {
        if tab.is_permanent() || self.with_close.contains(tab) || compact.contains(tab) {
            return None;
        }
        let text = self.text_widths.iter().find(|(t, _)| t == tab)?.1;
        Some(text + 2.0 * TITLE_PADDING + CLOSE_BUTTON_WIDTH)
    }
}

/// The tabs that show their close button: the active tab of every leaf, the
/// hovered one (unless it is drawn as an icon) and the one whose context
/// menu is open.
pub fn tabs_with_close(
    dock: &DockState<Tab>,
    compact: &[Tab],
    hovered: Option<&Tab>,
    menu_for: Option<&Tab>,
) -> Vec<Tab> {
    let mut out: Vec<Tab> = dock
        .iter_all_nodes()
        .filter_map(|(_, n)| match n {
            Node::Leaf(l) => l.tabs.get(l.active.0).cloned(),
            _ => None,
        })
        .collect();
    if let Some(t) = hovered
        && !compact.contains(t)
        && !out.contains(t)
    {
        out.push(t.clone());
    }
    if let Some(t) = menu_for
        && !out.contains(t)
    {
        out.push(t.clone());
    }
    out.retain(|t| !t.is_permanent());
    out
}

/// The tab buttons drawn as icons in crowded tab bars of the main surface,
/// grouped by tab bar: `(every tab of the bar, its active tab)`.
pub fn crowded_bars(dock: &DockState<Tab>, compact: &[Tab]) -> Vec<(Vec<Tab>, Tab)> {
    dock.iter_all_nodes()
        .filter_map(|(_, n)| match n {
            Node::Leaf(l) if l.tabs.iter().any(|t| compact.contains(t)) => {
                Some((l.tabs.clone(), l.tabs.get(l.active.0)?.clone()))
            }
            _ => None,
        })
        .collect()
}

/// The tab list buttons of crowded tab bars (left of the collapse chevron):
/// a menu naming every tab of the bar. Returns the tab picked.
pub fn tab_lists(ctx: &egui::Context, ui: &UiState) -> Option<Tab> {
    let mut picked = None;
    for (tabs, active) in crowded_bars(&ui.dock, &ui.compact_tabs) {
        let Some(bar) = tab_bar_rect(&ui.dock, &active) else {
            continue;
        };
        let size = Vec2::splat(bar.height() - 8.0);
        let chevron = if can_collapse(&ui.dock, &tabs[0]) {
            size.x + 4.0
        } else {
            0.0
        };
        let pos = egui::pos2(bar.max.x - chevron - size.x - 4.0, bar.min.y + 4.0);
        egui::Area::new(egui::Id::unique(("dock_tab_list", &tabs[0])))
            .order(egui::Order::Middle)
            .fixed_pos(pos)
            .show(ctx, |a| {
                a.set_min_size(size);
                let r = a.menu_button(egui::RichText::new(super::icons::LIST).size(13.0), |m| {
                    for t in &tabs {
                        let full = ui
                            .tab_bars
                            .names
                            .iter()
                            .find(|(x, _)| x == t)
                            .map_or_else(|| format!("{t:?}"), |(_, n)| n.clone());
                        if m.selectable_label(*t == active, full).clicked() {
                            picked = Some(t.clone());
                            m.close();
                        }
                    }
                });
                r.response.on_hover_text("All tabs of this panel, by name");
            });
    }
    picked
}

/// Height a collapsed panel keeps: its tab bar and the separator.
pub const COLLAPSED_HEIGHT: f32 = 32.0;

/// A panel collapsed to its tab bar.
#[derive(Clone, Debug, PartialEq)]
pub struct Collapsed {
    /// A tab of the collapsed panel (identifies its leaf).
    pub tab: Tab,
    /// The split fraction to restore when it opens.
    pub restore: f32,
    /// The fraction set while collapsed (a different one means the user
    /// dragged the separator).
    pub set: f32,
}

/// The vertical split holding the leaf at `leaf` and whether the leaf is its
/// bottom side.
fn vertical_parent(dock: &DockState<Tab>, leaf: NodeIndex) -> Option<(NodeIndex, bool)> {
    let parent = leaf.parent()?;
    let tree = dock.main_surface();
    match &tree[parent] {
        Node::Vertical(_) => Some((parent, parent.right() == leaf)),
        _ => None,
    }
}

/// Can the panel showing `tab` be collapsed (stacked above or below another
/// panel, and not the scene view)?
pub fn can_collapse(dock: &DockState<Tab>, tab: &Tab) -> bool {
    let Some((leaf, _)) = dock.find_main_surface_tab(tab) else {
        return false;
    };
    let scene = dock.main_surface()[leaf]
        .get_leaf()
        .is_some_and(|l| l.tabs.contains(&Tab::Scene));
    !scene && vertical_parent(dock, leaf).is_some()
}

/// Is the panel showing `tab` collapsed?
pub fn is_collapsed(ui: &UiState, tab: &Tab) -> bool {
    let Some((leaf, _)) = ui.dock.find_main_surface_tab(tab) else {
        return false;
    };
    ui.collapsed_panels.iter().any(|c| {
        ui.dock
            .find_main_surface_tab(&c.tab)
            .is_some_and(|(l, _)| l == leaf)
    })
}

/// The fraction that leaves the `bottom` (or top) side of a split `height`
/// points tall at [`COLLAPSED_HEIGHT`].
fn collapsed_fraction(height: f32, bottom: bool) -> f32 {
    let share = (COLLAPSED_HEIGHT / height.max(COLLAPSED_HEIGHT * 2.0)).clamp(0.0, 0.5);
    if bottom { 1.0 - share } else { share }
}

/// Collapses the panel showing `tab` to its tab bar, or opens it again.
/// Returns whether anything changed.
pub fn toggle(ui: &mut UiState, tab: &Tab) -> bool {
    if is_collapsed(ui, tab) {
        expand(ui, tab)
    } else {
        collapse(ui, tab)
    }
}

/// Collapses the panel showing `tab` to its tab bar.
pub fn collapse(ui: &mut UiState, tab: &Tab) -> bool {
    if !can_collapse(&ui.dock, tab) || is_collapsed(ui, tab) {
        return false;
    }
    let Some((leaf, _)) = ui.dock.find_main_surface_tab(tab) else {
        return false;
    };
    let Some((parent, bottom)) = vertical_parent(&ui.dock, leaf) else {
        return false;
    };
    let tree = ui.dock.main_surface_mut();
    let Node::Vertical(split) = &mut tree[parent] else {
        return false;
    };
    let height = split.rect().height();
    let restore = split.fraction;
    let set = collapsed_fraction(if height.is_finite() { height } else { 600.0 }, bottom);
    split.fraction = set;
    ui.collapsed_panels.push(Collapsed {
        tab: tab.clone(),
        restore,
        set,
    });
    true
}

/// Opens the collapsed panel showing `tab`.
pub fn expand(ui: &mut UiState, tab: &Tab) -> bool {
    let Some((leaf, _)) = ui.dock.find_main_surface_tab(tab) else {
        return false;
    };
    let Some(i) = ui.collapsed_panels.iter().position(|c| {
        ui.dock
            .find_main_surface_tab(&c.tab)
            .is_some_and(|(l, _)| l == leaf)
    }) else {
        return false;
    };
    let c = ui.collapsed_panels.remove(i);
    if let Some((parent, _)) = vertical_parent(&ui.dock, leaf)
        && let Node::Vertical(split) = &mut ui.dock.main_surface_mut()[parent]
    {
        split.fraction = c.restore;
    }
    true
}

/// Keeps collapsed panels at their tab bar's height as the window changes
/// (before the dock is drawn). A panel whose separator the user dragged, or
/// that was moved out of its split, is no longer collapsed.
pub fn enforce(ui: &mut UiState) {
    let mut keep = Vec::new();
    for mut c in std::mem::take(&mut ui.collapsed_panels) {
        let Some((leaf, _)) = ui.dock.find_main_surface_tab(&c.tab) else {
            continue;
        };
        let Some((parent, bottom)) = vertical_parent(&ui.dock, leaf) else {
            continue;
        };
        let Node::Vertical(split) = &mut ui.dock.main_surface_mut()[parent] else {
            continue;
        };
        if (split.fraction - c.set).abs() > 1e-4 {
            // Dragged open by hand.
            continue;
        }
        let height = split.rect().height();
        if height.is_finite() && height > 0.0 {
            c.set = collapsed_fraction(height, bottom);
            split.fraction = c.set;
        }
        keep.push(c);
    }
    ui.collapsed_panels = keep;
    adopt_collapsed(ui);
}

/// The share a panel opened from a collapse that was not recorded (a
/// layout saved collapsed, a panel dragged down to its tab bar) gets.
const REOPEN_SHARE: f32 = 0.28;

/// Panels at their tab bar's height that are not recorded as collapsed (a
/// layout saved while collapsed and restored in a new session, or a panel
/// dragged down to its tabs) count as collapsed, so a click on one of their
/// tabs or the chevron opens them.
fn adopt_collapsed(ui: &mut UiState) {
    let mut found = Vec::new();
    for (_, node) in ui.dock.iter_all_nodes() {
        if let Node::Leaf(leaf) = node
            && let Some(tab) = leaf.tabs.first()
            && can_collapse(&ui.dock, tab)
        {
            found.push(tab.clone());
        }
    }
    for tab in found {
        if is_collapsed(ui, &tab) {
            continue;
        }
        let Some((leaf, _)) = ui.dock.find_main_surface_tab(&tab) else {
            continue;
        };
        let Some((parent, bottom)) = vertical_parent(&ui.dock, leaf) else {
            continue;
        };
        let Node::Vertical(split) = &ui.dock.main_surface()[parent] else {
            continue;
        };
        // From the split's fraction (the leaf's rect is last frame's, still
        // small the frame after a panel was opened).
        let share = if bottom {
            1.0 - split.fraction
        } else {
            split.fraction
        };
        let h = split.rect().height() * share;
        if !(h.is_finite() && h > 0.0 && h <= COLLAPSED_HEIGHT + 4.0) {
            continue;
        }
        ui.collapsed_panels.push(Collapsed {
            tab,
            restore: if bottom {
                1.0 - REOPEN_SHARE
            } else {
                REOPEN_SHARE
            },
            set: split.fraction,
        });
    }
}

/// The panel under the scene view (Assets, Console…) if the layout has one:
/// the first collapsible panel holding one of those tabs.
pub fn bottom_panel_tab(dock: &DockState<Tab>) -> Option<Tab> {
    [Tab::Assets, Tab::Console, Tab::Library, Tab::Profiler]
        .into_iter()
        .find(|t| can_collapse(dock, t))
}

/// The tabs whose title shows as an icon only this frame: the inactive tabs of
/// every leaf whose full titles do not fit its width. `full_width` is the width
/// of a tab's button with its full title.
pub fn compact_tabs(dock: &DockState<Tab>, full_width: impl Fn(&Tab) -> f32) -> Vec<Tab> {
    let mut out = Vec::new();
    for (_, node) in dock.iter_all_nodes() {
        let Node::Leaf(leaf) = node else {
            continue;
        };
        let width = leaf.rect.width();
        if !width.is_finite() || leaf.tabs.len() < 2 {
            continue;
        }
        let needed: f32 = leaf.tabs.iter().map(&full_width).sum();
        if needed > width - 8.0 {
            out.extend(
                leaf.tabs
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != leaf.active.0)
                    .map(|(_, t)| t.clone()),
            );
        }
    }
    out
}

/// The fewest characters of its name a document tab keeps in a crowded bar.
pub const MIN_NAME_CHARS: usize = 4;
/// Room per character of a tab title (the button font is about 7 px wide
/// per character at the default scale).
const CHAR_WIDTH: f32 = 7.5;
/// Room of a tab's icon and the double space after it.
const ICON_WIDTH: f32 = 24.0;

/// Is `tab` one of many open documents whose icons look alike (scripts,
/// graphs, sequences)? A crowded bar shortens their names instead of
/// hiding them.
pub fn is_document(tab: &Tab) -> bool {
    matches!(
        tab,
        Tab::Script(_) | Tab::AnimGraph(_) | Tab::MaterialGraph(_) | Tab::Sequence(_)
    )
}

/// How many characters of its name each compact document tab shows: the
/// bar's room left after the active tab and the icon-only tabs, shared out
/// (at least [`MIN_NAME_CHARS`]).
pub fn document_name_chars(
    dock: &DockState<Tab>,
    compact: &[Tab],
    full_width: impl Fn(&Tab) -> f32,
) -> Vec<(Tab, usize)> {
    let mut out = Vec::new();
    for (_, node) in dock.iter_all_nodes() {
        let Node::Leaf(leaf) = node else {
            continue;
        };
        let docs: Vec<&Tab> = leaf
            .tabs
            .iter()
            .filter(|t| compact.contains(t) && is_document(t))
            .collect();
        if docs.is_empty() {
            continue;
        }
        let fixed: f32 = leaf
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                if i == leaf.active.0 {
                    full_width(t)
                } else if docs.contains(&t) {
                    0.0
                } else {
                    ICON_TAB_WIDTH
                }
            })
            .sum();
        let width = leaf.rect.width();
        let per = if width.is_finite() {
            (width - 8.0 - fixed) / docs.len() as f32
        } else {
            0.0
        };
        let chars = ((per - 2.0 * TITLE_PADDING - ICON_WIDTH) / CHAR_WIDTH).floor();
        let chars = if chars.is_finite() && chars > 0.0 {
            (chars as usize).max(MIN_NAME_CHARS)
        } else {
            MIN_NAME_CHARS
        };
        out.extend(docs.into_iter().map(|t| (t.clone(), chars)));
    }
    out
}

/// A document tab's title shortened to `chars` characters of its name: the
/// icon stays, a file extension goes, a cut name ends in "…" and the
/// unsaved mark (" ●") stays.
pub fn short_title(full: &str, chars: usize) -> String {
    let (icon, rest) = full.split_once("  ").unwrap_or(("", full));
    let (name, dirty) = match rest.strip_suffix(" ●") {
        Some(n) => (n, " ●"),
        None => (rest, ""),
    };
    let stem = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.contains(' ') => stem,
        _ => name,
    };
    let chars = chars.max(1);
    let short: String = if stem.chars().count() > chars {
        let mut s: String = stem.chars().take(chars).collect();
        s.push('…');
        s
    } else {
        stem.to_string()
    };
    if icon.is_empty() {
        format!("{short}{dirty}")
    } else {
        format!("{icon}  {short}{dirty}")
    }
}

/// A tab's title reduced to its icon (the text before the first double space).
pub fn icon_title(full: &str) -> String {
    match full.split_once("  ") {
        Some((icon, _)) if !icon.is_empty() => icon.to_string(),
        _ => full.chars().take(3).collect(),
    }
}

/// The rect of the tab bar of the leaf showing `tab`.
pub fn tab_bar_rect(dock: &DockState<Tab>, tab: &Tab) -> Option<Rect> {
    let (leaf, _) = dock.find_main_surface_tab(tab)?;
    let l = dock.main_surface()[leaf].get_leaf()?;
    let bar = Rect::from_min_max(l.rect.min, egui::pos2(l.rect.max.x, l.viewport.min.y));
    (bar.is_finite() && bar.height() > 4.0).then_some(bar)
}

/// The collapse chevrons at the right end of every collapsible panel's tab
/// bar. Returns the tab of a panel whose chevron was clicked.
pub fn chevrons(ctx: &egui::Context, ui: &UiState) -> Option<Tab> {
    let mut clicked = None;
    let mut seen = Vec::new();
    for (_, node) in ui.dock.iter_all_nodes() {
        let Node::Leaf(leaf) = node else {
            continue;
        };
        let Some(tab) = leaf.tabs.first() else {
            continue;
        };
        if !can_collapse(&ui.dock, tab) || seen.contains(tab) {
            continue;
        }
        seen.push(tab.clone());
        let Some(bar) = tab_bar_rect(&ui.dock, tab) else {
            continue;
        };
        let collapsed = is_collapsed(ui, tab);
        let (_, bottom) = ui
            .dock
            .find_main_surface_tab(tab)
            .and_then(|(l, _)| vertical_parent(&ui.dock, l))
            .unwrap_or((NodeIndex::root(), true));
        // A bottom panel collapses down, a top one up.
        let icon = match (collapsed, bottom) {
            (false, true) | (true, false) => super::icons::CARET_DOWN,
            _ => super::icons::CARET_UP,
        };
        let tip = if collapsed {
            "Open this panel"
        } else {
            "Collapse this panel to its tabs (more room for the scene view); click a tab to open it again"
        };
        let size = Vec2::splat(bar.height() - 8.0);
        let pos = egui::pos2(bar.max.x - size.x - 4.0, bar.min.y + 4.0);
        egui::Area::new(egui::Id::unique(("dock_collapse", tab)))
            .order(egui::Order::Middle)
            .fixed_pos(pos)
            .show(ctx, |a| {
                let r = a
                    .add(
                        egui::Button::new(egui::RichText::new(icon).size(13.0))
                            .frame(false)
                            .min_size(size),
                    )
                    .on_hover_text(tip);
                if r.clicked() {
                    clicked = Some(tab.clone());
                }
            });
    }
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::layouts::default_layout_for;

    fn ui_with_default(screen: Vec2) -> UiState {
        UiState {
            dock: default_layout_for(screen),
            ..Default::default()
        }
    }

    #[test]
    fn the_bottom_panel_collapses_and_opens_again() {
        let mut ui = ui_with_default(Vec2::new(1366.0, 768.0));
        assert_eq!(bottom_panel_tab(&ui.dock), Some(Tab::Assets));
        assert!(!can_collapse(&ui.dock, &Tab::Scene));
        assert!(
            !can_collapse(&ui.dock, &Tab::Hierarchy),
            "a full-height column"
        );
        let (leaf, _) = ui.dock.find_main_surface_tab(&Tab::Assets).unwrap();
        let (parent, bottom) = vertical_parent(&ui.dock, leaf).unwrap();
        assert!(bottom);
        let before = match &ui.dock.main_surface()[parent] {
            Node::Vertical(s) => s.fraction,
            _ => unreachable!(),
        };
        assert!(toggle(&mut ui, &Tab::Console), "any tab of the panel");
        assert!(is_collapsed(&ui, &Tab::Assets));
        let now = match &ui.dock.main_surface()[parent] {
            Node::Vertical(s) => s.fraction,
            _ => unreachable!(),
        };
        assert!(now > before);
        enforce(&mut ui);
        assert!(is_collapsed(&ui, &Tab::Assets));
        assert!(toggle(&mut ui, &Tab::Assets));
        assert!(!is_collapsed(&ui, &Tab::Assets));
        let after = match &ui.dock.main_surface()[parent] {
            Node::Vertical(s) => s.fraction,
            _ => unreachable!(),
        };
        assert_eq!(after, before);
    }

    #[test]
    fn dragging_the_separator_opens_a_collapsed_panel() {
        let mut ui = ui_with_default(Vec2::new(1366.0, 768.0));
        collapse(&mut ui, &Tab::Assets);
        let (leaf, _) = ui.dock.find_main_surface_tab(&Tab::Assets).unwrap();
        let (parent, _) = vertical_parent(&ui.dock, leaf).unwrap();
        if let Node::Vertical(s) = &mut ui.dock.main_surface_mut()[parent] {
            s.fraction = 0.6;
        }
        enforce(&mut ui);
        assert!(!is_collapsed(&ui, &Tab::Assets));
    }

    #[test]
    fn a_panel_restored_at_its_tab_bar_height_counts_as_collapsed() {
        let mut ui = ui_with_default(Vec2::new(1366.0, 768.0));
        let (leaf, _) = ui.dock.find_main_surface_tab(&Tab::Assets).unwrap();
        let (parent, _) = vertical_parent(&ui.dock, leaf).unwrap();
        // Laid out from a saved fraction from a saved fraction: the split 600 tall,
        // the panel 30 of it.
        if let Node::Vertical(s) = &mut ui.dock.main_surface_mut()[parent] {
            s.fraction = 0.95;
            s.rect = Rect::from_min_size(egui::pos2(0.0, 0.0), Vec2::new(800.0, 600.0));
        }
        enforce(&mut ui);
        assert!(is_collapsed(&ui, &Tab::Console));
        assert!(expand(&mut ui, &Tab::Console));
        let f = match &ui.dock.main_surface()[parent] {
            Node::Vertical(s) => s.fraction,
            _ => unreachable!(),
        };
        assert!((f - (1.0 - REOPEN_SHARE)).abs() < 1e-6, "{f}");
    }

    #[test]
    fn crowded_tab_bars_show_inactive_tabs_as_icons() {
        let mut dock = DockState::new(vec![Tab::Hierarchy, Tab::Assets, Tab::Library]);
        if let Node::Leaf(l) = &mut dock.main_surface_mut()[NodeIndex::root()] {
            l.rect = Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(300.0, 400.0));
        }
        let compact = compact_tabs(&dock, |_| 140.0);
        assert_eq!(compact, vec![Tab::Assets, Tab::Library]);
        assert!(compact_tabs(&dock, |_| 90.0).is_empty());
    }

    #[test]
    fn crowded_document_tabs_keep_the_start_of_their_names() {
        let scripts: Vec<Tab> = ["a.spk", "enemy_spawner.spk", "player_controller.spk"]
            .iter()
            .map(|p| Tab::Script(format!("scripts/{p}")))
            .collect();
        let mut tabs = vec![Tab::Scene];
        tabs.extend(scripts.clone());
        let mut dock = DockState::new(tabs);
        if let Node::Leaf(l) = &mut dock.main_surface_mut()[NodeIndex::root()] {
            l.rect = Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(400.0, 400.0));
        }
        let compact = compact_tabs(&dock, |_| 160.0);
        assert_eq!(compact, scripts, "the inactive scripts are compact");
        let chars = document_name_chars(&dock, &compact, |_| 160.0);
        assert_eq!(chars.len(), 3);
        let n = chars[0].1;
        assert!(n >= MIN_NAME_CHARS, "{n}");
        // 400 px: 160 for the Scene tab, the rest shared by three names.
        assert!(n < 10, "{n}");
        // Even a bar with no room keeps a few letters.
        if let Node::Leaf(l) = &mut dock.main_surface_mut()[NodeIndex::root()] {
            l.rect = Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(170.0, 400.0));
        }
        let chars = document_name_chars(&dock, &compact, |_| 160.0);
        assert!(chars.iter().all(|(_, n)| *n == MIN_NAME_CHARS));
        assert_eq!(short_title("X  enemy_spawner.spk ●", 5), "X  enemy… ●");
        assert_eq!(short_title("X  a.spk", 5), "X  a");
        assert_eq!(short_title("X  Level.anim", 9), "X  Level");
        assert!(!is_document(&Tab::Console));
    }

    #[test]
    fn close_buttons_show_on_active_hovered_and_menu_tabs_only() {
        let dock = DockState::new(vec![
            Tab::Hierarchy,
            Tab::Assets,
            Tab::Library,
            Tab::Console,
        ]);
        let with = tabs_with_close(&dock, &[], None, None);
        assert_eq!(with, vec![Tab::Hierarchy]);
        let with = tabs_with_close(&dock, &[], Some(&Tab::Assets), None);
        assert_eq!(with, vec![Tab::Hierarchy, Tab::Assets]);
        // An icon-only tab gets no close button from hovering...
        let compact = [Tab::Assets, Tab::Library];
        let with = tabs_with_close(&dock, &compact, Some(&Tab::Assets), None);
        assert_eq!(with, vec![Tab::Hierarchy]);
        // ...but does while its context menu (with Close) is open.
        let with = tabs_with_close(&dock, &compact, None, Some(&Tab::Library));
        assert_eq!(with, vec![Tab::Hierarchy, Tab::Library]);
        // The scene view never closes.
        let dock = DockState::new(vec![Tab::Scene]);
        assert!(tabs_with_close(&dock, &[], Some(&Tab::Scene), None).is_empty());
    }

    #[test]
    fn a_hidden_close_button_keeps_its_room() {
        let bars = TabBars {
            text_widths: vec![(Tab::Assets, 50.0), (Tab::Console, 60.0)],
            with_close: vec![Tab::Console],
            ..Default::default()
        };
        assert_eq!(
            bars.reserved_width(&[], &Tab::Assets),
            Some(50.0 + 2.0 * TITLE_PADDING + CLOSE_BUTTON_WIDTH)
        );
        // Shown (egui_dock sizes it), icon-only or never measured: no override.
        assert_eq!(bars.reserved_width(&[], &Tab::Console), None);
        assert_eq!(bars.reserved_width(&[Tab::Assets], &Tab::Assets), None);
        assert_eq!(bars.reserved_width(&[], &Tab::Library), None);
    }
}
