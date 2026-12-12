//! Editor plugins and tool scripts: Spark that runs in the editor.
//!
//! **What a plugin is.** Every `.spk` file directly in the project's
//! `editor/` folder, and directly in an `addons/<name>/` folder, is a
//! plugin (subfolders hold modules they `import`). Plugins are compiled
//! against the *editor's* API ([`api`]): selection, entities through undo,
//! assets, dialogs, the log, menu items and palette commands, inspector
//! sections drawn with an immediate-mode UI, and viewport gizmos. They are
//! never shipped with an exported game, and the game's script checks skip
//! them (see `ember_runtime::export::is_editor_only`).
//!
//! **Why it is safe.** A plugin runs on its own VM with an instruction
//! budget per call, in the editor process but without any way to reach
//! outside the project: files are read and written through validated
//! project paths only, and the scene is changed only through the
//! operations of [`api`], which check entities and finite values like the
//! RPC methods do. Every call that changes the scene is one undo step
//! (`EditorCore::begin_edit` / `end_edit`): a tool that adds a hundred
//! objects is undone with one Ctrl+Z. A call that fails is rolled back
//! completely (`cancel_edit`) and the plugin is *stopped*: its error goes
//! to the console and none of its menu items, hooks or inspector sections
//! run until its file changes (hot reload) or it is restarted in Project
//! Settings. Plugins change the scene in edit mode only.
//!
//! **Lifecycle.** Plugins load when the project opens and reload when
//! their file, or a module they import, changes on disk
//! ([`EditorCore::reload_changed_plugins`], polled with the game's
//! scripts). `on_load` registers menu items and commands; `on_unload`
//! runs before a reload or when the plugin is disabled. The editor calls
//! `on_selection_changed`, `on_scene_opened(path)` and
//! `on_scene_saved(path)` as those happen, `on_inspector(e)` whenever the
//! inspector shows entity `e`, and `on_draw_gizmos()` once a frame.
//!
//! **Immediate-mode inspector UI.** `on_inspector` describes its widgets
//! with `gui.button("Open")` and friends; the editor draws them after the
//! call. What the user did with a widget is delivered to the next call:
//! `gui.button` returns `true` in the call after the click, a field
//! returns its edited value. Widgets are matched by section, label and
//! position, so a plugin needs no ids.

mod api;
#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use ember_runtime::core::EntityId;
use ember_runtime::core::assets::AssetSource;
use ember_runtime::core::fsutil::atomic_write;
use ember_runtime::core::glam::{Vec3, Vec4};
use ember_runtime::scripts::AssetResolver;
use ember_runtime::{ScriptDiagnostic, script_diagnostics};
use serde::{Deserialize, Serialize};
use spark::{HookId, HostRegistry, Instance, Module, Value, Vm, VmConfig};

use super::{EditorCore, EditorError, EditorResult, invalid};

/// Instruction budget of a plugin call that the user started (a menu
/// item, a command, a tool run, a button).
pub const ACTION_BUDGET: u64 = 200_000_000;
/// Instruction budget of calls the editor makes on its own (hooks, each
/// inspector redraw, each frame's gizmos).
pub const HOOK_BUDGET: u64 = 5_000_000;
/// Most plugins loaded at once.
pub const MAX_PLUGINS: usize = 128;
/// Most menu items and commands one plugin registers.
pub const MAX_ACTIONS: usize = 256;
/// Most widgets one plugin draws in the inspector per call.
pub const MAX_WIDGETS: usize = 512;
/// Most gizmo lines one plugin draws per frame.
pub const MAX_GIZMO_LINES: usize = 20_000;
/// Longest plugin source file.
pub const MAX_PLUGIN_BYTES: usize = 1 << 20;
/// Longest label, menu path or message a plugin passes.
pub const MAX_TEXT: usize = 4096;
/// Where the disabled plugins are remembered (per project, per user).
const SETTINGS_FILE: &str = ".ember/plugins.json";
/// Largest settings file read.
const MAX_SETTINGS_BYTES: u64 = 1 << 20;

/// Hooks plugins may define (`fn on_load()` ...), in registration order.
const HOOKS: &[(&str, &[spark::Type])] = &[
    ("on_load", &[]),
    ("on_unload", &[]),
    ("on_selection_changed", &[]),
    ("on_scene_opened", &[spark::Type::Str]),
    ("on_scene_saved", &[spark::Type::Str]),
    ("on_inspector", &[spark::Type::Entity]),
    ("on_draw_gizmos", &[]),
];

/// Ids of [`HOOKS`] in the plugin registry.
#[derive(Clone, Copy, Debug)]
struct Hooks {
    load: HookId,
    unload: HookId,
    selection: HookId,
    scene_opened: HookId,
    scene_saved: HookId,
    inspector: HookId,
    gizmos: HookId,
}

/// Is `path` (normalized) a plugin: a `.spk` file directly in `editor/` or
/// directly in `addons/<name>/`?
pub fn is_plugin_path(path: &str) -> bool {
    if !path.ends_with(".spk") || path.split('/').any(|s| s.starts_with('.') || s.is_empty()) {
        return false;
    }
    let parts: Vec<&str> = path.split('/').collect();
    matches!(parts.as_slice(), ["editor", _] | ["addons", _, _])
}

/// Is `path` (normalized) editor-only code: anything under `editor/` or
/// `addons/` (plugins and the libraries they import), which runs against
/// the editor API and never on a game entity (like Unity's `Editor`
/// folders). Add Script does not offer these.
pub fn is_editor_script(path: &str) -> bool {
    path.ends_with(".spk") && (path.starts_with("editor/") || path.starts_with("addons/"))
}

