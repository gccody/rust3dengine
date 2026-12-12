//! Top-level layout: the title/menu bar with play controls, the dockable
//! panel area and the status bar.

use egui::{Align, Color32, CornerRadius, Layout, RichText, Stroke, Ui, WidgetText};
use egui_dock::tab_viewer::OnCloseResponse;
use egui_dock::{DockArea, DockState, Style, TabViewer};

use super::assets::{self, Thumbnails};
use super::commands::{self, Command};
use super::icons;
use super::state::{Action, Dialog, PendingAction, Tab, UiState};
use super::theme::PALETTE;
use super::{
    console, debugger, dialogs, hierarchy, inspector, scene_settings, script_editor, search_panel,
    viewport, widgets,
};
use crate::core::EditorCore;

struct Tabs<'a> {
    ctx: egui::Context,
    core: &'a mut EditorCore,
    ui: &'a mut UiState,
    thumbs: &'a mut Thumbnails,
}

impl Tabs<'_> {
    /// A tab's title with its full name.
    fn full_title(&mut self, tab: &Tab) -> WidgetText {
        match tab {
            Tab::Scene => {
                let t = format!("{}  Scene", icons::CUBE);
                if self.core.is_playing() {
                    RichText::new(format!("{t}  ▶"))
                        .color(PALETTE.accent)
                        .into()
                } else {
                    t.into()
                }
            }
            Tab::Hierarchy => format!("{}  Hierarchy", icons::TREE_STRUCTURE).into(),
            Tab::Inspector => format!("{}  Inspector", icons::SLIDERS_HORIZONTAL).into(),
            Tab::World => format!("{}  Scene Settings", icons::GLOBE_HEMISPHERE_WEST).into(),
            Tab::Assets => format!("{}  Assets", icons::FOLDER_OPEN).into(),
            Tab::Search => format!("{}  Search", icons::MAGNIFYING_GLASS).into(),
            Tab::History => format!("{}  Undo History", icons::CLOCK).into(),
            Tab::Docs => format!("{}  Documentation", icons::BOOK_OPEN).into(),
            Tab::Library => format!("{}  Starter Content", icons::PACKAGE).into(),
            Tab::Connections => format!("{}  Connections", icons::LINK).into(),
            Tab::Saves => format!("{}  Saves", icons::FLOPPY_DISK).into(),
            Tab::Tests => format!("{}  Tests", icons::CHECK_CIRCLE).into(),
            Tab::Profiler => {
                let t = format!("{}  Profiler", icons::CHART_BAR);
                if self.core.profiler.is_recording() {
                    RichText::new(format!("{t}  {}", icons::RECORD))
                        .color(PALETTE.error)
                        .into()
                } else {
                    t.into()
                }
            }
            Tab::Console => {
                let seen = self.ui.console.seen_seq;
                let errors = self
                    .core
                    .log
                    .entries()
                    .filter(|e| e.seq > seen && e.level == ember_runtime::LogLevel::Error)
                    .count();
                if errors > 0 {
                    RichText::new(format!("{}  Console  {}", icons::TERMINAL_WINDOW, errors))
                        .color(PALETTE.error)
                        .into()
                } else {
                    format!("{}  Console", icons::TERMINAL_WINDOW).into()
                }
            }
            Tab::Script(p) => script_editor::title(self.ui, p).into(),
            Tab::AnimGraph(p) => super::anim_graph_ui::title(self.ui, p).into(),
            Tab::MaterialGraph(p) => super::material_graph_ui::title(self.ui, p).into(),
            Tab::Sequence(p) => super::sequence_ui::title(self.ui, p).into(),
            Tab::Debug => {
                let t = format!("{}  Debug", icons::BUG);
                if self.core.is_debug_paused() {
                    RichText::new(format!("{t}  {}", icons::PAUSE))
                        .color(debugger::EXEC_ARROW)
                        .into()
                } else {
                    t.into()
                }
            }
        }
    }
}

impl Tabs<'_> {
    /// Closes `tab` the way its close button would (asking first about
    /// unsaved changes).
    fn close_from_bar(&mut self, tab: &mut Tab) {
        if matches!(self.on_close(tab), OnCloseResponse::Close) {
            self.ui.tab_close_requests.push(tab.clone());
        }
    }
}

