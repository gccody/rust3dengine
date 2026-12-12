//! The **File → Project Settings…** dialog: the game's identity (name,
//! version, publisher), the window it opens, its icon, its splash screen,
//! editor plugins and Steam (`steam_settings_ui`), in tabs, with previews
//! of what players will see.
//!
//! Shipping a game means more than its scenes: testers asked where the icon
//! goes, why the window always opened at 1280×720, and how to get a "Made
//! with" logo. Unity and Godot answer that with Player Settings / export
//! presets; here it is one dialog over [`crate::core::ProjectSettings`]
//! (the same values `project.settings` / `project.set_settings` edit over
//! RPC), saved with the dialog's Save button. The icon preview shows the
//! sizes the exporter writes, drawn from the same image code; the splash
//! preview lays the splash out with the player's own
//! [`ember_runtime::splash::SplashLayout`], so it matches the game.

use egui::{Color32, CornerRadius, RichText, Ui};
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::glam::Vec2;
use ember_runtime::core::project::{
    EscapeMenu, MAX_SPLASH_SECONDS, MAX_WINDOW_SIZE, MIN_WINDOW_SIZE, WindowMode,
};
use ember_runtime::game_icon::{GameIcon, RECOMMENDED_ICON_SIZE};
use ember_runtime::splash::{MADE_WITH_EMBER, SplashLayout, background_display};

use super::dialogs::{buttons, modal};
use super::icons;
use super::reflect::{self, FieldCtx};
use super::state::{Dialog, UiState};
use super::theme::PALETTE;
use super::widgets;
use crate::core::project_settings::{MIN_SPLASH_SECONDS, RESOLUTION_PRESETS};
use crate::core::{EditorCore, ProjectSettings};

/// Image files the icon and splash pickers offer.
const IMAGE_EXTS: [&str; 3] = [".png", ".jpg", ".jpeg"];
/// Icon sizes shown in the preview.
pub const PREVIEW_SIZES: [u32; 4] = [16, 32, 64, 256];
/// Height of the tabs' area.
const BODY_HEIGHT: f32 = 440.0;
/// Largest side of the splash image kept for the preview.
const SPLASH_PREVIEW_SIDE: u32 = 640;

/// A tab of the dialog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsTab {
    /// Name, version, publisher, Escape menu.
    #[default]
    General,
    /// How the window opens.
    Window,
    /// The game's icon.
    Icon,
    /// The splash screen.
    Splash,
    /// Editor plugins (`editor/`, `addons/<name>/`): enable, restart.
    Plugins,
    /// Steam: App ID, achievements, stats, leaderboards, DLC, the
    /// simulated Steam.
    Steam,
}

impl SettingsTab {
    /// Every tab, in order.
    pub const ALL: [SettingsTab; 6] = [
        SettingsTab::General,
        SettingsTab::Window,
        SettingsTab::Icon,
        SettingsTab::Splash,
        SettingsTab::Plugins,
        SettingsTab::Steam,
    ];

    /// The tab's title.
    pub fn label(self) -> &'static str {
        match self {
            SettingsTab::General => "General",
            SettingsTab::Window => "Window",
            SettingsTab::Icon => "Icon",
            SettingsTab::Splash => "Splash Screen",
            SettingsTab::Plugins => "Plugins",
            SettingsTab::Steam => "Steam",
        }
    }
}

/// The dialog's state: the settings being edited and the open tab.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectSettingsDraft {
    /// The settings as edited (saved with Save).
    pub settings: ProjectSettings,
    /// The open tab.
    pub tab: SettingsTab,
}

impl ProjectSettingsDraft {
    /// The dialog for `settings`, on the first tab.
    pub fn new(settings: ProjectSettings) -> Self {
        Self::at(settings, SettingsTab::General)
    }

    /// The dialog for `settings`, open on `tab`.
    pub fn at(settings: ProjectSettings, tab: SettingsTab) -> Self {
        Self { settings, tab }
    }
}

/// What the window-mode choice means, in a sentence.
pub fn mode_hint(mode: WindowMode) -> &'static str {
    match mode {
        WindowMode::Windowed => {
            "A normal window of the size below. Players can still go fullscreen if your game offers it (display.set_fullscreen)."
        }
        WindowMode::Borderless => {
            "Covers the whole screen at the desktop resolution, without changing the monitor's mode (switching windows stays quick). What most games call Fullscreen."
        }
        WindowMode::Exclusive => {
            "Switches the monitor to the resolution below. Falls back to borderless where the system does not allow it."
        }
    }
}