/// The display name of a plugin: the file name without `.spk`, prefixed
/// with the addon's folder (`door_tools/inspector`) unless they are equal.
pub fn plugin_name(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    let stem = |f: &str| f.trim_end_matches(".spk").to_string();
    match parts.as_slice() {
        ["addons", addon, file] if stem(file) == *addon => (*addon).to_string(),
        ["addons", addon, file] => format!("{addon}/{}", stem(file)),
        [.., file] => stem(file),
        [] => String::new(),
    }
}

/// How a plugin is doing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "message", rename_all = "snake_case")]
pub enum PluginStatus {
    /// Loaded and running.
    Loaded,
    /// Turned off in Project Settings.
    Disabled,
    /// Does not compile (the first error).
    Error(String),
    /// Stopped after a runtime error (the error).
    Stopped(String),
}

/// A menu item (Tools menu) or palette command a plugin registered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PluginAction {
    /// Menu path below Tools (`Level/Spawn Ring`), or the command's label.
    pub label: String,
    /// The plugin function it calls.
    pub function: String,
    /// A menu item (otherwise a palette command only; menu items are in
    /// the palette too).
    pub menu: bool,
}

/// A plugin as tools see it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PluginInfo {
    /// Plugin file.
    pub path: String,
    /// Display name.
    pub name: String,
    /// Its state.
    pub status: PluginStatus,
    /// Menu items and commands it registered.
    pub actions: Vec<PluginAction>,
    /// It defines `fn run()`: a tool script, listed under Tools > Run Tool.
    pub tool: bool,
    /// It draws inspector sections.
    pub inspector: bool,
    /// It draws gizmos.
    pub gizmos: bool,
}

/// One widget of a plugin's inspector section.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginWidget {
    /// Text.
    Label {
        /// The text.
        text: String,
    },
    /// A button.
    Button {
        /// Widget key (see [`PluginEvent`]).
        key: String,
        /// Its label.
        label: String,
    },
    /// A checkbox.
    Checkbox {
        /// Widget key.
        key: String,
        /// Label.
        label: String,
        /// Current value.
        value: bool,
    },
    /// A number field.
    Float {
        /// Widget key.
        key: String,
        /// Label.
        label: String,
        /// Current value.
        value: f64,
    },
    /// An integer field.
    Int {
        /// Widget key.
        key: String,
        /// Label.
        label: String,
        /// Current value.
        value: i64,
    },
    /// A text field.
    Text {
        /// Widget key.
        key: String,
        /// Label.
        label: String,
        /// Current value.
        value: String,
    },
    /// A horizontal line.
    Separator,
}

/// A section (a card) a plugin adds to the inspector.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PluginSection {
    /// The plugin file.
    pub plugin: String,
    /// Card title.
    pub title: String,
    /// Its widgets, in order.
    pub widgets: Vec<PluginWidget>,
}

/// What the user did with an inspector widget, delivered to the plugin's
/// next `on_inspector` call.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct PluginEvent {
    /// The plugin file.
    pub plugin: String,
    /// The widget's key ([`PluginWidget`]).
    pub key: String,
    /// The new value (`null` for a click).
    #[serde(default)]
    pub value: EventValue,
}

/// A widget's new value.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum EventValue {
    /// A click.
    #[default]
    Click,
    /// A checkbox.
    Bool(bool),
    /// An integer field.
    Int(i64),
    /// A number field.
    Float(f64),
    /// A text field.
    Text(String),
}

/// A line a plugin drew in the viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GizmoLine {
    /// Start (world space).
    pub a: Vec3,
    /// End.
    pub b: Vec3,
    /// Linear RGBA.
    pub color: Vec4,
}

/// A dialog a plugin opened (`editor.message`, `editor.confirm`), waiting
/// for the GUI (or `plugin.dialogs` over RPC).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PluginDialog {
    /// Identifies it for [`EditorCore::answer_plugin_dialog`].
    pub id: u64,
    /// The plugin file.
    pub plugin: String,
    /// Title.
    pub title: String,
    /// Text.
    pub text: String,
    /// For a confirmation: the function OK calls.
    pub on_ok: Option<String>,
}

/// One loaded (or failed) plugin.
struct Plugin {
    path: String,
    status: PluginStatus,
    instance: Option<Instance<EditorCore>>,
    /// Source hash and imported modules' `(path, hash)` as last loaded.
    hash: u64,
    deps: Vec<(String, u64)>,
    actions: Vec<PluginAction>,
    /// Inspector sections from the last `on_inspector` call.
    sections: Vec<PluginSection>,
    /// Gizmo lines from the last frame.
    gizmos: Vec<GizmoLine>,
}

impl Plugin {
    fn info(&self) -> PluginInfo {
        let m = self.instance.as_ref().map(Instance::module);
        let has = |name: &str| m.is_some_and(|m| m.has_function(name));
        PluginInfo {
            path: self.path.clone(),
            name: plugin_name(&self.path),
            status: self.status.clone(),
            actions: self.actions.clone(),
            tool: m.is_some_and(|m| m.function_params("run").is_some_and(<[_]>::is_empty)),
            inspector: has("on_inspector"),
            gizmos: has("on_draw_gizmos"),
        }
    }

    fn running(&self) -> bool {
        self.status == PluginStatus::Loaded && self.instance.is_some()
    }
}