impl TabViewer for Tabs<'_> {
    type Tab = Tab;

    fn id(&mut self, tab: &mut Tab) -> egui::Id {
        egui::Id::unique(("dock_tab", &*tab))
    }

    fn title(&mut self, tab: &mut Tab) -> WidgetText {
        let full = self.full_title(tab);
        if self.ui.compact_tabs.contains(tab) {
            let text = full.text().to_string();
            // Documents look alike: they keep the start of their names.
            if let Some((_, n)) = self.ui.compact_name_chars.iter().find(|(t, _)| t == tab) {
                return super::dock_fit::short_title(&text, *n).into();
            }
            // A crowded tab bar: the icon (the name is in the tooltip).
            return super::dock_fit::icon_title(&text).into();
        }
        // Measured for the room a hidden close button keeps.
        let font = egui::TextStyle::Button.resolve(&self.ctx.global_style());
        let width = self
            .ctx
            .fonts_mut(|f| f.layout_no_wrap(full.text().to_string(), font, Color32::WHITE))
            .size()
            .x;
        let widths = &mut self.ui.tab_bars.text_widths;
        match widths.iter_mut().find(|(t, _)| t == tab) {
            Some((_, w)) => *w = width,
            None => widths.push((tab.clone(), width)),
        }
        full
    }

    fn tab_style_override(
        &self,
        tab: &Tab,
        global: &egui_dock::TabStyle,
    ) -> Option<egui_dock::TabStyle> {
        // An icon-only tab is as narrow as its icon: a crowded bar fits
        // more of them before any scroll out of sight.
        if self.ui.compact_tabs.contains(tab) && !self.is_closeable(tab) {
            return Some(egui_dock::TabStyle {
                minimum_width: Some(super::dock_fit::ICON_TAB_WIDTH),
                ..global.clone()
            });
        }
        let reserved = self
            .ui
            .tab_bars
            .reserved_width(&self.ui.compact_tabs, tab)?;
        Some(egui_dock::TabStyle {
            minimum_width: Some(global.minimum_width.unwrap_or(0.0).max(reserved)),
            ..global.clone()
        })
    }

    fn on_tab_button(&mut self, tab: &mut Tab, response: &egui::Response) {
        self.ui.dock_tab_rects.push((tab.clone(), response.rect));
        let full = self.full_title(tab).text().to_string();
        self.ui.tab_bars.names.push((tab.clone(), full.clone()));
        // A tab without its close button (an icon in a crowded bar) still
        // closes with a middle click.
        if response.middle_clicked() && !tab.is_permanent() && !self.is_closeable(tab) {
            self.close_from_bar(tab);
        }
        if self.ui.compact_tabs.contains(tab) {
            let name = full.split_once("  ").map_or(full.as_str(), |(_, n)| n);
            response.clone().on_hover_text(name);
        } else {
            let w = response.rect.width();
            match self.ui.tab_full_widths.iter_mut().find(|(t, _)| t == tab) {
                Some((_, old)) => *old = w,
                None => self.ui.tab_full_widths.push((tab.clone(), w)),
            }
        }
        if response.double_clicked() {
            self.ui.maximize_request = Some(tab.clone());
        } else if response.clicked() {
            // A tab of a collapsed panel opens it (checked once the dock is
            // back in `UiState`: it is taken out while it is drawn).
            self.ui.expand_request = Some(tab.clone());
        }
    }

    fn ui(&mut self, u: &mut Ui, tab: &mut Tab) {
        // Remember where the panel was drawn (an undocked panel is its own
        // window): presses there hand the keyboard to it.
        super::focus::record_panel(self.ui, u.layer_id(), tab);
        // Lay panels out within what is visible: the dock can hand a tab a
        // region wider than its clip rect, and content would then run off
        // the right edge (and keep the panel wide on later frames).
        let visible = (u.clip_rect().right() - u.max_rect().left()).max(60.0);
        if visible < u.max_rect().width() {
            u.set_max_width(visible);
        }
        let body = u.max_rect().intersect(u.clip_rect());
        // A panel collapsed to its tab bar (or squeezed to nothing) draws no
        // body: panels lay themselves out assuming some room.
        if u.max_rect().height() < 24.0 {
            return;
        }
        let painter = u.painter().clone();
        match tab {
            Tab::Scene => viewport::show(u, self.core, self.ui),
            Tab::Hierarchy => hierarchy::show(u, self.core, self.ui),
            Tab::Inspector => {
                inspector::show(u, self.core, self.ui);
                super::inspector_drop::show(u, self.core, self.ui, body);
            }
            Tab::World => scene_settings::show(u, self.core, self.ui),
            Tab::Assets => assets::show(u, self.core, self.ui, self.thumbs),
            Tab::Console => console::show(u, self.core, self.ui),
            Tab::Debug => debugger::show(u, self.core, self.ui),
            Tab::Search => search_panel::show(u, self.core, self.ui),
            Tab::History => super::history_panel::show(u, self.core, self.ui),
            Tab::Docs => super::doc_viewer::panel(u, self.core, self.ui),
            Tab::Library => super::library::show(u, self.core, self.ui),
            Tab::Profiler => super::profiler_panel::show(u, self.core, self.ui),
            Tab::Connections => super::connections_panel::show(u, self.core, self.ui),
            Tab::Saves => super::saves_panel::show(u, self.core, self.ui),
            Tab::Tests => super::test_panel::show(u, self.core, self.ui),
            Tab::Script(p) => {
                let p = p.clone();
                script_editor::show(u, self.core, self.ui, &p);
            }
            Tab::AnimGraph(p) => {
                let p = p.clone();
                super::anim_graph_ui::show(u, self.core, self.ui, &p);
            }
            Tab::MaterialGraph(p) => {
                let p = p.clone();
                super::material_graph_ui::show(u, self.core, self.ui, &p);
            }
            Tab::Sequence(p) => {
                let p = p.clone();
                super::sequence_ui::show(u, self.core, self.ui, &p);
            }
        }
        // A subtle outline marks the panel that owns the keyboard (the
        // last one clicked): its keys go there.
        if super::focus::has_keyboard(self.ui, tab) && body.is_positive() {
            let stroke = Stroke::new(1.0, PALETTE.accent.gamma_multiply(0.45));
            painter.rect_stroke(
                body.shrink(0.5),
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
        }
    }

    fn is_closeable(&self, tab: &Tab) -> bool {
        !tab.is_permanent() && self.ui.tab_bars.with_close.contains(tab)
    }

    fn on_close(&mut self, tab: &mut Tab) -> OnCloseResponse {
        if let Tab::Script(p) = tab
            && self.ui.scripts.get(p.as_str()).is_some_and(|d| d.dirty())
        {
            self.ui.dialog = Some(Dialog::CloseScript(p.clone()));
            return OnCloseResponse::Ignore;
        }
        if let Tab::Script(p) = tab {
            self.ui.scripts.remove(p.as_str());
        }
        // A graph's last edit is written before its panel closes.
        if let Tab::AnimGraph(p) = tab
            && let Some(mut doc) = self.ui.anim_graphs.remove(p.as_str())
            && let Err(e) = doc.commit(self.core)
        {
            self.ui.error(format!("{p}: {e}"));
        }
        if let Tab::MaterialGraph(p) = tab
            && let Some(mut doc) = self.ui.material_graphs.remove(p.as_str())
            && let Err(e) = doc.commit(self.core)
        {
            self.ui.error(format!("{p}: {e}"));
        }
        if let Tab::Sequence(p) = tab
            && let Some(mut doc) = self.ui.sequences.remove(p.as_str())
            && let Err(e) = doc.commit(self.core)
        {
            self.ui.error(format!("{p}: {e}"));
        }
        if !tab.is_document() {
            // Where it comes back from (and where it will be).
            let full = self.full_title(tab).text().to_string();
            let name = full.split_once("  ").map_or(full.as_str(), |(_, n)| n);
            self.ui.status(format!(
                "Closed {name}: the View menu shows it again where it was (View › Reset Layout to Default puts every panel back)"
            ));
        }
        OnCloseResponse::Close
    }

    fn scroll_bars(&self, _tab: &Tab) -> [bool; 2] {
        [false, false]
    }

    fn clear_background(&self, tab: &Tab) -> bool {
        !matches!(tab, Tab::Scene)
    }

    fn context_menu(&mut self, u: &mut Ui, tab: &mut Tab, path: egui_dock::NodePath) {
        // The tab keeps its close button (and so the menu's Close item)
        // while its menu is open.
        self.ui.tab_bars.menu_now = Some(tab.clone());
        if !path.surface.is_main() {
            if u.button(format!("{}  Dock in main window", icons::ARROW_SQUARE_IN))
                .clicked()
            {
                self.ui.dock_window_requests.push(path.surface);
                u.close();
            }
            u.separator();
        }
        if let Tab::AnimGraph(p) | Tab::MaterialGraph(p) | Tab::Sequence(p) = tab {
            if u.button(format!("{}  Show in Assets", icons::FOLDER_OPEN))
                .clicked()
            {
                assets::reveal(self.ui, p);
                u.close();
            }
            if u.button(format!("{}  Copy path", icons::COPY)).clicked() {
                u.ctx().copy_text(p.clone());
                u.close();
            }
        }
        if let Tab::Script(p) = tab {
            if u.button(format!("{}  Save", icons::FLOPPY_DISK)).clicked() {
                let p = p.clone();
                script_editor::save(self.core, self.ui, &p);
                u.close();
            }
            if u.button(format!("{}  Copy path", icons::COPY)).clicked() {
                u.ctx().copy_text(p.clone());
                u.close();
            }
        }
    }
}

