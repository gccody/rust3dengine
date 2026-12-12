//! The contract between the Scene Settings panel and its sections.
//!
//! A section is a plain value ([`Section`]): a title, an icon, search
//! keywords, the settings it owns and a function that draws its rows. The
//! panel lays the sections out in the order of
//! [`super::sections::SECTIONS`] and gives each the same frame: a
//! collapsible card with an optional enable checkbox in its header, a
//! "modified" marker, and a menu to reset, copy or paste the section. None
//! of that is the section's business, so a new renderer feature adds its
//! settings with one file and one line in the list, without touching the
//! layout code.
//!
//! The settings a section owns are named by their JSON path in
//! [`SceneSettings`] (`"environment.fog"`, `"gravity"`). The panel uses them
//! to reset, copy and paste the section, to show whether it differs from the
//! defaults, and to know which settings no section draws (those are edited
//! generically under "Other settings", so a setting added to the engine is
//! never invisible).

use egui::Ui;
use ember_runtime::core::World;
use ember_runtime::core::scene::SceneSettings;
use serde_json::Value as Json;

use super::super::commands::Command;
use super::super::reflect::FieldCtx;
use super::sun::SunEdit;

/// One section of the Scene Settings panel.
#[derive(Clone, Copy, Debug)]
pub struct Section {
    /// Stable identifier (collapse state, RPC/test lookup).
    pub id: &'static str,
    /// Card title.
    pub title: &'static str,
    /// Card icon (a [`super::super::icons`] glyph).
    pub icon: &'static str,
    /// Extra words the panel's search matches (row labels, synonyms).
    pub keywords: &'static str,
    /// JSON paths in [`SceneSettings`] this section draws (dotted, e.g.
    /// `"environment.fog"`).
    pub owns: &'static [&'static str],
    /// The setting the header checkbox switches, if the section can be
    /// turned off as a whole (its rows are then shown disabled, not
    /// hidden, so nothing moves under the cursor).
    pub enabled: Option<fn(&mut SceneSettings) -> &mut bool>,
    /// Whether the card starts open.
    pub default_open: bool,
    /// Draws the rows; returns true when a value changed.
    pub body: fn(&mut Ui, &mut SectionCtx<'_, '_>) -> bool,
}

/// An operation a section asks the panel to run after drawing.
#[derive(Clone, Debug, PartialEq)]
pub enum PanelAction {
    /// Run an editor command (shared with the menus and the palette), e.g.
    /// a bake button.
    Command(Command),
    /// Create a directional light as the scene's sun.
    CreateSun,
    /// Select an entity (and show it in the inspector).
    Select(ember_runtime::core::EntityId),
    /// Set how an irradiance volume is relit at run time (one undo step).
    SetVolumeUpdate(
        ember_runtime::core::EntityId,
        ember_runtime::core::lighting::GiUpdate,
    ),
    /// Apply a sky preset (sky, exposure and sun; its own undo step).
    SkyPreset(crate::core::SkyPreset),
    /// Show the Scene view in a debug view, or back in the lit view when it
    /// already shows it (the Exposure card's False colour button).
    ToggleDebugView(ember_runtime::renderer::DebugView),
    /// Create a post-process volume (a global one applies everywhere) and
    /// select it.
    CreatePostVolume {
        /// Whether it applies everywhere instead of in its box.
        global: bool,
    },
    /// A Lighting Scenarios operation (one undo step).
    Scenario(super::scenarios::ScenarioAction),
    /// Apply a dynamic GI quality preset (one undo step).
    DynamicGiQuality(ember_runtime::core::lighting::LightingQuality),
    /// Add a level-wide dynamic GI volume at a quality (one undo step).
    AddDynamicGi(ember_runtime::core::lighting::LightingQuality),
}