/// What kind of call is running, which decides what the API allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallKind {
    /// The user asked for it (menu, command, tool, dialog button): may
    /// change the scene.
    Action,
    /// `on_load` / `on_unload`: registers menu items and commands; changes
    /// nothing (loading a project must not edit its scene).
    Setup,
    /// An editor event hook (`on_selection_changed`, `on_scene_saved`,
    /// ...): may change the scene.
    Hook,
    /// `on_inspector`: draws widgets; may change the scene only when a
    /// widget was used.
    Inspector { events: bool },
    /// `on_draw_gizmos`: draws lines, changes nothing.
    Gizmos,
}

/// The inspector UI being recorded during an `on_inspector` call.
#[derive(Default)]
struct UiRecorder {
    plugin: String,
    events: HashMap<String, EventValue>,
    sections: Vec<PluginSection>,
    /// Times each `section + label` was used in this call (widget keys).
    seen: HashMap<String, usize>,
    widgets: usize,
}

/// The plugin call in progress.
struct Call {
    plugin: usize,
    kind: CallKind,
    /// Undo label of the call's changes.
    label: String,
    /// The call opened an undo step (`begin_edit`) for its changes.
    editing: bool,
    ui: Option<UiRecorder>,
    gizmos: Option<Vec<GizmoLine>>,
    /// The running module (to check function names the plugin passes).
    module: Option<Rc<Module<EditorCore>>>,
    /// Entities created by this call (bounded).
    created: usize,
}

/// Disabled plugins, saved per project.
#[derive(Debug, Default, Deserialize, Serialize)]
struct Settings {
    #[serde(default)]
    disabled: BTreeSet<String>,
}

/// The editor's plugins (see the module docs).
#[derive(Default)]
pub struct Plugins {
    registry: std::cell::OnceCell<Rc<(HostRegistry<EditorCore>, Hooks)>>,
    vm: Option<Vm>,
    list: Vec<Plugin>,
    settings: Settings,
    call: Option<Call>,
    dialogs: Vec<PluginDialog>,
    next_dialog: u64,
    /// Short messages for the status bar (`editor.status`).
    notices: Vec<String>,
    /// Selection and scene the hooks last saw.
    last_selection: Vec<EntityId>,
    last_scene: Option<String>,
    loaded_once: bool,
}

impl std::fmt::Debug for Plugins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plugins")
            .field("plugins", &self.list.len())
            .field("dialogs", &self.dialogs.len())
            .finish_non_exhaustive()
    }
}

impl Plugins {
    /// The registry (built on first use) and its hook ids.
    fn registry(&self) -> Result<Rc<(HostRegistry<EditorCore>, Hooks)>, String> {
        if let Some(r) = self.registry.get() {
            return Ok(Rc::clone(r));
        }
        let mut reg = api::build()?;
        let mut ids = Vec::new();
        for (name, params) in HOOKS {
            let id = reg.hook(name, params).map_err(|e| e.to_string())?;
            // The editor has no frame loop for coroutines.
            reg.forbid_waiting(id);
            ids.push(id);
        }
        let hooks = Hooks {
            load: ids[0],
            unload: ids[1],
            selection: ids[2],
            scene_opened: ids[3],
            scene_saved: ids[4],
            inspector: ids[5],
            gizmos: ids[6],
        };
        let r = Rc::new((reg, hooks));
        let _ = self.registry.set(Rc::clone(&r));
        Ok(r)
    }

    fn index(&self, path: &str) -> Option<usize> {
        self.list.iter().position(|p| p.path == path)
    }
}

/// Compiles a plugin from `source`, resolving imports against `assets`.
fn compile(
    registry: &HostRegistry<EditorCore>,
    assets: &dyn AssetSource,
    path: &str,
    source: &str,
    overrides: &HashMap<String, String>,
) -> Result<Module<EditorCore>, Vec<ScriptDiagnostic>> {
    let mut resolver = AssetResolver::new(assets, overrides);
    let module = spark::compile_with_imports(source, path, registry, &mut resolver)
        .map_err(|d| script_diagnostics(path, source, &d))?;
    if module.uses_coroutines() {
        let d = spark::Diagnostic::error(
            "editor plugins cannot use coroutines (`wait`, `start`): the editor has no frames to resume them in",
            spark::Span::new(0, 0, 1, 1),
        );
        return Err(script_diagnostics(path, source, &[d]));
    }
    Ok(module)
}

impl EditorCore {
    // ------------------------------------------------------------ loading

    fn plugin_settings_path(&self) -> std::path::PathBuf {
        self.project_dir.join(SETTINGS_FILE)
    }