fn dock_style(ctx: &egui::Context) -> Style {
    let mut s = Style::from_egui(&ctx.global_style());
    let p = PALETTE;
    s.main_surface_border_stroke = Stroke::NONE;
    s.separator.width = 2.0;
    s.separator.extra_interact_width = 6.0;
    // The smallest a panel can be dragged to: its tab bar, so a panel under
    // the scene view can collapse to it (`dock_fit`); the default 175 would
    // clamp a collapsed panel open again.
    s.separator.extra = super::dock_fit::COLLAPSED_HEIGHT;
    s.separator.color_idle = p.bg_deep;
    s.separator.color_hovered = p.accent.gamma_multiply(0.7);
    s.separator.color_dragged = p.accent;
    s.tab_bar.bg_fill = p.bg_deep;
    s.tab_bar.height = 30.0;
    s.tab_bar.hline_color = p.bg_raised;
    s.tab_bar.corner_radius = CornerRadius::ZERO;
    for st in [&mut s.tab.inactive, &mut s.tab.inactive_with_kb_focus] {
        st.bg_fill = p.bg_deep;
        st.text_color = p.text_faint;
        st.outline_color = Color32::TRANSPARENT;
        st.corner_radius = CornerRadius {
            nw: 6,
            ne: 6,
            sw: 0,
            se: 0,
        };
    }
    for st in [&mut s.tab.active, &mut s.tab.active_with_kb_focus] {
        st.bg_fill = p.bg_panel;
        st.text_color = p.text;
        st.outline_color = Color32::TRANSPARENT;
        st.corner_radius = CornerRadius {
            nw: 6,
            ne: 6,
            sw: 0,
            se: 0,
        };
    }
    for st in [&mut s.tab.focused, &mut s.tab.focused_with_kb_focus] {
        st.bg_fill = p.bg_panel;
        st.text_color = Color32::WHITE;
        st.outline_color = Color32::TRANSPARENT;
        st.corner_radius = CornerRadius {
            nw: 6,
            ne: 6,
            sw: 0,
            se: 0,
        };
    }
    s.tab.hovered.bg_fill = p.bg_raised;
    s.tab.hovered.text_color = p.text;
    s.tab.hovered.outline_color = Color32::TRANSPARENT;
    s.tab.tab_body.bg_fill = p.bg_panel;
    s.tab.tab_body.stroke = Stroke::NONE;
    s.tab.tab_body.inner_margin = egui::Margin::same(6);
    s.tab.hline_below_active_tab_name = true;
    s.tab.minimum_width = Some(70.0);
    s.buttons.close_tab_color = p.text_faint;
    s.buttons.close_tab_active_color = p.text;
    s.buttons.close_tab_bg_fill = p.bg_hover;
    s.overlay.selection_color = p.accent.gamma_multiply(0.35);
    s
}