/// What a section's rows may read and change.
pub struct SectionCtx<'a, 'f> {
    /// The settings being edited (written back by the panel).
    pub settings: &'a mut SceneSettings,
    /// Defaults to compare against (reset arrows).
    pub defaults: &'a SceneSettings,
    /// Asset pickers and drag-and-drop state.
    pub fields: &'a mut FieldCtx<'f>,
    /// The files a LUT picker offers (`.cube` tables and LUT strips).
    pub lut_files: &'a [String],
    /// The scene being edited (read only; e.g. the sun's entity).
    pub world: &'a World,
    /// The scene's sun, when it has one, editable in place (see
    /// [`super::sun`]).
    pub sun: Option<&'a mut SunEdit>,
    /// Operations to run after the panel is drawn (bake buttons, "Create
    /// sun"); they need the editor mutably, which rows do not have.
    pub actions: &'a mut Vec<PanelAction>,
    /// The game is running: edits affect it only and are discarded on Stop.
    pub playing: bool,
    /// The irradiance bake queue (the Baked Lighting section's progress).
    pub bake: &'a super::super::lighting_ui::BakeView,
    /// The lightmap bake and the scene's lightmaps (the Lightmaps section).
    pub lightmaps: &'a super::super::lightmap_ui::LightmapView,
    /// Whether the section's header checkbox is on (rows are disabled when
    /// off).
    pub section_enabled: bool,
}

impl std::fmt::Debug for SectionCtx<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SectionCtx")
            .field("playing", &self.playing)
            .field("sun", &self.sun.is_some())
            .finish()
    }
}

/// The value at a dotted JSON path.
pub fn get_path<'v>(root: &'v Json, path: &str) -> Option<&'v Json> {
    path.split('.').try_fold(root, |v, k| v.get(k))
}

/// Replaces the value at a dotted JSON path (intermediate objects must
/// exist). Returns whether it was found.
pub fn set_path(root: &mut Json, path: &str, value: Json) -> bool {
    let mut cur = root;
    let mut keys = path.split('.').peekable();
    while let Some(k) = keys.next() {
        let Some(next) = cur.get_mut(k) else {
            return false;
        };
        if keys.peek().is_none() {
            *next = value;
            return true;
        }
        cur = next;
    }
    false
}

/// The owned values of `section` in `settings`, as a JSON object keyed by
/// path (what "Copy settings" puts on the clipboard).
pub fn owned_values(section: &Section, settings: &SceneSettings) -> Json {
    let root = serde_json::to_value(settings).unwrap_or(Json::Null);
    let mut out = serde_json::Map::new();
    for p in section.owns {
        if let Some(v) = get_path(&root, p) {
            out.insert((*p).to_string(), v.clone());
        }
    }
    Json::Object(out)
}

/// Whether any owned value of `section` differs from `defaults`.
pub fn is_modified(section: &Section, settings: &SceneSettings, defaults: &SceneSettings) -> bool {
    owned_values(section, settings) != owned_values(section, defaults)
}

/// Writes `values` (an object keyed by owned path, as from
/// [`owned_values`]) into `settings`. Paths the section does not own are
/// ignored; a value of the wrong shape or one the engine does not support
/// ([`SceneSettings::validate_change`]) fails the whole paste and leaves
/// `settings` untouched.
pub fn apply_values(
    section: &Section,
    settings: &mut SceneSettings,
    values: &Json,
) -> Result<(), String> {
    let Json::Object(map) = values else {
        return Err("expected an object of settings".into());
    };
    let mut root = serde_json::to_value(&*settings).map_err(|e| e.to_string())?;
    let mut applied = 0;
    for (k, v) in map {
        if section.owns.contains(&k.as_str()) && set_path(&mut root, k, v.clone()) {
            applied += 1;
        }
    }
    if applied == 0 {
        return Err(format!("no {} settings in the pasted text", section.title));
    }
    let mut next: SceneSettings =
        serde_json::from_value(root).map_err(|e| format!("invalid settings: {e}"))?;
    next.environment.migrate_legacy_exposure();
    // Pasted text is user input: refuse values the renderer does not
    // support (MSAA 3, nine cascades) instead of storing them.
    next.validate_change(settings).map_err(|e| e.to_string())?;
    *settings = next;
    Ok(())
}

/// Restores the owned values of `section` to their defaults.
pub fn reset(section: &Section, settings: &mut SceneSettings, defaults: &SceneSettings) {
    let values = owned_values(section, defaults);
    // The defaults always have the owned paths, so this cannot fail.
    let _ = apply_values(section, settings, &values);
}