/// The advice under the icon preview for a source image of `size` pixels
/// (`None`: Ember's icon).
pub fn icon_note(size: Option<u32>) -> String {
    match size {
        None => "No icon chosen: the game uses Ember's flame. Pick a square PNG of 256×256 pixels or larger.".into(),
        Some(s) if s < RECOMMENDED_ICON_SIZE => format!(
            "This image is {s}×{s} pixels: large icons (Explorer, the Dock, store pages) will look blurry. Use {RECOMMENDED_ICON_SIZE}×{RECOMMENDED_ICON_SIZE} or larger."
        ),
        Some(s) => format!("{s}×{s} pixels: sharp at every size."),
    }
}

/// Textures of the previews, kept in egui's memory between frames (rebuilt
/// when the chosen file changes).
#[derive(Clone, Default)]
struct Previews {
    /// Icon path → its sizes (or why it cannot be shown) and source size.
    icon: Option<(
        String,
        Result<Vec<egui::TextureHandle>, String>,
        Option<u32>,
    )>,
    /// Splash image path → texture and pixel size (or the error).
    splash: Option<(String, Result<(egui::TextureHandle, Vec2), String>)>,
    /// The Ember logo shown with "Made with Ember".
    logo: Option<egui::TextureHandle>,
}

fn previews_id() -> egui::Id {
    egui::Id::unique("project-settings-previews")
}

fn texture(
    ctx: &egui::Context,
    name: String,
    size: [usize; 2],
    rgba: &[u8],
) -> egui::TextureHandle {
    let image = egui::ColorImage::from_rgba_unmultiplied(size, rgba);
    ctx.load_texture(name, image, egui::TextureOptions::LINEAR)
}

impl Previews {
    fn icon(&mut self, ctx: &egui::Context, core: &EditorCore, path: &str) {
        let path = path.trim();
        if self.icon.as_ref().is_some_and(|(p, ..)| p == path) {
            return;
        }
        let loaded = GameIcon::load(core.assets.as_ref(), path).map_err(|e| e.to_string());
        let source = loaded.as_ref().ok().and_then(GameIcon::source_size);
        let textures = loaded.map(|icon| {
            PREVIEW_SIZES
                .iter()
                .map(|&s| {
                    let img = icon.image(s);
                    let n = s as usize;
                    // Small sizes are shown enlarged pixel for pixel, as the
                    // system draws them.
                    let image = egui::ColorImage::from_rgba_unmultiplied([n, n], &img.rgba);
                    ctx.load_texture(
                        format!("project-icon:{path}:{s}"),
                        image,
                        egui::TextureOptions::NEAREST,
                    )
                })
                .collect()
        });
        self.icon = Some((path.to_string(), textures, source));
    }

    fn splash(&mut self, ctx: &egui::Context, core: &EditorCore, path: &str) {
        let path = path.trim();
        if self.splash.as_ref().is_some_and(|(p, _)| p == path) {
            return;
        }
        let loaded = core
            .assets
            .read(path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| image::load_from_memory(&bytes).map_err(|e| e.to_string()))
            .map(|img| {
                let size = Vec2::new(img.width() as f32, img.height() as f32);
                let small = img
                    .thumbnail(SPLASH_PREVIEW_SIDE, SPLASH_PREVIEW_SIDE)
                    .to_rgba8();
                let (w, h) = small.dimensions();
                (
                    texture(
                        ctx,
                        format!("project-splash:{path}"),
                        [w as usize, h as usize],
                        small.as_raw(),
                    ),
                    size,
                )
            });
        self.splash = Some((path.to_string(), loaded));
    }

    fn logo(&mut self, ctx: &egui::Context) -> egui::TextureHandle {
        self.logo
            .get_or_insert_with(|| {
                let img = GameIcon::Ember.image(128);
                texture(ctx, "project-splash:ember".into(), [128, 128], &img.rgba)
            })
            .clone()
    }
}