fn menu_bar(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    egui::MenuBar::new().ui(u, |m| {
        m.label(RichText::new(icons::FIRE).color(PALETTE.accent).size(16.0));
        m.menu_button("File", |m| {
            if m.button(format!("{}  New / Open Project…", icons::HOUSE))
                .on_hover_text("Opens the project launcher")
                .clicked()
            {
                commands::request(core, ui, PendingAction::OpenProject(None));
                m.close();
            }
            let current = core
                .project_dir
                .canonicalize()
                .unwrap_or_else(|_| core.project_dir.clone());
            let recent: Vec<std::path::PathBuf> = ui
                .prefs
                .recent_projects
                .iter()
                .filter(|p| **p != current)
                .cloned()
                .collect();
            m.add_enabled_ui(!recent.is_empty(), |m| {
                m.menu_button(format!("{}  Recent Projects", icons::CLOCK), |m| {
                    for p in recent.iter().take(10) {
                        let name = p
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        if m.button(name)
                            .on_hover_text(p.display().to_string())
                            .clicked()
                        {
                            commands::request(
                                core,
                                ui,
                                PendingAction::OpenProject(Some(p.clone())),
                            );
                            m.close();
                        }
                    }
                });
            });
            m.separator();
            commands::menu_item(m, Command::NewScene, core, ui);
            m.menu_button(format!("{}  Open Scene", icons::FOLDER_OPEN), |m| {
                let scenes: Vec<String> = ui
                    .assets
                    .files
                    .iter()
                    .filter(|p| p.ends_with(".scene.ron"))
                    .cloned()
                    .collect();
                if scenes.is_empty() {
                    m.label(RichText::new("No scenes in the project").color(PALETTE.text_faint));
                }
                for s in scenes {
                    let current = s == core.scene_path;
                    if m.add_enabled(!current, egui::Button::new(&s)).clicked() {
                        commands::request(core, ui, PendingAction::OpenScene(s));
                        m.close();
                    }
                }
            });
            m.separator();
            commands::menu_item(m, Command::Save, core, ui);
            commands::menu_item(m, Command::SaveAll, core, ui);
            commands::menu_item(m, Command::SaveAs, core, ui);
            commands::menu_item(m, Command::ReloadFromDisk, core, ui);
            commands::menu_item(m, Command::RecoverWork, core, ui);
            commands::menu_item(m, Command::CloseTab, core, ui);
            m.separator();
            commands::menu_item(m, Command::NewScript, core, ui);
            commands::menu_item(m, Command::NewMaterial, core, ui);
            commands::menu_item(m, Command::NewAnimGraph, core, ui);
            commands::menu_item(m, Command::NewMaterialGraph, core, ui);
            commands::menu_item(m, Command::NewMaterialFunction, core, ui);
            commands::menu_item(m, Command::NewSequence, core, ui);
            commands::menu_item(m, Command::NewDataAsset, core, ui);
            m.separator();
            commands::menu_item(m, Command::Import, core, ui);
            commands::menu_item(m, Command::Export, core, ui);
            commands::menu_item(m, Command::RenderSequence, core, ui);
            m.separator();
            commands::menu_item(m, Command::ProjectSettings, core, ui);
            commands::menu_item(m, Command::InputActions, core, ui);
            commands::menu_item(m, Command::Preferences, core, ui);
            m.separator();
            if m.button(format!("{}  Quit", icons::X)).clicked() {
                commands::request(core, ui, PendingAction::Quit);
                m.close();
            }
        });
        m.menu_button("Edit", |m| {
            // In a script tab Undo and Redo act on its text (or on a
            // rename across files that wrote it); elsewhere on the scene.
            let ctx = m.ctx().clone();
            for (cmd, icon, redo) in [
                (Command::Undo, icons::ARROW_U_UP_LEFT, false),
                (Command::Redo, icons::ARROW_U_UP_RIGHT, true),
            ] {
                let label = format!(
                    "{icon}  {}",
                    script_editor::undo_menu_label(&ctx, core, ui, redo)
                );
                if m.add_enabled(
                    commands::enabled_in(cmd, &ctx, core, ui),
                    egui::Button::new(label).shortcut_text(cmd.shortcut_text(&ctx)),
                )
                .clicked()
                {
                    commands::run(cmd, &ctx, core, ui);
                    m.close();
                }
            }
            commands::menu_item(m, Command::ShowHistory, core, ui);
            m.separator();
            for c in [
                Command::Cut,
                Command::Copy,
                Command::Paste,
                Command::PasteAsChild,
                Command::Duplicate,
                Command::DuplicateArray,
                Command::Delete,
            ] {
                commands::menu_item(m, c, core, ui);
            }
            m.separator();
            for c in [
                Command::SelectAll,
                Command::Deselect,
                Command::Rename,
                Command::Frame,
                Command::LocalView,
            ] {
                commands::menu_item(m, c, core, ui);
            }
            m.separator();
            for c in [
                Command::Group,
                Command::NewFolder,
                Command::MoveToNewFolder,
                Command::ToggleLock,
                Command::ToggleSelectAsGroup,
            ] {
                commands::menu_item(m, c, core, ui);
            }
            m.separator();
            m.menu_button(format!("{}  Arrange", icons::ARROWS_LEFT_RIGHT), |m| {
                for c in [
                    Command::DropToFloor,
                    Command::AlignToSurface,
                    Command::SnapToGrid,
                    Command::AlignX,
                    Command::AlignY,
                    Command::AlignZ,
                    Command::DistributeX,
                    Command::DistributeY,
                    Command::DistributeZ,
                ] {
                    commands::menu_item(m, c, core, ui);
                }
            });
            m.menu_button(format!("{}  Navigation", icons::MOUNTAINS), |m| {
                for c in [
                    Command::NavBake,
                    Command::NavClear,
                    Command::NavFitBounds,
                    Command::ToggleNavMesh,
                ] {
                    commands::menu_item(m, c, core, ui);
                }
            });
            m.menu_button(format!("{}  Rendering", icons::SPHERE), |m| {
                for c in [
                    Command::BakeReflectionProbes,
                    Command::BakeLighting,
                    Command::CancelLightingBake,
                    Command::BakeLightmaps,
                    Command::CancelLightmapBake,
                    Command::ToggleParticlePreview,
                ] {
                    commands::menu_item(m, c, core, ui);
                }
            });
        });
        let create = m.menu_button("Create", |m| {
            let parent = None;
            commands::create_menu(m, core, ui, parent);
        });
        ui.tour.create_menu = Some(create.response.rect);
        // Level-design tools of the scene view.
        m.menu_button("Tools", |m| {
            for c in [
                Command::ScatterTool,
                Command::PaintTool,
                Command::View(super::view_tools::ViewCmd::Palette),
                Command::View(super::view_tools::ViewCmd::Ruler),
                Command::DuplicateArray,
            ] {
                commands::menu_item(m, c, core, ui);
            }
            m.separator();
            commands::menu_item(m, Command::RetargetAnimations, core, ui);
            m.menu_button(format!("{}  Mesh", icons::POLYGON), |m| {
                use super::mesh_edit_ui::MeshCmd;
                for c in MeshCmd::ALL {
                    commands::menu_item(m, Command::Mesh(c), core, ui);
                }
            });
            m.separator();
            for c in [
                Command::ToggleObjectSnap,
                Command::ToggleSurfaceSnap,
                Command::ToggleSurfaceAlign,
                Command::ToggleSnap,
            ] {
                commands::menu_item(m, c, core, ui);
            }
            // Menu items and tools of the project's editor plugins.
            super::plugins_ui::tools_menu(m, core, ui);
        });
        m.menu_button("View", |m| {
            for c in [
                Command::ShowScene,
                Command::ShowHierarchy,
                Command::ShowInspector,
                Command::ShowWorld,
                Command::ShowAssets,
                Command::ShowStarterContent,
                Command::ShowConsole,
                Command::ShowDebug,
                Command::ShowProfiler,
                Command::ShowConnections,
                Command::ShowSaves,
                Command::ShowTests,
                Command::ShowHistory,
            ] {
                commands::menu_item(m, c, core, ui);
            }
            // Right under the panels: every panel back where it started.
            commands::menu_item(m, Command::ResetLayout, core, ui);
            m.separator();
            m.checkbox(&mut ui.view.grid, "Grid");
            m.checkbox(&mut ui.view.icons, "Scene icons");
            m.checkbox(&mut ui.view.colliders, "Colliders");
            m.checkbox(&mut ui.view.stats, "Statistics");
            m.add_enabled(
                ui.view.stats,
                egui::Checkbox::new(&mut ui.view.draw_timing, "Time each draw"),
            )
            .on_hover_text("Time every opaque and transparent draw on the GPU and list the costliest in the statistics (needs timestamps inside render passes; the timestamps cost a little GPU time themselves)");
            m.checkbox(&mut ui.view.game_ui_always, "Game UI (always)");
            m.checkbox(&mut ui.view.navmesh, "Navigation mesh");
            let mut particles = core.particle_preview_enabled();
            if m
                .checkbox(&mut particles, "Particle preview")
                .on_hover_text("Play particle emitters in the scene view while editing")
                .changed()
            {
                let ctx = m.ctx().clone();
                commands::run(Command::ToggleParticlePreview, &ctx, core, ui);
            }
            let mut simple = ui.prefs.inspector_simple;
            if m
                .checkbox(&mut simple, "Simple inspector")
                .on_hover_text("Hide advanced settings left at their defaults in the Inspector and Scene Settings, and use plainer names")
                .changed()
            {
                let ctx = m.ctx().clone();
                commands::run(Command::ToggleSimpleInspector, &ctx, core, ui);
            }
            m.separator();
            commands::menu_item(m, Command::ToggleMaximize, core, ui);
            m.menu_button(format!("{}  Layout", icons::SQUARES_FOUR), |m| {
                commands::menu_item(m, Command::ResetLayout, core, ui);
                commands::menu_item(m, Command::CompactLayout, core, ui);
                commands::menu_item(m, Command::ToggleBottomPanel, core, ui);
                saved_layouts_menu(m, ui);
                m.separator();
                commands::menu_item(m, Command::SaveLayoutAs, core, ui);
                let names: Vec<String> = ui.prefs.layouts.keys().cloned().collect();
                m.add_enabled_ui(!names.is_empty(), |m| {
                    m.menu_button(format!("{}  Delete Layout", icons::TRASH), |m| {
                        for n in names {
                            if m.button(&n).clicked() {
                                super::layouts::delete_named(ui, &n);
                                ui.status(format!("Deleted layout `{n}`"));
                                m.close();
                            }
                        }
                    });
                });
            });
            commands::menu_item(m, Command::Palette, core, ui);
        });
        m.menu_button("Play", |m| {
            for c in [
                Command::PlayToggle,
                Command::Stop,
                Command::PlayFromHere,
                Command::Pause,
                Command::Step,
            ] {
                commands::menu_item(m, c, core, ui);
            }
            let mut pause_bg = ui.prefs.pause_on_focus_loss;
            if m
                .checkbox(&mut pause_bg, Command::TogglePauseOnFocusLoss.label())
                .on_hover_text(
                    "Pause the game while the editor window is in the background and resume \
                     it when you come back (off by default: the game keeps running)",
                )
                .clicked()
            {
                let ctx = m.ctx().clone();
                commands::run(Command::TogglePauseOnFocusLoss, &ctx, core, ui);
            }
            m.menu_button(format!("{}  Game View Size", icons::FRAME_CORNERS), |m| {
                viewport::game_size_items(m, core, ui);
            });
            m.checkbox(&mut ui.view.follow_player, "Editor camera follows the player")
                .on_hover_text(
                    "While playing, show the editor's camera riding along with the player \
                     (orbit and zoom freely) instead of the game camera",
                );
            m.separator();
            for c in [
                Command::DebugContinue,
                Command::DebugStepOver,
                Command::DebugStepInto,
                Command::DebugStepOut,
                Command::DebugPause,
                Command::DebugToggleBreakpoint,
            ] {
                commands::menu_item(m, c, core, ui);
            }
            m.separator();
            for c in [Command::RunAllTests, Command::RunScriptTests, Command::ShowTests] {
                commands::menu_item(m, c, core, ui);
            }
            m.separator();
            m.menu_button(format!("{}  Save games while playing", icons::FLOPPY_DISK), |m| {
                use crate::core::PlaySaveMode;
                for (mode, label, tip) in [
                    (PlaySaveMode::Memory, "Keep in memory", "Saves made while playing in the editor are kept until the editor closes, never written to disk (default)."),
                    (PlaySaveMode::Project, "Project folder (.ember/saves)", "Saves persist between play sessions, inside the project (.ember/saves, preferences in .ember/prefs)."),
                    (PlaySaveMode::User, "Real player data folder", "Use the same save files as the exported game on this computer."),
                ] {
                    let on = core.play_save_mode() == mode;
                    if m.add(egui::Button::new(label).selected(on))
                        .on_hover_text(tip)
                        .clicked()
                    {
                        let playing = core.is_playing();
                        let r = core.set_play_save_mode(mode);
                        ui.report(r, |_| {
                            if playing {
                                format!("Save games while playing: {label} (the running game uses it now)")
                            } else {
                                format!("Save games while playing: {label}")
                            }
                        });
                        m.close();
                    }
                }
            });
            commands::menu_item(m, Command::ShowSaves, core, ui);
        });
        m.menu_button("Help", |m| {
            commands::menu_item(m, Command::GettingStarted, core, ui);
            commands::menu_item(m, Command::InteractiveTutorial, core, ui);
            for (label, page) in super::doc_viewer::HELP_PAGES.iter().skip(1) {
                if m.button(format!("{}  {label}", icons::BOOK_OPEN)).clicked() {
                    super::doc_viewer::open(ui, page);
                    m.close();
                }
            }
            m.separator();
            let mut docked = ui.prefs.docs_docked;
            if m.checkbox(&mut docked, "Documentation as a panel")
                .on_hover_text(
                    "On: pages open in a Documentation panel beside the scene view. Off: in a floating window",
                )
                .changed()
            {
                super::doc_viewer::set_docked(ui, docked);
                m.close();
            }
            m.separator();
            commands::menu_item(m, Command::Shortcuts, core, ui);
            if m.button(format!("{}  About Ember", icons::INFO)).clicked() {
                ui.dialog = Some(Dialog::About);
                m.close();
            }
        });

        // Play controls in the middle.
        let avail = m.available_rect_before_wrap();
        let center_w = 160.0;
        let x = avail.center().x - center_w / 2.0 - m.cursor().min.x;
        if x > 8.0 {
            m.add_space(x);
        }
        play_controls(m, core, ui);

        m.with_layout(Layout::right_to_left(Align::Center), |m| {
            let dirty = if core.dirty { " ●" } else { "" };
            let doc = match core.prefab_mode() {
                Some(p) => format!("Prefab {}", super::prefab_ui::short_name(p)),
                None => core.scene_name.clone(),
            };
            m.label(
                RichText::new(format!("{}  ·  {doc}{dirty}", core.manifest.name))
                    .color(PALETTE.text_dim),
            )
            .on_hover_text(format!(
                "Project: {}\nScene: {}",
                core.project_dir.display(),
                core.scene_path
            ));
            let keys = Command::Palette.shortcut_text(m.ctx());
            let tip = if keys.is_empty() {
                "Command palette".to_string()
            } else {
                format!("Command palette ({keys})")
            };
            if widgets::icon_button(m, icons::MAGNIFYING_GLASS, &tip).clicked() {
                let ctx = m.ctx().clone();
                commands::run(Command::Palette, &ctx, core, ui);
            }
        });
    });
}