/// The clipboard text of a section's settings.
pub fn clipboard_text(section: &Section, settings: &SceneSettings) -> String {
    let body = serde_json::json!({
        "ember_scene_settings": section.id,
        "values": owned_values(section, settings),
    });
    serde_json::to_string_pretty(&body).unwrap_or_default()
}

/// Longest clipboard text read as settings (a section's settings are a
/// few hundred bytes; the clipboard may hold anything).
pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;

/// The values in a clipboard text made by [`clipboard_text`] (or a bare
/// object of paths). The text comes from the system clipboard, so anything
/// else (too long, not JSON, not an object) is refused with a message.
pub fn parse_clipboard(text: &str) -> Result<Json, String> {
    if text.len() > MAX_CLIPBOARD_BYTES {
        return Err(format!(
            "the clipboard holds {} KB of text, not scene settings (copy a section first)",
            text.len() / 1024
        ));
    }
    if text.trim().is_empty() {
        return Err("the clipboard is empty (copy a section first)".into());
    }
    let v: Json = serde_json::from_str(text.trim()).map_err(|_| {
        "the clipboard does not hold scene settings (copy a section first)".to_string()
    })?;
    let values = match v.get("values") {
        Some(values) => values.clone(),
        None => v,
    };
    if !values.is_object() {
        return Err("the clipboard does not hold scene settings (copy a section first)".into());
    }
    Ok(values)
}

/// Environment keys no section owns (edited generically under "Other
/// settings").
pub fn unowned_environment_keys(sections: &[Section], settings: &SceneSettings) -> Vec<String> {
    let env = serde_json::to_value(&settings.environment).unwrap_or(Json::Null);
    let Json::Object(map) = env else {
        return Vec::new();
    };
    map.keys()
        .filter(|k| {
            let path = format!("environment.{k}");
            !sections.iter().any(|s| {
                s.owns
                    .iter()
                    .any(|o| *o == path || path.starts_with(&format!("{o}.")))
            })
        })
        .cloned()
        .collect()
}

/// Words people search for that the sections name differently: the
/// abbreviations and other engines' names of the same things (a technical
/// artist from Unreal types "post", "PP", "GI" or "DOF"). A query word
/// equal to an alias also matches its expansions.
pub const SEARCH_ALIASES: &[(&str, &[&str])] = &[
    ("post", &["post-processing"]),
    ("pp", &["post-processing"]),
    ("postfx", &["post-processing"]),
    ("postprocess", &["post-processing"]),
    ("postprocessing", &["post-processing"]),
    ("post-process", &["post-processing"]),
    ("effects", &["post-processing"]),
    ("fx", &["post-processing"]),
    ("gi", &["global illumination"]),
    ("lumen", &["global illumination"]),
    ("ao", &["ambient occlusion"]),
    ("hbao", &["ambient occlusion"]),
    ("gtao", &["ambient occlusion"]),
    ("dof", &["depth of field"]),
    ("bokeh", &["depth of field"]),
    ("tonemap", &["tonemapping"]),
    ("tone-mapping", &["tonemapping"]),
    ("cc", &["grading"]),
    ("correction", &["grading"]),
    ("lut", &["look up table"]),
    ("luts", &["look up table"]),
    ("taa", &["anti-aliasing"]),
    ("smaa", &["anti-aliasing"]),
    ("antialiasing", &["anti-aliasing"]),
    ("skylight", &["ambient"]),
    ("godrays", &["god rays"]),
    ("adaptation", &["eye adaptation"]),
    ("histogram", &["metering"]),
    ("brightness", &["exposure"]),
    ("color", &["colour"]),
    ("grey", &["gray"]),
];

/// Whether `section` matches a search: every word of `query` (or one of
/// its [`SEARCH_ALIASES`]) appears in its title or keywords
/// (case-insensitive). An empty query matches everything.
pub fn matches(section: &Section, query: &str) -> bool {
    let hay = format!("{} {} {}", section.title, section.keywords, section.id).to_lowercase();
    query.split_whitespace().all(|w| {
        let w = w.to_lowercase();
        hay.contains(&w)
            || SEARCH_ALIASES
                .iter()
                .filter(|(alias, _)| *alias == w)
                .flat_map(|(_, expansions)| expansions.iter())
                .any(|e| hay.contains(e))
    })
}