/// Draws the dialog (called while [`Dialog::ProjectSettings`] is open).
pub fn show(
    ctx: &egui::Context,
    core: &mut EditorCore,
    ui: &mut UiState,
    mut draft: Box<ProjectSettingsDraft>,
) {
    let valid = !draft.settings.name.trim().is_empty();
    let mut previews: Previews = ctx.data(|d| d.get_temp(previews_id()).unwrap_or_default());
    let files = ui.assets.files.clone();
    let mut dragging = ui.dragging_asset.take();
    let mut plugin_msg: Option<Result<String, String>> = None;
    let mut steam_action = super::steam_settings_ui::SteamTabAction::default();
    let steam_sim = if draft.tab == SettingsTab::Steam {
        core.simulated_steam_json()
    } else {
        serde_json::Value::Null
    };
    let ((ok, cancel), esc) = modal(
        ctx,
        "projectsettings",
        "Project Settings",
        icons::GEAR,
        560.0,
        |u| {
            u.horizontal(|u| {
                for tab in SettingsTab::ALL {
                    if u.selectable_label(draft.tab == tab, tab.label()).clicked() {
                        draft.tab = tab;
                    }
                }
            });
            u.separator();
            let mut fields = FieldCtx {
                files: &files,
                dragging_asset: &mut dragging,
                dragging_entities: &mut None,
                entities: &[],
            };
            // The same height for every tab and whatever they show, so the
            // dialog never moves under the pointer.
            egui::ScrollArea::vertical()
                .max_height(BODY_HEIGHT)
                .auto_shrink([false, false])
                .show(u, |u| {
                    let s = &mut draft.settings;
                    super::settings_search::set_scope(
                        u.ctx(),
                        Some(super::settings_search::SettingsPlace::Project(draft.tab).scope()),
                    );
                    match draft.tab {
                        SettingsTab::General => general_tab(u, s),
                        SettingsTab::Window => window_tab(u, s),
                        SettingsTab::Icon => {
                            previews.icon(u.ctx(), core, &s.icon);
                            icon_tab(u, s, &previews, &mut fields);
                        }
                        SettingsTab::Splash => {
                            previews.splash(u.ctx(), core, &s.splash.image);
                            let logo = previews.logo(u.ctx());
                            splash_tab(u, s, &previews, &logo, &mut fields);
                        }
                        SettingsTab::Plugins => {
                            plugin_msg = super::plugins_ui::settings_section(u, core);
                        }
                        SettingsTab::Steam => {
                            steam_action =
                                super::steam_settings_ui::steam_tab(u, &mut s.steam, &steam_sim);
                        }
                    }
                    super::settings_search::set_scope(u.ctx(), None);
                });
            if !valid {
                u.label(
                    RichText::new("The game needs a name (General).")
                        .small()
                        .color(PALETTE.error),
                );
            }
            buttons(u, "Save", valid)
        },
    );
    ui.dragging_asset = dragging;
    if steam_action.reset {
        core.reset_simulated_steam();
        ui.status("Reset the simulated Steam");
    }
    if let Some(offline) = steam_action.offline {
        core.set_simulated_steam_offline(offline);
    }
    match plugin_msg {
        Some(Ok(msg)) => ui.status(msg),
        Some(Err(e)) => ui.error(e),
        None => {}
    }
    ctx.data_mut(|d| d.insert_temp(previews_id(), previews));
    if cancel || esc {
        ui.dialog = None;
        ctx.data_mut(|d| d.remove::<Previews>(previews_id()));
    } else if ok {
        match core.set_project_settings(draft.settings.clone()) {
            Ok(_) => {
                ui.dialog = None;
                ctx.data_mut(|d| d.remove::<Previews>(previews_id()));
                ui.status("Saved the project settings");
            }
            Err(e) => {
                ui.error(e.to_string());
                ui.dialog = Some(Dialog::ProjectSettings(draft));
            }
        }
    } else {
        ui.dialog = Some(Dialog::ProjectSettings(draft));
    }
}