/// The user's saved layouts in View › Layout (a click switches to one).
fn saved_layouts_menu(m: &mut Ui, ui: &mut UiState) {
    if ui.prefs.layouts.is_empty() {
        return;
    }
    m.separator();
    let names: Vec<String> = ui.prefs.layouts.keys().cloned().collect();
    for n in names {
        if m.button(format!("{}  {n}", icons::SQUARES_FOUR)).clicked() {
            match super::layouts::load_named(ui, &n) {
                Ok(()) => ui.status(format!("Layout `{n}`")),
                Err(e) => ui.error(e),
            }
            m.close();
        }
    }
}

fn play_controls(m: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let ctx = m.ctx().clone();
    let playing = core.is_playing();
    let paused = core.play.as_ref().is_some_and(|p| p.paused);
    egui::Frame::new()
        .fill(PALETTE.bg_deep)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(4, 1))
        .show(m, |m| {
            m.horizontal(|m| {
                let keys = |c: Command| {
                    let k = c.shortcut_text(&ctx);
                    if k.is_empty() {
                        String::new()
                    } else {
                        format!(" ({k})")
                    }
                };
                let (icon, color, tip) = if playing {
                    (
                        icons::STOP,
                        PALETTE.error,
                        format!("Stop{}", keys(Command::PlayToggle))
                            + &match Command::Stop.shortcut_text(&ctx) {
                                k if k.is_empty() => String::new(),
                                k => format!(" · {k} also stops"),
                            },
                    )
                } else {
                    (
                        icons::PLAY,
                        PALETTE.success,
                        format!("Play{}", keys(Command::PlayToggle)),
                    )
                };
                let b = egui::Button::new(RichText::new(icon).size(16.0).color(color))
                    .min_size(egui::vec2(32.0, 24.0))
                    .selected(playing);
                let can_play = Command::PlayToggle.enabled(core);
                let tip = if can_play {
                    tip
                } else {
                    "Return to the scene to play (you are editing a prefab)".to_string()
                };
                let play = m
                    .add_enabled(can_play, b)
                    .on_hover_text(&tip)
                    .on_disabled_hover_text(&tip);
                ui.tour.play_button = Some(play.rect);
                if play.clicked() {
                    commands::run(Command::PlayToggle, &ctx, core, ui);
                }
                let b =
                    egui::Button::new(RichText::new(icons::PAUSE).size(16.0).color(if paused {
                        PALETTE.accent
                    } else {
                        PALETTE.text
                    }))
                    .min_size(egui::vec2(32.0, 24.0))
                    .selected(paused);
                if m.add_enabled(playing, b)
                    .on_hover_text(format!("Pause / resume{}", keys(Command::Pause)))
                    .clicked()
                {
                    commands::run(Command::Pause, &ctx, core, ui);
                }
                let b = egui::Button::new(RichText::new(icons::SKIP_FORWARD).size(16.0))
                    .min_size(egui::vec2(32.0, 24.0));
                if m.add_enabled(playing, b)
                    .on_hover_text(format!("Step one frame{}", keys(Command::Step)))
                    .clicked()
                {
                    commands::run(Command::Step, &ctx, core, ui);
                }
                let shapes = ui.view.play_collision;
                let b = egui::Button::new(RichText::new(icons::CUBE_TRANSPARENT).size(16.0).color(
                    if shapes {
                        PALETTE.accent
                    } else {
                        PALETTE.text
                    },
                ))
                .min_size(egui::vec2(32.0, 24.0))
                .selected(shapes);
                if m.add(b)
                    .on_hover_text(format!(
                        "Show collision shapes while playing: solid green, triggers blue, kill zones and hazards red{}",
                        keys(Command::ToggleCollisionShapes)
                    ))
                    .clicked()
                {
                    commands::run(Command::ToggleCollisionShapes, &ctx, core, ui);
                }
                super::net_play_ui::show(m, core);
                debugger::play_controls(m, core, ui);
            });
        });
}