    fn load_plugin_settings(&mut self) {
        let path = self.plugin_settings_path();
        let Ok(meta) = std::fs::metadata(&path) else {
            return;
        };
        if meta.len() > MAX_SETTINGS_BYTES {
            self.log
                .warn("plugins", format!("{SETTINGS_FILE} is too large; ignored"));
            return;
        }
        match std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str::<Settings>(&t).map_err(|e| e.to_string()))
        {
            Ok(s) => self.plugins.settings = s,
            Err(e) => {
                self.log
                    .warn("plugins", format!("{SETTINGS_FILE} ignored: {e}"));
            }
        }
    }

    fn save_plugin_settings(&mut self) -> EditorResult<()> {
        let path = self.plugin_settings_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| EditorError::Io(e.to_string()))?;
        }
        let text = serde_json::to_string_pretty(&self.plugins.settings)
            .map_err(|e| EditorError::Io(e.to_string()))?;
        atomic_write(&path, text.as_bytes())
            .map_err(|e| EditorError::Io(format!("{}: {e}", path.display())))
    }

    /// The plugin files of the project, sorted. Reads only `editor/` and
    /// the first level of `addons/` (this runs twice a second).
    fn plugin_paths(&self) -> Vec<String> {
        let files = |dir: &std::path::Path, prefix: &str| -> Vec<String> {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return Vec::new();
            };
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .filter_map(|e| e.file_name().into_string().ok())
                .map(|name| format!("{prefix}/{name}"))
                .filter(|p| is_plugin_path(p))
                .collect()
        };
        let mut paths = files(&self.project_dir.join("editor"), "editor");
        if let Ok(rd) = std::fs::read_dir(self.project_dir.join("addons")) {
            for e in rd.flatten() {
                if !e.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let Ok(name) = e.file_name().into_string() else {
                    continue;
                };
                paths.extend(files(&e.path(), &format!("addons/{name}")));
            }
        }
        paths.sort();
        paths.truncate(MAX_PLUGINS);
        paths
    }

    /// Loads every plugin of the project (the first time) or reloads the
    /// plugins whose file or imported modules changed, loads new ones and
    /// unloads deleted ones. Returns the plugin files that (re)loaded.
    pub fn reload_changed_plugins(&mut self) -> Vec<String> {
        if self.tools_only {
            return Vec::new();
        }
        if !self.plugins.loaded_once {
            self.plugins.loaded_once = true;
            self.load_plugin_settings();
            self.plugins.last_scene = Some(self.scene_path.clone());
            self.plugins.last_selection = self.selection.ids().to_vec();
        }
        let paths = self.plugin_paths();
        // Deleted plugins.
        let gone: Vec<String> = self
            .plugins
            .list
            .iter()
            .map(|p| p.path.clone())
            .filter(|p| !paths.contains(p))
            .collect();
        for path in gone {
            self.unload_plugin(&path);
            if let Some(i) = self.plugins.index(&path) {
                self.plugins.list.remove(i);
            }
            self.log.info("plugins", format!("{path} removed"));
        }
        let mut loaded = Vec::new();
        for path in paths {
            let changed = match self.plugins.index(&path) {
                None => true,
                Some(i) => {
                    let p = &self.plugins.list[i];
                    let hash = self
                        .assets
                        .read_string(&path)
                        .map(|s| spark::source_hash(&s))
                        .unwrap_or(0);
                    hash != p.hash
                        || p.deps.iter().any(|(d, h)| {
                            self.assets
                                .read_string(d)
                                .map(|s| spark::source_hash(&s))
                                .unwrap_or(0)
                                != *h
                        })
                }
            };
            if changed {
                self.load_plugin(&path);
                loaded.push(path);
            }
        }
        loaded
    }

    /// (Re)loads one plugin: unloads the running version, compiles the file
    /// and, unless it is disabled, runs `on_load`.
    fn load_plugin(&mut self, path: &str) {
        let reloading = self.plugins.index(path).is_some();
        self.unload_plugin(path);
        let source = self.assets.read_string(path);
        let hash = source.as_ref().map(|s| spark::source_hash(s)).unwrap_or(0);
        let mut plugin = Plugin {
            path: path.to_string(),
            status: PluginStatus::Loaded,
            instance: None,
            hash,
            deps: Vec::new(),
            actions: Vec::new(),
            sections: Vec::new(),
            gizmos: Vec::new(),
        };
        let compiled = match source {
            Err(e) => Err(e.to_string()),
            Ok(s) if s.len() > MAX_PLUGIN_BYTES => Err(format!(
                "the file is too large ({} bytes; at most {MAX_PLUGIN_BYTES})",
                s.len()
            )),
            Ok(s) => match self.plugins.registry() {
                Err(e) => Err(format!("the plugin API failed to register: {e}")),
                Ok(reg) => compile(&reg.0, self.assets.as_ref(), path, &s, &HashMap::new())
                    .map_err(|d| {
                        let first = d.iter().find(|d| d.is_error()).or(d.first());
                        first.map_or_else(
                            || "does not compile".to_string(),
                            |d| {
                                let mut text = format!("{}:{}: {}", d.line, d.col, d.message);
                                for h in &d.help {
                                    text.push_str("; ");
                                    text.push_str(h);
                                }
                                text
                            },
                        )
                    }),
            },
        };
        match compiled {
            Err(e) => {
                self.log.error("plugins", format!("{path}: {e}"));
                plugin.status = PluginStatus::Error(e);
            }
            Ok(module) => {
                plugin.deps = module
                    .dependencies()
                    .iter()
                    .map(|d| (d.path.clone(), d.hash))
                    .collect();
                plugin.instance = Some(Instance::new(Rc::new(module), 0));
                if self.plugins.settings.disabled.contains(path) {
                    plugin.status = PluginStatus::Disabled;
                }
            }
        }
        let i = match self.plugins.index(path) {
            Some(i) => {
                self.plugins.list[i] = plugin;
                i
            }
            None => {
                self.plugins.list.push(plugin);
                self.plugins.list.sort_by(|a, b| a.path.cmp(&b.path));
                self.plugins.index(path).unwrap_or(0)
            }
        };
        if !self.plugins.list[i].running() {
            return;
        }
        // Globals first (their initializers may use the API), then on_load.
        let init = self.call_plugin(i, CallKind::Setup, "load", |inst, vm, core| {
            inst.init_globals(vm, core).map(|()| Value::Unit)
        });
        if init.is_ok() {
            let hook = self.plugin_hooks().map(|h| h.load);
            if let Some(hook) = hook {
                let _ = self.call_plugin(i, CallKind::Setup, "load", |inst, vm, core| {
                    inst.call_hook_id(vm, hook, &[], core)
                });
            }
        }
        if self.plugins.list[i].running() {
            let verb = if reloading { "reloaded" } else { "loaded" };
            self.log.info("plugins", format!("{verb} {path}"));
        }
    }

    /// Runs `on_unload` of a running plugin and drops its registrations.
    fn unload_plugin(&mut self, path: &str) {
        let Some(i) = self.plugins.index(path) else {
            return;
        };
        if self.plugins.list[i].running()
            && let Some(hook) = self.plugin_hooks().map(|h| h.unload)
        {
            let _ = self.call_plugin(i, CallKind::Setup, "unload", |inst, vm, core| {
                inst.call_hook_id(vm, hook, &[], core)
            });
        }
        let p = &mut self.plugins.list[i];
        p.actions.clear();
        p.sections.clear();
        p.gizmos.clear();
        p.instance = None;
        let path = path.to_string();
        self.plugins.dialogs.retain(|d| d.plugin != path);
    }

    fn plugin_hooks(&self) -> Option<Hooks> {
        self.plugins.registry().ok().map(|r| r.1)
    }

    // ------------------------------------------------------------ calls

    /// Runs `f` on plugin `i`'s instance as a call of `kind`: on the
    /// plugins' VM with the call's budget, its scene changes recorded as
    /// one undo step labelled `label` (rolled back if it fails, which also
    /// stops the plugin and logs the error).
    fn call_plugin(
        &mut self,
        i: usize,
        kind: CallKind,
        label: &str,
        f: impl FnOnce(
            &mut Instance<EditorCore>,
            &mut Vm,
            &mut EditorCore,
        ) -> Result<Value, spark::RuntimeError>,
    ) -> Result<Value, String> {
        if self.plugins.call.is_some() {
            return Err("a plugin is already running".into());
        }
        let Some(mut instance) = self
            .plugins
            .list
            .get_mut(i)
            .filter(|p| p.status == PluginStatus::Loaded)
            .and_then(|p| p.instance.take())
        else {
            return Err("the plugin is not running".into());
        };
        let mut vm = self.plugins.vm.take().unwrap_or_else(|| {
            Vm::with_config(VmConfig {
                jit: spark::JitMode::Off,
                ..VmConfig::default()
            })
        });
        vm.config_mut().instruction_budget = Some(match kind {
            CallKind::Action => ACTION_BUDGET,
            _ => HOOK_BUDGET,
        });
        let path = self.plugins.list[i].path.clone();
        self.plugins.call = Some(Call {
            plugin: i,
            kind,
            label: format!("{}: {label}", plugin_name(&path)),
            editing: false,
            ui: None,
            gizmos: None,
            module: Some(Rc::clone(instance.module())),
            created: 0,
        });
        if matches!(kind, CallKind::Inspector { .. })
            && let Some(c) = &mut self.plugins.call
        {
            c.ui = Some(UiRecorder {
                plugin: path.clone(),
                ..UiRecorder::default()
            });
        }
        let result = f(&mut instance, &mut vm, self);
        for line in vm.take_output() {
            self.log.info(&path, line);
        }
        self.plugins.vm = Some(vm);
        let call = self.plugins.call.take();
        let editing = call.as_ref().is_some_and(|c| c.editing);
        if let Some(p) = self.plugins.list.get_mut(i)
            && p.path == path
        {
            p.instance = Some(instance);
        }
        match result {
            Ok(v) => {
                if editing {
                    self.end_edit();
                }
                if let Some(call) = call
                    && let Some(p) = self.plugins.list.get_mut(i)
                {
                    if let Some(ui) = call.ui {
                        p.sections = ui.sections;
                    }
                    if let Some(g) = call.gizmos {
                        p.gizmos = g;
                    }
                }
                Ok(v)
            }
            Err(e) => {
                if editing {
                    // Nothing of a failed call stays in the scene.
                    self.cancel_edit();
                }
                let message = e.to_string();
                self.log.error(
                    &path,
                    format!("plugin stopped: {message} (changes of this call were undone; save the file or restart it in Project Settings)"),
                );
                if let Some(p) = self.plugins.list.get_mut(i) {
                    p.status = PluginStatus::Stopped(message.clone());
                    p.sections.clear();
                    p.gizmos.clear();
                }
                Err(message)
            }
        }
    }

    /// Calls the API's mutating operations make first: refuses in play mode
    /// and in calls that must not change the scene, and opens the call's
    /// undo step.
    pub(crate) fn plugin_begin_change(&mut self) -> Result<(), String> {
        if self.play.is_some() {
            return Err("plugins change the scene in edit mode only (stop play mode first)".into());
        }
        let Some(call) = &self.plugins.call else {
            return Err("no plugin is running".into());
        };
        match call.kind {
            CallKind::Gizmos => {
                return Err("`on_draw_gizmos` only draws; it cannot change the scene".into());
            }
            CallKind::Setup => {
                return Err("`on_load` and `on_unload` cannot change the scene (do it from a menu item, a command or an event hook)".into());
            }
            CallKind::Inspector { events: false } => {
                return Err("`on_inspector` can change the scene only when a widget was used (in the call after a click or an edit)".into());
            }
            _ => {}
        }
        if call.editing {
            return Ok(());
        }
        let label = call.label.clone();
        // An interaction still open (a gizmo drag) becomes its own step.
        self.end_edit();
        self.begin_edit(&label);
        if let Some(c) = &mut self.plugins.call {
            c.editing = true;
        }
        Ok(())
    }

    /// The inspector UI of the running `on_inspector` call.
    fn plugin_ui(&mut self) -> Result<&mut UiRecorder, String> {
        self.plugins
            .call
            .as_mut()
            .and_then(|c| c.ui.as_mut())
            .ok_or_else(|| {
                "`gui.*` draws in the inspector: call it from `on_inspector`".to_string()
            })
    }

    /// Records an inspector widget and returns the event the user made
    /// with it since the last call, if any.
    pub(crate) fn plugin_widget(
        &mut self,
        label: &str,
        make: impl FnOnce(String) -> PluginWidget,
    ) -> Result<Option<EventValue>, String> {
        let ui = self.plugin_ui()?;
        if ui.widgets >= MAX_WIDGETS {
            return Err(format!("too many widgets (at most {MAX_WIDGETS} per call)"));
        }
        ui.widgets += 1;
        if ui.sections.is_empty() {
            ui.sections.push(PluginSection {
                plugin: ui.plugin.clone(),
                title: plugin_name(&ui.plugin),
                widgets: Vec::new(),
            });
        }
        let section = ui.sections.last().map_or("", |s| s.title.as_str());
        let base = format!("{section}\u{1f}{label}");
        let n = ui.seen.entry(base.clone()).or_insert(0);
        let key = format!("{base}\u{1f}{n}");
        *n += 1;
        let event = ui.events.remove(&key);
        if let Some(s) = ui.sections.last_mut() {
            s.widgets.push(make(key));
        }
        Ok(event)
    }

    /// Shows `value` in the widget recorded last (a field the user just
    /// edited shows its new value even if the plugin ignores it).
    pub(crate) fn plugin_update_last_widget(&mut self, value: EventValue) {
        let Ok(ui) = self.plugin_ui() else {
            return;
        };
        let Some(w) = ui.sections.last_mut().and_then(|s| s.widgets.last_mut()) else {
            return;
        };
        match (w, value) {
            (PluginWidget::Checkbox { value, .. }, EventValue::Bool(b)) => *value = b,
            (PluginWidget::Float { value, .. }, EventValue::Float(f)) => *value = f,
            (PluginWidget::Int { value, .. }, EventValue::Int(i)) => *value = i,
            (PluginWidget::Text { value, .. }, EventValue::Text(t)) => *value = t,
            _ => {}
        }
    }

    /// Starts a new inspector section (card).
    pub(crate) fn plugin_section(&mut self, title: &str) -> Result<(), String> {
        let ui = self.plugin_ui()?;
        if ui.sections.len() >= 32 {
            return Err("too many inspector sections (at most 32 per call)".into());
        }
        ui.sections.push(PluginSection {
            plugin: ui.plugin.clone(),
            title: title.to_string(),
            widgets: Vec::new(),
        });
        Ok(())
    }

    /// Adds a gizmo line to the running `on_draw_gizmos` call.
    pub(crate) fn plugin_gizmo(&mut self, a: Vec3, b: Vec3, color: Vec4) -> Result<(), String> {
        let lines = self
            .plugins
            .call
            .as_mut()
            .and_then(|c| c.gizmos.as_mut())
            .ok_or_else(|| {
                "`gizmo.*` draws in the viewport: call it from `on_draw_gizmos`".to_string()
            })?;
        if lines.len() >= MAX_GIZMO_LINES {
            return Err(format!(
                "too many gizmo lines (at most {MAX_GIZMO_LINES} per frame)"
            ));
        }
        lines.push(GizmoLine { a, b, color });
        Ok(())
    }

    /// Registers a menu item or command of the running plugin.
    pub(crate) fn plugin_add_action(
        &mut self,
        label: &str,
        function: &str,
        menu: bool,
    ) -> Result<(), String> {
        let i = self
            .plugins
            .call
            .as_ref()
            .map(|c| c.plugin)
            .ok_or("no plugin is running")?;
        let label = label.trim();
        if label.is_empty() || label.len() > 200 {
            return Err("the label must have 1 to 200 characters".into());
        }
        if menu && label.split('/').any(|s| s.trim().is_empty()) {
            return Err(format!("`{label}` is not a menu path (`Submenu/Item`)"));
        }
        let p = &mut self.plugins.list[i];
        if p.actions.len() >= MAX_ACTIONS {
            return Err(format!(
                "too many menu items and commands (at most {MAX_ACTIONS})"
            ));
        }
        let action = PluginAction {
            label: label.to_string(),
            function: function.to_string(),
            menu,
        };
        if !p.actions.contains(&action) {
            p.actions.push(action);
        }
        Ok(())
    }

    /// Opens a plugin dialog.
    pub(crate) fn plugin_dialog(
        &mut self,
        title: &str,
        text: &str,
        on_ok: Option<String>,
    ) -> Result<(), String> {
        let i = self
            .plugins
            .call
            .as_ref()
            .map(|c| c.plugin)
            .ok_or("no plugin is running")?;
        if self.plugins.dialogs.len() >= 16 {
            return Err("too many open dialogs (at most 16)".into());
        }
        self.plugins.next_dialog += 1;
        let d = PluginDialog {
            id: self.plugins.next_dialog,
            plugin: self.plugins.list[i].path.clone(),
            title: title.to_string(),
            text: text.to_string(),
            on_ok,
        };
        self.plugins.dialogs.push(d);
        Ok(())
    }

    /// Adds a status bar message.
    pub(crate) fn plugin_notice(&mut self, text: &str) {
        if self.plugins.notices.len() < 64 {
            self.plugins.notices.push(text.to_string());
        }
    }

    // ------------------------------------------------------------ public API

    /// Every plugin of the project and its state.
    pub fn plugin_list(&self) -> Vec<PluginInfo> {
        self.plugins.list.iter().map(Plugin::info).collect()
    }

    fn plugin_index(&self, path: &str) -> EditorResult<usize> {
        self.plugins.index(path).ok_or_else(|| {
            invalid(format!(
                "no plugin `{path}` (plugins are `.spk` files in `editor/` or `addons/<name>/`)"
            ))
        })
    }

    /// Runs function `function` of plugin `path`: a menu item, command or
    /// tool (`run`). Its scene changes are one undo step.
    ///
    /// # Errors
    /// No such plugin, it is not running, the function does not exist or
    /// takes parameters, play mode is on, or the call failed (it was undone
    /// and the plugin stopped).
    pub fn run_plugin(&mut self, path: &str, function: &str) -> EditorResult<()> {
        let i = self.plugin_index(path)?;
        if self.play.is_some() {
            return Err(EditorError::State(
                "plugins run in edit mode only (stop play mode first)".into(),
            ));
        }
        let p = &self.plugins.list[i];
        match &p.status {
            PluginStatus::Loaded => {}
            PluginStatus::Disabled => {
                return Err(EditorError::State(format!(
                    "the plugin `{path}` is disabled"
                )));
            }
            PluginStatus::Error(e) => {
                return Err(EditorError::State(format!(
                    "the plugin `{path}` does not compile: {e}"
                )));
            }
            PluginStatus::Stopped(e) => {
                return Err(EditorError::State(format!(
                    "the plugin `{path}` stopped after an error ({e}); restart it first"
                )));
            }
        }
        let takes_nothing = p
            .instance
            .as_ref()
            .and_then(|inst| inst.module().function_params(function))
            .is_some_and(<[_]>::is_empty);
        if !takes_nothing {
            return Err(invalid(format!(
                "the plugin `{path}` has no function `{function}()` without parameters"
            )));
        }
        let label = self.plugins.list[i]
            .actions
            .iter()
            .find(|a| a.function == function)
            .map_or_else(
                || function.to_string(),
                |a| a.label.rsplit('/').next().unwrap_or(&a.label).to_string(),
            );
        let function = function.to_string();
        self.call_plugin(i, CallKind::Action, &label, |inst, vm, core| {
            inst.call(vm, &function, &[], core)
        })
        .map(|_| ())
        .map_err(|e| EditorError::State(format!("{path}: {e}")))
    }

    /// Enables or disables a plugin (remembered per project in
    /// `.ember/plugins.json`). Disabling runs its `on_unload`; enabling
    /// loads it again.
    ///
    /// # Errors
    /// No such plugin, or the settings could not be saved.
    pub fn set_plugin_enabled(&mut self, path: &str, enabled: bool) -> EditorResult<()> {
        self.plugin_index(path)?;
        let changed = if enabled {
            self.plugins.settings.disabled.remove(path)
        } else {
            self.plugins.settings.disabled.insert(path.to_string())
        };
        if changed {
            if enabled {
                self.load_plugin(path);
            } else {
                self.unload_plugin(path);
                if let Some(i) = self.plugins.index(path) {
                    // Keep the compiled module for the next enable.
                    self.plugins.list[i].status = PluginStatus::Disabled;
                    self.plugins.list[i].hash = 0;
                }
            }
            self.save_plugin_settings()?;
        }
        Ok(())
    }

    /// Reloads every plugin from disk (restarting stopped ones) and picks
    /// up new and deleted plugin files. Returns how many plugins there are.
    pub fn reload_all_plugins(&mut self) -> usize {
        for p in &mut self.plugins.list {
            // Forces the reload below.
            p.hash = 0;
        }
        self.reload_changed_plugins();
        self.plugins.list.len()
    }

    /// Restarts a plugin: reloads it from disk (after an error stopped it,
    /// for example).
    ///
    /// # Errors
    /// No such plugin.
    pub fn restart_plugin(&mut self, path: &str) -> EditorResult<()> {
        self.plugin_index(path)?;
        self.load_plugin(path);
        Ok(())
    }

    /// Runs the plugins' `on_inspector` for entity `id`, delivering
    /// `events` (what the user did with their widgets since the last call),
    /// and returns the sections to draw. Plugins without `on_inspector`
    /// and stopped plugins draw nothing.
    pub fn plugin_inspector(&mut self, id: EntityId, events: &[PluginEvent]) -> Vec<PluginSection> {
        if self.play.is_some() || !self.world.contains(id) {
            return Vec::new();
        }
        let Some(hook) = self.plugin_hooks().map(|h| h.inspector) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for i in 0..self.plugins.list.len() {
            let p = &self.plugins.list[i];
            if !p.running() || !p.instance.as_ref().is_some_and(|x| x.has_hook_id(hook)) {
                continue;
            }
            let path = p.path.clone();
            let mine: HashMap<String, EventValue> = events
                .iter()
                .filter(|e| e.plugin == path)
                .map(|e| (e.key.clone(), e.value.clone()))
                .collect();
            let kind = CallKind::Inspector {
                events: !mine.is_empty(),
            };
            let label = mine
                .keys()
                .next()
                .and_then(|k| k.split('\u{1f}').nth(1))
                .unwrap_or("inspector")
                .to_string();
            let had_events = !mine.is_empty();
            let mut r = self.call_plugin(i, kind, &label, |inst, vm, core| {
                if let Some(ui) = core.plugins.call.as_mut().and_then(|c| c.ui.as_mut()) {
                    ui.events = mine;
                }
                inst.call_hook_id(vm, hook, &[Value::Entity(id.0)], core)
            });
            // Widgets drawn before the one that was used show the state from
            // before the change: draw once more so the section is current.
            if r.is_ok() && had_events && self.world.contains(id) {
                r = self.call_plugin(
                    i,
                    CallKind::Inspector { events: false },
                    "inspector",
                    |inst, vm, core| inst.call_hook_id(vm, hook, &[Value::Entity(id.0)], core),
                );
            }
            if r.is_ok() {
                out.extend(self.plugins.list[i].sections.iter().cloned());
            }
        }
        out
    }

    /// The lines plugins drew in the viewport last frame
    /// ([`EditorCore::update_plugin_gizmos`]).
    pub fn plugin_gizmo_lines(&self) -> impl Iterator<Item = &GizmoLine> {
        self.plugins
            .list
            .iter()
            .filter(|p| p.running())
            .flat_map(|p| p.gizmos.iter())
    }

    /// Runs every plugin's `on_draw_gizmos` (once a frame, in edit mode).
    pub fn update_plugin_gizmos(&mut self) {
        let Some(hook) = self.plugin_hooks().map(|h| h.gizmos) else {
            return;
        };
        for i in 0..self.plugins.list.len() {
            let p = &mut self.plugins.list[i];
            if !p.running() || !p.instance.as_ref().is_some_and(|x| x.has_hook_id(hook)) {
                continue;
            }
            if self.play.is_some() {
                p.gizmos.clear();
                continue;
            }
            let _ = self.call_plugin(i, CallKind::Gizmos, "gizmos", |inst, vm, core| {
                if let Some(c) = core.plugins.call.as_mut() {
                    c.gizmos = Some(Vec::new());
                }
                inst.call_hook_id(vm, hook, &[], core)
            });
        }
    }

    /// Calls hook `hook` with `args` on every running plugin that defines it.
    fn plugin_broadcast(&mut self, hook: impl Fn(&Hooks) -> HookId, label: &str, args: &[Value]) {
        let Some(hook) = self.plugin_hooks().map(|h| hook(&h)) else {
            return;
        };
        for i in 0..self.plugins.list.len() {
            let p = &self.plugins.list[i];
            if !p.running() || !p.instance.as_ref().is_some_and(|x| x.has_hook_id(hook)) {
                continue;
            }
            let _ = self.call_plugin(i, CallKind::Hook, label, |inst, vm, core| {
                inst.call_hook_id(vm, hook, args, core)
            });
        }
    }

    /// Tells the plugins what changed since the last tick: the selection
    /// (`on_selection_changed`) and the open scene (`on_scene_opened`).
    /// [`EditorCore::tick`] calls it.
    pub fn tick_plugins(&mut self) {
        // Plugins edit the scene; in play mode the inspector and selection
        // show the running game, which they do not touch.
        if !self.plugins.loaded_once || self.plugins.list.is_empty() || self.play.is_some() {
            return;
        }
        if self.plugins.last_scene.as_deref() != Some(self.scene_path.as_str()) {
            self.plugins.last_scene = Some(self.scene_path.clone());
            let path = Value::str(&self.scene_path);
            self.plugin_broadcast(|h| h.scene_opened, "scene opened", &[path]);
        }
        if self.plugins.last_selection.as_slice() != self.selection.ids() {
            self.plugins.last_selection = self.selection.ids().to_vec();
            self.plugin_broadcast(|h| h.selection, "selection", &[]);
        }
    }

    /// Calls the plugins' `on_scene_saved(path)`.
    pub(crate) fn notify_plugins_saved(&mut self, path: &str) {
        if self.plugins.list.is_empty() {
            return;
        }
        let path = Value::str(path);
        self.plugin_broadcast(|h| h.scene_saved, "scene saved", &[path]);
    }

    /// Dialogs plugins opened that wait for an answer.
    pub fn plugin_dialogs(&self) -> &[PluginDialog] {
        &self.plugins.dialogs
    }

    /// Closes a plugin dialog; `ok` on a confirmation runs its function
    /// (one undo step).
    ///
    /// # Errors
    /// No such dialog, or the function failed.
    pub fn answer_plugin_dialog(&mut self, id: u64, ok: bool) -> EditorResult<()> {
        let at = self
            .plugins
            .dialogs
            .iter()
            .position(|d| d.id == id)
            .ok_or_else(|| invalid(format!("no plugin dialog {id}")))?;
        let d = self.plugins.dialogs.remove(at);
        match (ok, d.on_ok) {
            (true, Some(f)) => self.run_plugin(&d.plugin, &f),
            _ => Ok(()),
        }
    }

    /// Status messages plugins posted since the last call.
    pub fn take_plugin_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.plugins.notices)
    }

    /// Members after a dot at `offset` of a plugin's source, typed against
    /// the editor API (completion in the script editor for `editor/` and
    /// `addons/` files).
    pub(crate) fn plugin_members_at(
        &self,
        path: &str,
        source: &str,
        offset: usize,
        overrides: &HashMap<String, String>,
    ) -> Option<spark::MemberList> {
        let reg = self.plugins.registry().ok()?;
        let mut resolver = AssetResolver::new(self.assets.as_ref(), overrides);
        spark::members_at(source, path, &reg.0, &mut resolver, offset)
    }

    /// Diagnostics of a plugin file's source (unsaved text), compiled
    /// against the editor's API: what the script editor shows for files in
    /// `editor/` and `addons/`.
    pub fn lint_plugin_source(
        &self,
        path: &str,
        source: &str,
        overrides: &HashMap<String, String>,
    ) -> Vec<ScriptDiagnostic> {
        let reg = match self.plugins.registry() {
            Ok(r) => r,
            Err(e) => {
                log::error!("the editor plugin API failed to register: {e}");
                return Vec::new();
            }
        };
        match compile(&reg.0, self.assets.as_ref(), path, source, overrides) {
            Ok(m) => script_diagnostics(path, source, m.warnings()),
            Err(d) => d,
        }
    }
}