/// Draws `tab` for `settings` without previews or the project's plugins
/// (what [`super::settings_search`] indexes; the Plugins tab lists files,
/// not settings rows).
pub fn draw_tab_for_index(u: &mut Ui, tab: SettingsTab, s: &mut ProjectSettings) {
    let mut dragging = None;
    let mut fields = FieldCtx {
        files: &[],
        dragging_asset: &mut dragging,
        dragging_entities: &mut None,
        entities: &[],
    };
    let previews = Previews::default();
    match tab {
        SettingsTab::General => general_tab(u, s),
        SettingsTab::Window => window_tab(u, s),
        SettingsTab::Icon => icon_tab(u, s, &previews, &mut fields),
        SettingsTab::Splash => {
            let logo = u.ctx().load_texture(
                "settings-index-logo",
                egui::ColorImage::from_rgba_unmultiplied([1, 1], &[255, 255, 255, 255]),
                egui::TextureOptions::LINEAR,
            );
            splash_tab(u, s, &previews, &logo, &mut fields);
        }
        SettingsTab::Plugins => {}
        SettingsTab::Steam => {
            let _ = super::steam_settings_ui::steam_tab(u, &mut s.steam, &serde_json::Value::Null);
        }
    }
}

fn text_row(u: &mut Ui, label: &str, tip: &str, value: &mut String, hint: &str) {
    widgets::row_with_tip(u, label, Some(tip), |u| {
        u.add(
            egui::TextEdit::singleline(value)
                .hint_text(hint)
                .desired_width(f32::INFINITY),
        )
    });
}

fn general_tab(u: &mut Ui, s: &mut ProjectSettings) {
    text_row(
        u,
        "Game name",
        "Shown in the window title; the exported game is named after it.",
        &mut s.name,
        "",
    );
    text_row(
        u,
        "Version",
        "Your game's version, e.g. 1.0. Windows shows it in the executable's details.",
        &mut s.version,
        "1.0",
    );
    text_row(
        u,
        "Company",
        "You or your studio: the publisher Windows shows in the executable's details.",
        &mut s.company,
        "Your name or studio",
    );
    text_row(
        u,
        "Copyright",
        "Shown in the Windows executable's details and the macOS app's Get Info.",
        &mut s.copyright,
        "© 2026 Your Name",
    );
    u.add_space(6.0);
    u.label(RichText::new("Escape key in the exported game").strong());
    let mut menu = s.escape_menu != EscapeMenu::Off;
    if u.checkbox(&mut menu, "Escape opens the pause menu (Resume / Quit)")
        .on_hover_text(
            "A small built-in menu so players can always leave your game. \
             Untick it if your game has its own pause menu.",
        )
        .changed()
    {
        s.escape_menu = if menu {
            EscapeMenu::Auto
        } else {
            EscapeMenu::Off
        };
    }
    u.add_enabled_ui(menu, |u| {
        let mut always = s.escape_menu == EscapeMenu::Always;
        if u.checkbox(&mut always, "Even when my scripts use Escape")
            .on_hover_text(
                "Off: the pause menu steps aside when a script reads the Escape \
                 key, so your own menu gets it.",
            )
            .changed()
        {
            s.escape_menu = if always {
                EscapeMenu::Always
            } else {
                EscapeMenu::Auto
            };
        }
    });
    widgets::hint(
        u,
        match s.escape_menu {
            EscapeMenu::Auto => {
                "Escape opens the pause menu, unless your scripts use the Escape key themselves."
            }
            EscapeMenu::Always => "Escape always opens the pause menu.",
            EscapeMenu::Off => "Escape goes to your game like any other key.",
        },
    );
}