/// The status bar's hint line, with the effective keys.
pub fn status_hint(ctx: &egui::Context, core: &EditorCore, ui: &UiState) -> String {
    let map = super::keymap::current(ctx);
    let key = |c: Command| map.primary_text(ctx, c);
    let join =
        |parts: Vec<Option<String>>| parts.into_iter().flatten().collect::<Vec<_>>().join(" · ");
    if core.is_playing() {
        if ui.game_input {
            // The play controls' keys work from inside the game too.
            join(vec![
                Some("Game has the keyboard and mouse · Shift+Esc to release".into()),
                key(Command::Stop).map(|k| format!("{k} to stop")),
            ])
        } else {
            join(vec![
                Some("Playing · click the Scene view to control the game".into()),
                key(Command::Stop).map(|k| format!("{k} to stop")),
            ])
        }
    } else {
        let tools: Vec<String> = [Command::ToolMove, Command::ToolRotate, Command::ToolScale]
            .into_iter()
            .filter_map(key)
            .collect();
        let middle = match ui.prefs.middle_drag {
            super::view_tools::MiddleDrag::Pan => "Middle-drag: pan (Shift: orbit)",
            super::view_tools::MiddleDrag::Orbit => "Middle-drag: orbit (Shift: pan)",
        };
        let orbit = ui.prefs.orbit_modifier.effective().label();
        join(vec![
            Some(format!(
                "Right-drag: look + WASD fly (wheel: fly speed) · {orbit}+drag: orbit · {middle} · Wheel: zoom"
            )),
            key(Command::Frame).map(|k| format!("{k}: frame")),
            (!core.selection.is_empty())
                .then(|| key(Command::Deselect).map(|k| format!("{k}: deselect")))
                .flatten(),
            (tools.len() == 3).then(|| format!("{}: move/rotate/scale", tools.join("/"))),
            key(Command::Palette).map(|k| format!("{k}: commands")),
        ])
    }
}

/// The status bar's scene size: `"88 objects · 41 parts"` (see
/// [`crate::core::viewport::object_and_part_counts`]).
pub fn count_text(objects: usize, parts: usize) -> String {
    let objects = match objects {
        1 => "1 object".to_string(),
        n => format!("{n} objects"),
    };
    match parts {
        0 => objects,
        1 => format!("{objects} · 1 part"),
        n => format!("{objects} · {n} parts"),
    }
}

/// The status bar. Returns `true` when its selection count was clicked
/// (deselect).
fn status_bar(u: &mut Ui, core: &EditorCore, ui: &UiState, unsaved_note: Option<String>) -> bool {
    let mut deselected = false;
    u.horizontal(|u| {
        match &ui.status {
            Some((msg, err, at)) if at.elapsed().as_secs() < 6 => {
                let (icon, color) = if *err {
                    (icons::WARNING_CIRCLE, PALETTE.error)
                } else {
                    (icons::CHECK, PALETTE.text)
                };
                u.label(RichText::new(format!("{icon}  {msg}")).color(color).small());
            }
            _ => {
                let hint = status_hint(u.ctx(), core, ui);
                u.label(RichText::new(hint).small().color(PALETTE.text_faint));
            }
        }
        u.with_layout(Layout::right_to_left(Align::Center), |u| {
            if let Some(text) = model_loads_text(&ui.model_loads) {
                u.label(RichText::new(text).small().color(PALETTE.accent))
                    .on_hover_text(model_loads_tooltip(&ui.model_loads));
                u.add(egui::Spinner::new().size(12.0));
                u.separator();
            }
            if let Some(p) = &core.play {
                u.label(
                    RichText::new(format!(
                        "frame {}  ·  {:.1}s{}",
                        p.sim.state.time.frame,
                        p.sim.state.time.elapsed,
                        if p.sim.is_debug_paused() {
                            "  ·  stopped in the debugger"
                        } else if commands::focus_pause_note(core, ui).is_some() {
                            "  ·  paused while the editor is in the background"
                        } else if p.paused {
                            "  ·  paused"
                        } else {
                            ""
                        }
                    ))
                    .small()
                    .monospace()
                    .color(PALETTE.accent),
                );
                u.separator();
            }
            // Save in a script tab saves only the script: say when the
            // scene still has unsaved changes.
            if let Some(note) = unsaved_note {
                u.label(RichText::new(note).small().color(PALETTE.warning))
                    .on_hover_text(
                        "Save in the Scene view saves the scene; Save All saves the scene and every script",
                    );
                u.separator();
            }
            let n = core.selection.len();
            if n > 0 {
                let deselect = u
                    .add(
                        egui::Label::new(
                            RichText::new(format!("{n} selected"))
                                .small()
                                .color(PALETTE.text_dim),
                        )
                        .sense(egui::Sense::click()),
                    )
                    .on_hover_text(format!(
                        "Click (or press {} in the Scene view or the Hierarchy) to deselect",
                        Command::Deselect.shortcut_text(u.ctx())
                    ));
                if deselect.clicked() {
                    deselected = true;
                }
                u.separator();
            }
            let world = core.active_world();
            let (objects, parts) = crate::core::viewport::object_and_part_counts(world);
            u.label(
                RichText::new(count_text(objects, parts))
                    .small()
                    .color(PALETTE.text_faint),
            )
            .on_hover_text(format!(
                "Objects: what you placed or created (folders and groups included).\nParts: the pieces inside models, prefab instances, blockout pieces and Create → Gameplay pieces.\n{} entities in all.",
                world.len()
            ));
        });
    });
    deselected
}

/// The status bar's "scene has unsaved changes" note, shown while a script
/// tab is active (Save there saves only the script) and the scene (or the
/// prefab being edited) has unsaved changes.
pub fn unsaved_scene_note(
    ctx: &egui::Context,
    core: &EditorCore,
    ui: &mut UiState,
) -> Option<String> {
    if commands::active_script(ui).is_none() || !core.has_unsaved_changes() {
        return None;
    }
    let what = if core.prefab_mode().is_some() {
        "prefab"
    } else {
        "scene"
    };
    let key = super::keymap::current(ctx).primary_text(ctx, Command::SaveAll);
    Some(match key {
        Some(k) => format!("\u{25CF} {what} has unsaved changes ({k}: Save All)"),
        None => format!("\u{25CF} {what} has unsaved changes"),
    })
}

/// The status bar's note about models loading (and textures compressing) in the
/// background: the one that started first, its processing progress, and how many others
/// wait.
pub(super) fn model_loads_text(loads: &[ember_runtime::render::ModelLoad]) -> Option<String> {
    let first = loads
        .iter()
        .max_by(|a, b| a.seconds.total_cmp(&b.seconds))?;
    let name = first.path.rsplit('/').next().unwrap_or(&first.path);
    let mut text = if first.texture {
        format!("Compressing {name}")
    } else if first.progress > 0.0 {
        format!(
            "Processing {name} ({:.0}%)",
            (first.progress * 100.0).clamp(0.0, 100.0)
        )
    } else {
        format!("Loading {name}")
    };
    if loads.len() > 1 {
        text.push_str(&format!(" +{} more", loads.len() - 1));
    }
    Some(text)
}

/// Every background model load with its progress, one per line.
fn model_loads_tooltip(loads: &[ember_runtime::render::ModelLoad]) -> String {
    loads
        .iter()
        .map(|l| {
            if l.texture {
                format!("{}: compressing ({:.1} s)", l.path, l.seconds)
            } else {
                format!(
                    "{}: {:.0}% ({:.1} s)",
                    l.path,
                    (l.progress * 100.0).clamp(0.0, 100.0),
                    l.seconds
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn toasts(ctx: &egui::Context, ui: &mut UiState) {
    ui.toasts.retain(|t| t.at.elapsed().as_secs_f32() < 5.0);
    if ui.toasts.is_empty() {
        return;
    }
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique("toasts"))
        .order(egui::Order::Tooltip)
        .pivot(egui::Align2::RIGHT_BOTTOM)
        .fixed_pos(egui::pos2(screen.max.x - 16.0, screen.max.y - 40.0))
        .interactable(false)
        .show(ctx, |a| {
            for t in &ui.toasts {
                let (icon, color) = match t.level {
                    ember_runtime::LogLevel::Error => (icons::WARNING_CIRCLE, PALETTE.error),
                    ember_runtime::LogLevel::Warn => (icons::WARNING, PALETTE.warning),
                    ember_runtime::LogLevel::Info => (icons::CHECK_CIRCLE, PALETTE.success),
                };
                let fade = (5.0 - t.at.elapsed().as_secs_f32()).clamp(0.0, 1.0);
                egui::Frame::popup(&ctx.global_style())
                    .fill(PALETTE.bg_raised.gamma_multiply(fade.max(0.2)))
                    .stroke(Stroke::new(1.0, color.gamma_multiply(fade)))
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(a, |a| {
                        a.set_max_width(380.0);
                        a.label(
                            RichText::new(format!("{icon}  {}", t.text))
                                .color(PALETTE.text.gamma_multiply(fade)),
                        );
                    });
                a.add_space(6.0);
            }
        });
    ctx.request_repaint_after(std::time::Duration::from_millis(250));
}

/// Notices the window manager taking an Alt+drag (the window moved while
/// Alt was held and the editor saw no press): the automatic orbit and
/// duplicate gestures move to Ctrl+Alt, and the user is told once.
fn watch_alt_drag(ctx: &egui::Context, ui: &mut UiState) {
    let (alt_only, window, pressed) = ctx.input(|i| {
        let m = i.modifiers;
        (
            m.alt && !m.command && !m.shift,
            i.viewport().outer_rect.map(|r| r.min),
            i.pointer.any_down(),
        )
    });
    if ui.view_tools.alt_watch.update(alt_only, window, pressed) && super::wm_drag::note_alt_taken()
    {
        let here = ui.prefs.orbit_modifier.effective();
        ui.toast(
            ember_runtime::LogLevel::Info,
            format!(
                "Your window manager moves windows with Alt+drag, so the Scene view now orbits and duplicates with {}+drag (Preferences › Scene View › Orbit modifier).",
                here.label()
            ),
        );
    }
}

/// Draws the whole editor UI for one frame.
pub fn draw(root: &mut Ui, core: &mut EditorCore, ui: &mut UiState, thumbs: &mut Thumbnails) {
    let ctx = root.ctx().clone();
    ui.screen = ctx.content_rect().size();
    let touched = ctx.input(|i| i.pointer.any_pressed() || !i.keys_down.is_empty());
    super::layouts::auto_choose(ui, touched);
    // Every menu, tooltip and shortcut reads the user's keymap.
    let keymap = ui.keymap.get(&ui.prefs.keymap);
    super::keymap::install(&ctx, keymap);
    watch_alt_drag(&ctx, ui);
    commands::note_open_menus(&ctx);
    // Hand the keyboard to the panel pressed in (before panels draw).
    super::focus::begin_frame(&ctx, ui);
    if ui.game_input && core.is_playing() && !super::focus::game_keeps_input(&ctx, ui) {
        viewport::release_game_input(core, ui);
    }
    debugger::frame_update(core, ui);
    // "Edit graph" in a material's shader section (drawn without the editor state).
    if let Some(path) = super::material_graph_ui::take_open_request(&ctx) {
        super::material_graph_ui::open(ui, &path);
    }
    if let Some(path) = super::sequence_ui::take_open_request(&ctx) {
        super::sequence_ui::open(ui, &path);
    }
    super::sequence_ui::begin_frame(ui);
    super::sequence_render::poll(&ctx, core, ui);
    super::retarget_ui::show(&ctx, core, ui);
    // Keys still held for the game never reach the editor's widgets.
    super::input_guard::begin_frame(&ctx, &mut ui.input_guard, ui.game_input);
    super::play_follow::update(core, ui);
    super::modal_transform::frame_check(core, ui);
    // Keep the project file list fresh even when the Assets tab is hidden
    // (pickers and the palette use it).
    assets::refresh(core, ui, false);
    egui::Panel::top("menu")
        .frame(
            egui::Frame::new()
                .fill(PALETTE.bg_deep)
                .inner_margin(egui::Margin::symmetric(8, 4)),
        )
        .show(root, |u| menu_bar(u, core, ui));
    let unsaved_note = unsaved_scene_note(root.ctx(), core, ui);
    let deselect = egui::Panel::bottom("status")
        .frame(
            egui::Frame::new()
                .fill(PALETTE.bg_deep)
                .inner_margin(egui::Margin::symmetric(10, 3)),
        )
        .show(root, |u| status_bar(u, core, ui, unsaved_note));
    if deselect.inner {
        core.selection.clear();
    }
    if core.prefab_mode().is_some() {
        egui::Panel::top("prefab_mode")
            .frame(
                egui::Frame::new()
                    .fill(PALETTE.prefab.gamma_multiply(0.55))
                    .inner_margin(egui::Margin::symmetric(10, 4)),
            )
            .show(root, |u| super::prefab_ui::mode_banner(u, core, ui));
    }
    if super::data_safety::banner_visible(ui) {
        egui::Panel::top("disk_conflict")
            .frame(
                egui::Frame::new()
                    .fill(PALETTE.warning.gamma_multiply(0.25))
                    .inner_margin(egui::Margin::symmetric(10, 4)),
            )
            .show(root, |u| super::data_safety::disk_banner(u, core, ui));
    } else if super::data_safety::reload_note_visible(core, ui) {
        egui::Panel::top("reload_undone")
            .frame(
                egui::Frame::new()
                    .fill(PALETTE.warning.gamma_multiply(0.25))
                    .inner_margin(egui::Margin::symmetric(10, 4)),
            )
            .show(root, |u| {
                super::data_safety::reload_undone_banner(u, core, ui)
            });
    }

    commands::intercept_text_shortcuts(&ctx, core, ui);
    // Files moved by renames and their undo/redo: open script tabs follow.
    for (from, to) in core.take_file_moves() {
        dialogs::rename_open_documents(ui, &from, &to);
    }
    super::dock_fit::enforce(ui);
    let full_width = |t: &Tab| {
        ui.tab_full_widths
            .iter()
            .find(|(x, _)| x == t)
            .map_or(110.0, |(_, w)| *w)
    };
    ui.compact_tabs = super::dock_fit::compact_tabs(&ui.dock, full_width);
    ui.compact_name_chars =
        super::dock_fit::document_name_chars(&ui.dock, &ui.compact_tabs, full_width);
    ui.tab_bars.with_close = super::dock_fit::tabs_with_close(
        &ui.dock,
        &ui.compact_tabs,
        ui.tab_bars.hovered.as_ref(),
        ui.tab_bars.menu_for.as_ref(),
    );
    let mut dock = std::mem::replace(&mut ui.dock, DockState::new(Vec::new()));
    ui.dock_tab_rects.clear();
    ui.tab_bars.names.clear();
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(PALETTE.bg_deep))
        .show(root, |u| {
            // Floating panels stay inside the work area (below the menu bar, above the
            // status bar), shrunk to it if needed (see `float_windows`).
            let bounds = u.max_rect();
            super::float_windows::keep_on_screen(&ctx, &mut dock, bounds);
            let mut tabs = Tabs {
                ctx: u.ctx().clone(),
                core,
                ui,
                thumbs,
            };
            DockArea::new(&mut dock)
                .style(dock_style(&ctx))
                .window_bounds(bounds)
                .show_leaf_collapse_buttons(false)
                .show_leaf_close_all_buttons(false)
                .show_inside(u, &mut tabs);
        });
    let rects = std::mem::take(&mut ui.dock_tab_rects);
    // The tab under the pointer and the one with an open context menu show
    // their close button next frame.
    let hovered = ctx
        .pointer_hover_pos()
        .and_then(|p| rects.iter().find(|(_, r)| r.contains(p)))
        .map(|(t, _)| t.clone());
    let menu_for = ui.tab_bars.menu_now.take();
    if hovered != ui.tab_bars.hovered || menu_for != ui.tab_bars.menu_for {
        ctx.request_repaint();
    }
    ui.tab_bars.hovered = hovered;
    ui.tab_bars.menu_for = menu_for;
    ui.dock_active = super::layouts::reveal_active_tabs(&mut dock, &rects, &ui.dock_active);
    ui.dock_tab_rects = rects;
    ui.dock = dock;
    if ui.maximized.is_none() {
        super::layouts::remember_homes(&ui.dock, &mut ui.panel_homes);
    }
    super::float_windows::dock_buttons(&ctx, ui);
    super::float_windows::apply_requests(ui);
    if let Some(tab) = ui.expand_request.take() {
        super::dock_fit::expand(ui, &tab);
    }
    if ui.maximized.is_none()
        && let Some(tab) = super::dock_fit::chevrons(&ctx, ui)
    {
        super::dock_fit::toggle(ui, &tab);
    }
    if ui.maximized.is_none()
        && let Some(tab) = super::dock_fit::tab_lists(&ctx, ui)
    {
        ui.tab_requests.push(tab);
    }
    super::focus::end_dock(ui);
    super::sequence_ui::end_frame(core, ui);
    hierarchy::rename_frame(&ctx, core, ui);
    ui.apply_tab_requests();
    // A double-clicked tab title maximizes its panel (or restores).
    if let Some(tab) = ui.maximize_request.take() {
        ui.toggle_maximize_tab(tab);
    }

    super::tour::show(&ctx, core, ui);
    assets::drag_preview(&ctx, ui);
    // Releasing a dragged asset anywhere ends the drag.
    if ui.dragging_asset.is_some()
        && ctx.input(|i| i.pointer.any_released())
        && !ctx.input(|i| i.pointer.any_down())
    {
        // Consumers (viewport, fields, hierarchy) take it on the same frame;
        // whatever is left was dropped on nothing (a Starter Content item
        // copied for the drag is taken back).
        super::library::end_drag(core, ui, true);
        ui.dragging_asset = None;
    }
    super::library::end_drag(core, ui, false);
    if ui.hierarchy.dragging.is_some()
        && !ctx.input(|i| i.pointer.any_down())
        && !ctx.input(|i| i.pointer.any_released())
    {
        ui.hierarchy.dragging = None;
    }
    if let Some(code) = super::doc_viewer::show(&ctx, core, ui) {
        super::doc_viewer::new_script(core, ui, &code);
    }
    super::export_dialog::poll_zip(&ctx, core, ui);
    super::export_dialog::poll_itch(&ctx, core, ui);
    super::code_nav::rename_window(&ctx, core, ui);
    if let Some(path) = super::code_nav::take_pending_toggle_comment(&ctx) {
        script_editor::toggle_comment_in(&ctx, ui, &path);
    }
    super::plugins_ui::frame(&ctx, core, ui);
    dialogs::show(&ctx, core, ui);
    dialogs::palette(&ctx, core, ui);
    toasts(&ctx, ui);
    let flying = ctx.input(|i| i.pointer.secondary_down()) && ui.viewport_hover.is_some();
    commands::handle_shortcuts(&ctx, core, ui, flying);
    // After every way of creating (menus, drops, palette, shortcuts).
    super::focus::follow_new_selection(&ctx, core, ui);
    // Escape also cancels a box selection or drag.
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        ui.marquee = None;
        super::library::end_drag(core, ui, true);
        ui.dragging_asset = None;
    }
    super::input_guard::end_frame(&mut ui.input_guard, ui.game_input);
    // After every widget: a double-click that opens a number field selects
    // the whole number.
    super::number_edit::end_frame(&ctx);
    let _ = Action::Quit;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember_runtime::render::ModelLoad;

    fn load(path: &str, progress: f32, seconds: f32, texture: bool) -> ModelLoad {
        ModelLoad {
            path: path.into(),
            progress,
            seconds,
            texture,
        }
    }

    #[test]
    fn the_status_bar_names_the_oldest_background_load() {
        assert_eq!(model_loads_text(&[]), None);
        assert_eq!(
            model_loads_text(&[load("m/terrain.glb", 0.62, 3.0, false)]).as_deref(),
            Some("Processing terrain.glb (62%)")
        );
        assert_eq!(
            model_loads_text(&[load("m/rock.glb", 0.0, 1.0, false)]).as_deref(),
            Some("Loading rock.glb")
        );
        let both = [
            load("m/rock.glb", 0.0, 0.5, false),
            load("t/wall.png", 0.0, 2.0, true),
        ];
        assert_eq!(
            model_loads_text(&both).as_deref(),
            Some("Compressing wall.png +1 more")
        );
        let tip = model_loads_tooltip(&both);
        assert!(tip.contains("t/wall.png: compressing"), "{tip}");
        assert!(tip.contains("m/rock.glb: 0%"), "{tip}");
    }
}