fn window_tab(u: &mut Ui, s: &mut ProjectSettings) {
    let mut mode = WindowMode::ALL
        .iter()
        .position(|m| *m == s.window_mode)
        .unwrap_or(0);
    let names = [
        "Windowed",
        "Fullscreen (borderless)",
        "Exclusive fullscreen",
    ];
    if widgets::combo_row(u, "Starts as", "project-window-mode", &mut mode, &names) {
        s.window_mode = WindowMode::ALL[mode];
    }
    widgets::hint(u, mode_hint(s.window_mode));
    u.add_space(4.0);
    let size_label = if s.window_mode == WindowMode::Exclusive {
        "Resolution"
    } else {
        "Window size"
    };
    let borderless = s.window_mode == WindowMode::Borderless;
    u.add_enabled_ui(!borderless, |u| {
        widgets::row_with_tip(
            u,
            size_label,
            Some("Width × height in pixels (at 100% display scale)."),
            |u| {
                let range = MIN_WINDOW_SIZE..=MAX_WINDOW_SIZE;
                widgets::number(u, egui::DragValue::new(&mut s.width).range(range.clone()));
                u.label("×");
                widgets::number(u, egui::DragValue::new(&mut s.height).range(range));
                let current = format!("{}×{}", s.width, s.height);
                egui::ComboBox::from_id_salt("project-window-presets")
                    .selected_text("Presets")
                    .width(90.0)
                    .show_ui(u, |u| {
                        for (w, h) in RESOLUTION_PRESETS {
                            let label = format!("{w}×{h}");
                            if u.selectable_label(label == current, &label).clicked() {
                                (s.width, s.height) = (w, h);
                            }
                        }
                    });
            },
        );
    });
    if borderless {
        widgets::hint(
            u,
            "Borderless fullscreen always uses the desktop's resolution; the size is used when players switch to a window.",
        );
    }
    widgets::row_with_tip(
        u,
        "Resizable",
        Some("Players can resize the window by its edges."),
        |u| widgets::checkbox(u, &mut s.resizable),
    );
    widgets::row_with_tip(
        u,
        "Vsync",
        Some(
            "Waits for the display between frames: no tearing, frame rate capped at the display's refresh rate. Scripts can change it (display.set_vsync).",
        ),
        |u| widgets::checkbox(u, &mut s.vsync),
    );
    widgets::row_with_tip(
        u,
        "Run in background",
        Some(
            "Off: the game pauses (sounds too) while another window has the focus, and continues when the player comes back.",
        ),
        |u| widgets::checkbox(u, &mut s.run_in_background),
    );
}

fn icon_tab(u: &mut Ui, s: &mut ProjectSettings, previews: &Previews, fields: &mut FieldCtx<'_>) {
    widgets::row_with_tip(
        u,
        "Icon",
        Some(
            "A square PNG in your project. The exported game uses it for its window, the Windows .exe, the macOS app and the Linux menu entry.",
        ),
        |u| {
            let mut value = (!s.icon.is_empty()).then(|| s.icon.clone());
            u.horizontal(|u| {
                u.set_width(u.available_width() - 30.0);
                if reflect::asset_field(u, "project-icon", &mut value, &IMAGE_EXTS, fields) {
                    s.icon = value.unwrap_or_default();
                }
            });
            if !s.icon.is_empty() && widgets::icon_button(u, icons::X, "Use Ember's icon").clicked()
            {
                s.icon.clear();
            }
        },
    );
    u.add_space(8.0);
    match previews.icon.as_ref().map(|(_, t, size)| (t, *size)) {
        Some((Ok(textures), size)) => {
            u.horizontal(|u| {
                for (tex, side) in textures.iter().zip(PREVIEW_SIZES) {
                    u.vertical(|u| {
                        // Shown at their size (256 at half size to fit).
                        let shown = if side > 128 { 128.0 } else { side as f32 };
                        let frame = egui::vec2(132.0f32.min(shown + 12.0), 156.0);
                        let (rect, _) = u.allocate_exact_size(frame, egui::Sense::hover());
                        let image = egui::Rect::from_center_size(
                            rect.center() - egui::vec2(0.0, 10.0),
                            egui::vec2(shown, shown),
                        );
                        u.painter().rect_filled(
                            image.expand(4.0),
                            CornerRadius::same(4),
                            PALETTE.bg_deep,
                        );
                        u.painter().image(
                            tex.id(),
                            image,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        u.painter().text(
                            egui::pos2(rect.center().x, rect.bottom() - 4.0),
                            egui::Align2::CENTER_BOTTOM,
                            format!("{side} px"),
                            egui::FontId::proportional(11.0),
                            PALETTE.text_dim,
                        );
                    });
                }
            });
            let note = icon_note(size);
            if size.is_some_and(|s| s < RECOMMENDED_ICON_SIZE) {
                u.label(
                    RichText::new(format!("{}  {note}", icons::WARNING)).color(PALETTE.warning),
                );
            } else {
                widgets::hint(u, &note);
            }
        }
        Some((Err(e), _)) => {
            u.label(RichText::new(format!("{}  {e}", icons::WARNING)).color(PALETTE.error));
        }
        None => {}
    }
    widgets::hint(
        u,
        "Windows shows the icon on the .exe itself; macOS on the app; on Linux the game ships a .png and a .desktop menu entry.",
    );
}

fn splash_tab(
    u: &mut Ui,
    s: &mut ProjectSettings,
    previews: &Previews,
    logo: &egui::TextureHandle,
    fields: &mut FieldCtx<'_>,
) {
    widgets::hint(
        u,
        "Shown while the exported game starts. Your game's clock starts when it fades out; a key or click skips it.",
    );
    widgets::row_with_tip(
        u,
        "Image",
        Some("A logo or title card (PNG or JPEG), scaled to fit the screen. Empty: no image."),
        |u| {
            let mut value = (!s.splash.image.is_empty()).then(|| s.splash.image.clone());
            u.horizontal(|u| {
                u.set_width(u.available_width() - 30.0);
                if reflect::asset_field(u, "project-splash", &mut value, &IMAGE_EXTS, fields) {
                    s.splash.image = value.unwrap_or_default();
                }
            });
            if !s.splash.image.is_empty() && widgets::icon_button(u, icons::X, "No image").clicked()
            {
                s.splash.image.clear();
            }
        },
    );
    widgets::row_with_tip(
        u,
        "Made with Ember",
        Some("Show Ember's logo with \"Made with Ember\" under your image."),
        |u| widgets::checkbox(u, &mut s.splash.made_with_ember),
    );
    let on = s.splash.enabled();
    u.add_enabled_ui(on, |u| {
        widgets::row_with_tip(
            u,
            "Duration",
            Some("Seconds the splash stays (longer if the game is still loading)."),
            |u| {
                widgets::add_slider(
                    u,
                    egui::Slider::new(
                        &mut s.splash.seconds,
                        MIN_SPLASH_SECONDS..=MAX_SPLASH_SECONDS,
                    )
                    .suffix(" s")
                    .step_by(0.1),
                )
            },
        );
        widgets::row_with_tip(u, "Background", Some("The colour around the image."), |u| {
            let mut c = s.splash.background;
            if u.color_edit_button_rgb(&mut c).changed() {
                s.splash.background = c.map(|v| v.clamp(0.0, 1.0));
            }
        });
    });
    u.add_space(6.0);
    if let Some((_, Err(e))) = &previews.splash
        && !s.splash.image.trim().is_empty()
    {
        u.label(RichText::new(format!("{}  {e}", icons::WARNING)).color(PALETTE.error));
    }
    if !on {
        widgets::hint(
            u,
            "Off: the game starts straight away. Choose an image or tick Made with Ember to add a splash.",
        );
        return;
    }
    // The preview: the player's own layout on a 16:9 screen.
    let width = u.available_width().min(400.0);
    let size = egui::vec2(width, width * 9.0 / 16.0);
    let (rect, _) = u.allocate_exact_size(size, egui::Sense::hover());
    let [r, g, b] = background_display(s.splash.background);
    let bg = Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8);
    let painter = u.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(4), bg);
    // Laid out on a 1280×720 screen, drawn scaled into the preview.
    let screen = Vec2::new(1280.0, 720.0);
    let scale = rect.width() / screen.x;
    let image = previews
        .splash
        .as_ref()
        .filter(|_| !s.splash.image.trim().is_empty())
        .and_then(|(_, r)| r.as_ref().ok());
    let layout = SplashLayout::new(
        screen,
        image.map(|(_, size)| *size),
        s.splash.made_with_ember,
    );
    let to_rect = |(pos, size): (Vec2, Vec2)| {
        egui::Rect::from_min_size(
            rect.min + egui::vec2(pos.x, pos.y) * scale,
            egui::vec2(size.x, size.y) * scale,
        )
    };
    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    if let (Some((tex, _)), Some(place)) = (image, layout.image) {
        painter.image(tex.id(), to_rect(place), uv, Color32::WHITE);
    }
    if let Some(place) = layout.logo {
        painter.image(logo.id(), to_rect(place), uv, Color32::WHITE);
    }
    if let Some((pos, font)) = layout.text {
        painter.text(
            rect.min + egui::vec2(pos.x, pos.y) * scale,
            egui::Align2::CENTER_TOP,
            MADE_WITH_EMBER,
            egui::FontId::proportional((font * scale).max(7.0)),
            Color32::from_rgb(235, 235, 242),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::harness::Harness;
    use egui::{Key, Modifiers};

    #[test]
    fn notes_explain_icons_and_window_modes() {
        assert!(icon_note(None).contains("Ember"));
        assert!(icon_note(Some(64)).contains("blurry"));
        assert!(icon_note(Some(512)).contains("sharp"));
        for m in WindowMode::ALL {
            assert!(!mode_hint(m).is_empty());
        }
        assert_eq!(SettingsTab::ALL.len(), 6);
    }

    fn png(side: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbaImage::from_pixel(side, side, image::Rgba([40, 120, 220, 255]))
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    /// Clicks a tab once the dialog has settled (it recentres as its
    /// content changes size).
    fn open_tab(h: &mut Harness, label: &str) {
        // The dialog grows into place over a few frames after it opens.
        let mut last = None;
        for _ in 0..60 {
            h.idle();
            let now = h.find(label);
            if now.is_some() && now == last {
                break;
            }
            last = now;
        }
        let at = h.find(label).unwrap().center();
        h.click(at);
        h.idle();
        h.idle();
    }

    #[test]
    fn the_dialog_edits_window_icon_and_splash_and_saves() {
        let mut h = Harness::new();
        let dir = h.core.project_dir.clone();
        std::fs::create_dir_all(dir.join("art")).unwrap();
        std::fs::write(dir.join("art/icon.png"), png(48)).unwrap();
        let ctx = h.ctx.clone();
        super::super::commands::run(
            super::super::commands::Command::ProjectSettings,
            &ctx,
            &mut h.core,
            &mut h.ui,
        );
        // The general tab has the publisher.
        h.idle();
        h.idle();
        assert!(h.find("Company").is_some() && h.find("Copyright").is_some());
        // The window tab offers the start modes.
        open_tab(&mut h, "Window");
        assert!(h.find_containing("A normal window").is_some());
        assert!(h.find("Run in background").is_some());
        // The icon tab previews every size, with Ember's icon by default.
        open_tab(&mut h, "Icon");
        assert!(h.find("256 px").is_some() && h.find("16 px").is_some());
        assert!(h.find_containing("Ember's flame").is_some());
        // Picked with the keyboard: Enter picks the file, it does not save
        // the dialog.
        super::super::assets::refresh(&h.core, &mut h.ui, true);
        let field = h.find_containing("None").unwrap().center();
        h.click(field);
        h.idle();
        h.type_text("icon.png");
        h.idle();
        h.key(Key::Enter, Modifiers::NONE);
        h.idle();
        let Some(Dialog::ProjectSettings(d)) = &mut h.ui.dialog else {
            panic!("Enter in the picker closed the dialog");
        };
        assert_eq!(d.settings.icon, "art/icon.png");
        assert_eq!(h.core.manifest.player.icon, "", "not saved yet");
        // A small icon warns.
        d.settings.splash.made_with_ember = true;
        d.settings.window_mode = WindowMode::Exclusive;
        h.idle();
        assert!(h.find_containing("blurry").is_some());
        // The Steam tab adds an achievement and shows the simulated Steam.
        open_tab(&mut h, "Steam");
        assert!(h.find_containing("Steam is off").is_some());
        assert!(h.find_containing("Simulated Steam").is_some());
        let Some(Dialog::ProjectSettings(d)) = &mut h.ui.dialog else {
            panic!("the dialog closed");
        };
        d.settings.steam.app_id = 480;
        h.idle();
        let add = h.find("Achievements").unwrap();
        h.click(add.right_center() + egui::vec2(14.0, 0.0));
        h.idle();
        h.idle();
        let Some(Dialog::ProjectSettings(d)) = &mut h.ui.dialog else {
            panic!("the dialog closed");
        };
        assert_eq!(
            d.settings.steam.achievements.len(),
            1,
            "+ adds an achievement"
        );
        assert_eq!(d.settings.steam.achievements[0].id, "ACH_1");
        open_tab(&mut h, "Splash Screen");
        assert!(
            h.find(MADE_WITH_EMBER).is_some(),
            "the preview shows the logo"
        );
        h.key(Key::Enter, Modifiers::NONE);
        h.idle();
        assert!(h.ui.dialog.is_none(), "saved and closed");
        let m = &h.core.manifest;
        assert_eq!(m.player.icon, "art/icon.png");
        assert!(m.player.splash.made_with_ember);
        assert_eq!(m.window.mode, WindowMode::Exclusive);
        assert_eq!(m.steam.app_id, 480);
        assert_eq!(m.steam.achievements[0].id, "ACH_1");
    }
}
