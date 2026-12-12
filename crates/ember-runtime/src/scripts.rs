//! Script compilation, caching, instancing and hook dispatch.
//!
//! This module is the only place that talks to the Spark compiler/VM API;
//! the rest of the runtime works in terms of entity ids and hook kinds.
//!
//! Scripts may `import` other scripts. Imports are resolved against the
//! project's assets (paths validated by [`normalize_path`], `.spk` only) and
//! compiled into each importing module, so the runtime records every
//! module's dependencies: when an imported file changes, every script that
//! (directly or indirectly) imports it is recompiled and its running
//! instances are migrated.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::time::{Duration, Instant};

use ember_core::assets::{AssetSource, normalize_path};
use ember_core::profiler;
use ember_core::{EntityId, FieldValue, Script};
use serde::Serialize;
use spark::{
    Delivery, HookId, HostRegistry, ImportResolver, Message, ResolvedImport, StandardHooks, Value,
    Vm, VmConfig,
};
use std::collections::BTreeMap as FieldMap;

type Module = spark::Module<GameState>;

mod coroutines;
pub use coroutines::CoroutineEntry;
mod debug;
pub use debug::{
    BreakpointRule, DebugFrame, DebugOrigin, DebugPause, DebugScopes, DebugVar, Flow, HitCount,
    MAX_LOG_MESSAGE, OriginKind,
};

use crate::bindings::{build_registry, field_value};
use crate::state::{GameState, InstanceSlot};

/// How serious a [`ScriptDiagnostic`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ScriptSeverity {
    /// The script does not compile.
    Error,
    /// The script compiles but probably does not do what was meant (a
    /// misspelt hook name the engine never calls, for example).
    Warning,
}

/// A compiler diagnostic in a form suitable for the editor and RPC clients.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScriptDiagnostic {
    /// Script asset path.
    pub path: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column.
    pub col: u32,
    /// 1-based column one past the end of the reported region on `line`
    /// (a region spanning lines ends at the end of its first line), so an
    /// editor can underline exactly the offending text. Equal to `col` when
    /// the region is empty.
    pub end_col: u32,
    /// Error or warning.
    pub severity: ScriptSeverity,
    /// Message.
    pub message: String,
    /// Advice below the message, e.g. ``did you mean `speed`?`` for a
    /// misspelt name (the compiler's notes without their `help: ` prefix).
    pub help: Vec<String>,
    /// Text that replaces the region `col..end_col` on `line` to fix the
    /// problem (the closest known name for a misspelt one), offered by the
    /// editor as a quick fix.
    pub suggestion: Option<String>,
    /// The text the `suggestion` replaces (the region's text when the script
    /// was checked), so an editor applies the fix only while the code still
    /// says it. `None` without a suggestion.
    pub replaces: Option<String>,
    /// Rustc-style rendering with source excerpt.
    pub rendered: String,
    /// The reported code does nothing (an unused variable): editors draw it
    /// faded rather than underlined.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unnecessary: bool,
    /// Whole lines whose deletion fixes the problem without changing what
    /// the script does (the `let` of an unused variable), offered by the
    /// editor as a "remove" quick fix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub removal: Option<ScriptRemoval>,
}

/// Lines to delete to fix a diagnostic (see [`ScriptDiagnostic::removal`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScriptRemoval {
    /// First line (1-based).
    pub line: u32,
    /// Last line (inclusive).
    pub end_line: u32,
    /// The text of those lines when the script was checked (without the
    /// last newline), so an editor deletes them only while the code still
    /// says it.
    pub text: String,
}

/// The whole lines holding `span` when nothing else shares them (only
/// whitespace before the span on its first line and after it on its last),
/// as a [`ScriptRemoval`].
fn whole_lines(source: &str, span: spark::Span) -> Option<ScriptRemoval> {
    let (start, end) = (span.start as usize, span.end as usize);
    if start >= end || end > source.len() {
        return None;
    }
    let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = source[end..].find('\n').map_or(source.len(), |i| end + i);
    let before = source.get(line_start..start)?;
    let after = source.get(end..line_end)?;
    if !before.trim().is_empty() || !after.trim().is_empty() {
        return None;
    }
    let text = &source[line_start..line_end];
    let line = u32::try_from(source[..line_start].matches('\n').count() + 1).ok()?;
    let end_line = line.checked_add(u32::try_from(text.matches('\n').count()).ok()?)?;
    Some(ScriptRemoval {
        line,
        end_line,
        text: text.to_string(),
    })
}

impl ScriptDiagnostic {
    /// Returns `true` for errors (the script does not compile).
    #[must_use]
    pub fn is_error(&self) -> bool {
        self.severity == ScriptSeverity::Error
    }
}

impl std::fmt::Display for ScriptDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}:{}: {}",
            self.path, self.line, self.col, self.message
        )
    }
}

/// Lifecycle hooks the engine invokes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hook {
    /// `on_start()`
    Start,
    /// `on_update(dt)`
    Update,
    /// `on_fixed_update(dt)`
    FixedUpdate,
    /// `on_collision(other)`
    Collision,
    /// `on_collision_end(other)`
    CollisionEnd,
    /// `on_destroy()`
    Destroy,
    /// `on_contact(other, point, normal, impulse)`
    Contact,
    /// `on_joint_break(other)`
    JointBreak,
    /// `on_animation_event(name)`
    AnimationEvent,
    /// `on_late_update(dt)`, after the animators posed their models
    LateUpdate,
    /// `on_destination_reached()`, when a nav agent arrives
    DestinationReached,
    /// `on_path_end()`, when a path follower's `Once` route ends
    PathEnd,
    /// `on_ui_click(e)`
    UiClick,
    /// `on_ui_hover(e, entered)`
    UiHover,
    /// `on_ui_value_changed(e, value)`
    UiValueChanged,
    /// `on_ui_text_changed(e, text)`
    UiTextChanged,
    /// `on_ui_submit(e, text)`
    UiSubmit,
    /// `on_ui_focus(e, focused)`
    UiFocus,
    /// `on_ui_cancel(e)`
    UiCancel,
    /// `on_ui_selection_changed(e, index, text)`
    UiSelectionChanged,
    /// `on_sequence_event(name)`, when a sequence's event key passes
    SequenceEvent,
    /// `on_sequence_finished(sequence)`, when a sequence reaches its end
    SequenceFinished,
    /// `on_montage_ended(clip, slot, interrupted)`, when an animation montage ends
    MontageEnded,
    /// `on_peer_joined(id)`, when a player joins the online game
    PeerJoined,
    /// `on_peer_left(id)`, when a player leaves the online game
    PeerLeft,
    /// `on_connected()`, when joining an online game succeeded
    NetConnected,
    /// `on_disconnected(reason)`, when a client's online game ended
    NetDisconnected,
    /// `on_data_changed(path)`, when a data asset the game loaded changed
    DataChanged,
}

impl Hook {
    /// The Spark function the hook calls (`on_update`).
    pub fn function_name(self) -> &'static str {
        match self {
            Hook::Start => "on_start",
            Hook::Update => "on_update",
            Hook::FixedUpdate => "on_fixed_update",
            Hook::Collision => "on_collision",
            Hook::CollisionEnd => "on_collision_end",
            Hook::Destroy => "on_destroy",
            Hook::Contact => "on_contact",
            Hook::JointBreak => "on_joint_break",
            Hook::AnimationEvent => "on_animation_event",
            Hook::LateUpdate => "on_late_update",
            Hook::DestinationReached => "on_destination_reached",
            Hook::PathEnd => crate::paths::PATH_END_HOOK,
            Hook::UiClick => "on_ui_click",
            Hook::UiHover => "on_ui_hover",
            Hook::UiValueChanged => "on_ui_value_changed",
            Hook::UiTextChanged => "on_ui_text_changed",
            Hook::UiSubmit => "on_ui_submit",
            Hook::UiFocus => "on_ui_focus",
            Hook::UiCancel => "on_ui_cancel",
            Hook::UiSelectionChanged => "on_ui_selection_changed",
            Hook::SequenceEvent => "on_sequence_event",
            Hook::SequenceFinished => "on_sequence_finished",
            Hook::MontageEnded => "on_montage_ended",
            Hook::PeerJoined => crate::net::PEER_JOINED_HOOK,
            Hook::PeerLeft => crate::net::PEER_LEFT_HOOK,
            Hook::NetConnected => crate::net::CONNECTED_HOOK,
            Hook::NetDisconnected => crate::net::DISCONNECTED_HOOK,
            Hook::DataChanged => crate::bindings_data::DATA_CHANGED_HOOK,
        }
    }
}

/// The function a message handler call is profiled as.
const MESSAGE_FUNCTION: &str = "on_message";

/// Accumulated cost of one script's hooks, for profiling by measurement
/// (see [`ScriptRuntime::stats`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScriptStats {
    /// Hook invocations.
    pub calls: u64,
    /// Spark instructions executed (excluding host function bodies).
    pub instructions: u64,
    /// Wall-clock time spent in the hooks, host calls included.
    pub time: Duration,
}

/// An `on_start` that stopped with a runtime error. Everything it would have
/// set after that point keeps its initial value, so a later error of the
/// same entity ("the entity is not set", in `on_update`) is usually a
/// consequence: its report names this one, and the variables it never set,
/// instead of leaving the user to guess.
#[derive(Debug, Clone)]
struct Aborted {
    /// The hook (`on_start`).
    hook: String,
    /// Script it belongs to.
    path: String,
    /// Line of the hook where it stopped (the faulting line, or the call
    /// into the function that faulted).
    line: u32,
    /// Notes already worked out, by the later error's `(path, line)`.
    notes: HashMap<(String, u32), Option<String>>,
}

/// Hooks that run once: when one stops early, what it would have set stays
/// unset for the rest of the game.
const ONE_SHOT_HOOKS: &[&str] = &["on_start"];

struct CompiledScript {
    module: Option<Rc<Module>>,
    source: String,
    diagnostics: Vec<ScriptDiagnostic>,
    /// `(path, source hash)` of every imported module as last compiled (or
    /// as last attempted, after a failed reload), for change detection.
    deps: Vec<(String, u64)>,
}

impl CompiledScript {
    fn new(module: Option<Rc<Module>>, source: String, diagnostics: Vec<ScriptDiagnostic>) -> Self {
        let deps = module
            .as_ref()
            .map(|m| {
                m.dependencies()
                    .iter()
                    .map(|d| (d.path.clone(), d.hash))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            module,
            source,
            diagnostics,
            deps,
        }
    }
}

/// Resolves `import` paths against the project's assets (validated
/// paths, `.spk` only), then Ember's Spark library (`ember/...`, see
/// [`crate::library`]). `overrides` supplies unsaved source text (hot
/// reload from the editor). Public so that hosts compiling scripts against
/// another registry (the editor's plugins) resolve imports the same way.
pub struct AssetResolver<'a> {
    assets: &'a dyn AssetSource,
    overrides: &'a HashMap<String, String>,
}

impl<'a> AssetResolver<'a> {
    /// A resolver reading `assets`, with `overrides` (path → text) taking
    /// precedence.
    pub fn new(assets: &'a dyn AssetSource, overrides: &'a HashMap<String, String>) -> Self {
        Self { assets, overrides }
    }
}

impl std::fmt::Debug for AssetResolver<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssetResolver")
            .field("overrides", &self.overrides.len())
            .finish_non_exhaustive()
    }
}

impl ImportResolver for AssetResolver<'_> {
    fn resolve(&mut self, _from: &str, path: &str) -> Result<ResolvedImport, String> {
        let path = normalize_path(path).map_err(|e| e.to_string())?;
        if !path.ends_with(".spk") {
            return Err("imported scripts must have the `.spk` extension".to_string());
        }
        if let Some(source) = self.overrides.get(&path) {
            return Ok(ResolvedImport {
                path,
                source: source.clone(),
            });
        }
        let source = match self.assets.read_string(&path) {
            Ok(source) => source,
            // `ember/...`: Ember's Spark library, unless the project has
            // its own file there.
            Err(e) => crate::library::source(&path)
                .map(str::to_string)
                .ok_or_else(|| e.to_string())?,
        };
        Ok(ResolvedImport { path, source })
    }
}

/// Resolves only the modules of Ember's Spark library (`ember/...`): the
/// imports a script compiled without a project can have.
#[derive(Debug)]
struct LibraryResolver;

impl ImportResolver for LibraryResolver {
    fn resolve(&mut self, _from: &str, path: &str) -> Result<ResolvedImport, String> {
        let path = normalize_path(path).map_err(|e| e.to_string())?;
        match crate::library::source(&path) {
            Some(source) => Ok(ResolvedImport {
                source: source.to_string(),
                path,
            }),
            None => Err(format!(
                "`{path}` is not a module of the Ember library (`ember/...`); scripts compiled without a project cannot import project files"
            )),
        }
    }
}

/// The hash of an asset's current text (or of the library module the path
/// names; 0 if neither exists), compared with [`spark::Dependency::hash`].
fn asset_hash(assets: &dyn AssetSource, path: &str) -> u64 {
    match assets.read_string(path) {
        Ok(text) => spark::source_hash(&text),
        Err(_) => crate::library::source(path).map_or(0, spark::source_hash),
    }
}

/// Seconds between two reports of the same kind of runtime error (same
/// location, other values) from one entity.
pub const REPEAT_REPORT_INTERVAL: f64 = 2.0;

/// Kinds of runtime error remembered per entity for flood control (an
/// entity failing in several hooks alternates between them).
pub const MAX_ERROR_RUNS: usize = 8;

/// One kind of runtime error an entity reported, for flood control.
#[derive(Debug)]
struct ErrorRun {
    /// The full message last logged.
    message: String,
    /// Script, line and [`crate::log::message_kind`] of the message.
    kind: String,
    /// Errors of this kind not logged since the last report.
    skipped: u64,
    /// `unscaled_elapsed` of the last report.
    reported_at: f64,
    /// `unscaled_elapsed` of the last error of this kind (reported or not):
    /// the run seen longest ago is forgotten first.
    seen_at: f64,
}

/// Every runtime error the running game's scripts raised, counted before
/// the log's flood control, so a host can show that errors keep happening
/// (the editor's error banner) even when the console reports them once.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScriptErrorSummary {
    /// Runtime errors raised so far (every occurrence).
    pub count: u64,
    /// The most recent one.
    pub latest: Option<ScriptErrorInfo>,
}

/// One runtime error of a script (see [`ScriptErrorSummary`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptErrorInfo {
    /// The entity whose script raised it.
    pub entity: EntityId,
    /// File of the faulting line (the script, or an imported module).
    pub path: String,
    /// 1-based line (0 if unknown).
    pub line: u32,
    /// 1-based column (0 if unknown).
    pub col: u32,
    /// What went wrong (the error's message, without location or trace).
    pub message: String,
    /// The hook (or other entry point: a signal handler, a coroutine) that
    /// was cut short, e.g. `on_update`.
    pub hook: String,
    /// Frame number when it happened.
    pub frame: u64,
}

/// What a runtime error that stopped `hook` means for the rest of the hook:
/// the note every error report carries, so a HUD that vanishes is traced to
/// the hook that stopped drawing it.
pub fn cut_short_note(hook: &str) -> String {
    match hook {
        "on_start" => format!(
            "the rest of `{hook}` did not run, so what it sets after this point stays unset"
        ),
        "on_update" | "on_fixed_update" | "on_late_update" => format!(
            "the rest of `{hook}` was skipped (every frame this error happens; the hook runs again next frame)"
        ),
        _ => format!("the rest of `{hook}` did not run"),
    }
}

/// Compiler, VM and module cache for one running game.
pub struct ScriptRuntime {
    registry: HostRegistry<GameState>,
    hooks: StandardHooks,
    on_contact: HookId,
    on_joint_break: HookId,
    on_animation_event: HookId,
    on_late_update: HookId,
    on_destination_reached: HookId,
    on_path_end: HookId,
    /// UI hooks in [`Hook::UiClick`]..=[`Hook::UiSelectionChanged`] order.
    ui_hooks: [HookId; 8],
    /// `on_sequence_event`, `on_sequence_finished`.
    sequence_hooks: [HookId; 2],
    on_montage_ended: HookId,
    /// `on_peer_joined`, `on_peer_left`, `on_connected`, `on_disconnected`.
    net_hooks: [HookId; 4],
    on_data_changed: HookId,
    vm: Vm,
    modules: HashMap<String, CompiledScript>,
    /// Per entity, the kinds of runtime error it reported (at most
    /// [`MAX_ERROR_RUNS`]).
    last_errors: HashMap<EntityId, Vec<ErrorRun>>,
    /// Per entity, its `on_start` that stopped with an error: later errors
    /// of the entity name it as the likely cause (see [`Aborted`]).
    aborted: HashMap<EntityId, Aborted>,
    /// Every runtime error so far (see [`ScriptRuntime::errors`]).
    errors: ScriptErrorSummary,
    stats: BTreeMap<String, ScriptStats>,
    /// The hook paused in the debugger, if any (see [`debug`]).
    paused: Option<debug::PausedCall>,
    /// Where the signal whose connected function is running was emitted,
    /// or the message being handled sent (set by the simulation around
    /// those calls, kept while one pauses).
    pub(crate) call_origin: Option<Rc<DebugOrigin>>,
    /// Hooks dispatched with `call_debuggable` may pause (off while the
    /// simulation runs nested work).
    allow_pause: bool,
    /// Conditions, hit counts and logpoints of breakpoints.
    rules: debug::Rules,
    /// Profiler span names (`path::function`) by path and function, so a
    /// profiled call formats and interns its name once.
    span_names: HashMap<String, HashMap<String, &'static str>>,
}

impl std::fmt::Debug for ScriptRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptRuntime")
            .field("modules", &self.modules.len())
            .finish_non_exhaustive()
    }
}

/// Converts compiler diagnostics of `source` (at `path`) into
/// [`ScriptDiagnostic`]s. Hosts use it for checks of their own that know
/// more than the compiler (the editor warns about `world.find` names no
/// scene has) so their findings look and behave like the compiler's.
pub fn script_diagnostics(
    path: &str,
    source: &str,
    diags: &[spark::Diagnostic],
) -> Vec<ScriptDiagnostic> {
    diags
        .iter()
        .map(|d| ScriptDiagnostic {
            path: path.to_string(),
            line: d.span.line,
            col: d.span.col,
            end_col: end_column(source, d.span),
            severity: match d.severity {
                spark::Severity::Error => ScriptSeverity::Error,
                spark::Severity::Warning => ScriptSeverity::Warning,
            },
            message: d.message.clone(),
            help: d
                .notes
                .iter()
                .map(|n| n.strip_prefix("help: ").unwrap_or(n).to_string())
                .collect(),
            suggestion: d.suggestion.clone(),
            replaces: d.suggestion.as_ref().and_then(|_| {
                source
                    .get(d.span.start as usize..d.span.end as usize)
                    .map(str::to_string)
            }),
            rendered: d.render(source, path),
            unnecessary: d.unnecessary,
            removal: d.removal.and_then(|r| whole_lines(source, r)),
        })
        .collect()
}

/// The 1-based column one past the end of `span` on its first line
/// (columns count characters, like `Span::col`). A span that does not fit
/// the source (it never should) collapses to its start column.
fn end_column(source: &str, span: spark::Span) -> u32 {
    let (start, end) = (span.start as usize, span.end as usize);
    let Some(text) = source.get(start..end.max(start)) else {
        return span.col;
    };
    let first_line = text.split('\n').next().unwrap_or_default();
    let width = u32::try_from(first_line.chars().count()).unwrap_or(u32::MAX);
    span.col.saturating_add(width)
}

/// Script variables read on `line` that the aborted hook `a` assigns at or
/// after the line where it stopped, with the line of that assignment.
fn never_assigned(
    index: &spark::SymbolIndex,
    source: &str,
    a: &Aborted,
    line: u32,
) -> Vec<(String, u32)> {
    use spark::symbols::SymbolKind;
    let declared_line = |kind: SymbolKind, name: &str| {
        index
            .symbols
            .values()
            .find(|s| s.key.kind == kind && s.key.file == a.path && s.key.name == name)
            .and_then(|s| s.span)
            .map(|s| s.line)
    };
    let Some(start) = declared_line(SymbolKind::Function, &a.hook) else {
        return Vec::new();
    };
    // The hook's body ends where the next declaration starts.
    let end = index
        .symbols
        .values()
        .filter(|s| {
            s.key.file == a.path
                && matches!(
                    s.key.kind,
                    SymbolKind::Function
                        | SymbolKind::Method
                        | SymbolKind::Struct
                        | SymbolKind::Enum
                        | SymbolKind::Interface
                        | SymbolKind::Global
                        | SymbolKind::Constant
                )
        })
        .filter_map(|s| s.span.map(|sp| sp.line))
        .filter(|&l| l > start)
        .min()
        .unwrap_or(u32::MAX);
    let assigns = |o: &spark::symbols::Occurrence| {
        let rest = source.get(o.span.end as usize..).unwrap_or("").trim_start();
        let op = rest.split_whitespace().next().unwrap_or("");
        matches!(op, "=" | "+=" | "-=" | "*=" | "/=")
            || (rest.starts_with('=') && !rest.starts_with("=="))
    };
    let mut out: Vec<(String, u32)> = Vec::new();
    for o in &index.occurrences {
        if o.declaration
            || o.span.line != line
            || o.key.kind != SymbolKind::Global
            || o.key.file != a.path
            || out.iter().any(|(n, _)| *n == o.key.name)
        {
            continue;
        }
        let set_at = index
            .references(&o.key)
            .filter(|r| {
                !r.declaration && r.span.line >= a.line && r.span.line > start && r.span.line < end
            })
            .find(|r| assigns(r))
            .map(|r| r.span.line);
        if let Some(l) = set_at {
            out.push((o.key.name.clone(), l));
        }
    }
    out
}

/// Writes compile diagnostics to the console: errors as errors, warnings
/// as warnings, each with its source excerpt and "did you mean" help.
fn log_diagnostics(log: &mut crate::EngineLog, path: &str, diags: &[ScriptDiagnostic]) {
    for d in diags {
        if d.is_error() {
            log.error(path, d.rendered.clone());
        } else {
            log.warn(path, d.rendered.clone());
        }
    }
}

impl ScriptRuntime {
    /// Creates the runtime with the engine API registered. `budget` is the
    /// instruction budget per hook invocation.
    pub fn new(budget: u64) -> Result<Self, String> {
        let (registry, hooks) = build_registry()?;
        let hook = |name: &str| {
            registry
                .hook_id(name)
                .ok_or_else(|| format!("the `{name}` hook is not registered"))
        };
        let on_contact = hook("on_contact")?;
        let on_joint_break = hook("on_joint_break")?;
        let on_animation_event = registry
            .hook_id(crate::bindings_animation::ANIMATION_EVENT_HOOK)
            .ok_or_else(|| "the on_animation_event hook is not registered".to_string())?;
        let on_late_update = registry
            .hook_id(crate::bindings_animation::LATE_UPDATE_HOOK)
            .ok_or_else(|| "the on_late_update hook is not registered".to_string())?;
        let on_destination_reached = hook(crate::bindings_nav::DESTINATION_REACHED_HOOK)?;
        let on_montage_ended = hook(crate::montage::MONTAGE_ENDED_HOOK)?;
        let on_data_changed = hook(crate::bindings_data::DATA_CHANGED_HOOK)?;
        let on_path_end = hook(crate::paths::PATH_END_HOOK)?;
        let net_hooks = [
            hook(crate::net::PEER_JOINED_HOOK)?,
            hook(crate::net::PEER_LEFT_HOOK)?,
            hook(crate::net::CONNECTED_HOOK)?,
            hook(crate::net::DISCONNECTED_HOOK)?,
        ];
        let sequence_hooks = [
            hook(crate::sequencer::SEQUENCE_EVENT_HOOK)?,
            hook(crate::sequencer::SEQUENCE_FINISHED_HOOK)?,
        ];
        use crate::bindings_ui as ui;
        let ui_hooks = [
            hook(ui::CLICK_HOOK)?,
            hook(ui::HOVER_HOOK)?,
            hook(ui::VALUE_CHANGED_HOOK)?,
            hook(ui::TEXT_CHANGED_HOOK)?,
            hook(ui::SUBMIT_HOOK)?,
            hook(ui::FOCUS_HOOK)?,
            hook(ui::CANCEL_HOOK)?,
            hook(ui::SELECTION_CHANGED_HOOK)?,
        ];
        let vm = Vm::with_config(VmConfig {
            instruction_budget: Some(budget),
            ..VmConfig::default()
        });
        Ok(Self {
            registry,
            hooks,
            on_contact,
            on_joint_break,
            on_animation_event,
            on_late_update,
            on_destination_reached,
            on_path_end,
            ui_hooks,
            sequence_hooks,
            on_montage_ended,
            net_hooks,
            on_data_changed,
            vm,
            modules: HashMap::new(),
            last_errors: HashMap::new(),
            aborted: HashMap::new(),
            errors: ScriptErrorSummary::default(),
            stats: BTreeMap::new(),
            paused: None,
            call_origin: None,
            allow_pause: true,
            rules: debug::Rules::default(),
            span_names: HashMap::new(),
        })
    }

    /// The registry (used by tooling to list the API).
    pub fn registry(&self) -> &HostRegistry<GameState> {
        &self.registry
    }

    /// Every runtime error the scripts raised so far, counted before flood
    /// control (the log reports a repeating error once).
    pub fn errors(&self) -> &ScriptErrorSummary {
        &self.errors
    }

    /// Compiles source text without caching. The script can import only
    /// the Ember library (`ember/...`); for project files use
    /// [`ScriptRuntime::compile_in`].
    pub fn compile(&self, path: &str, source: &str) -> Result<Rc<Module>, Vec<ScriptDiagnostic>> {
        spark::compile_with_imports(source, path, &self.registry, &mut LibraryResolver)
            .map(Rc::new)
            .map_err(|d| script_diagnostics(path, source, &d))
    }

    /// Compiles source text without caching, resolving `import`s against
    /// `assets`.
    pub fn compile_in(
        &self,
        assets: &dyn AssetSource,
        path: &str,
        source: &str,
    ) -> Result<Rc<Module>, Vec<ScriptDiagnostic>> {
        self.compile_with(assets, &HashMap::new(), path, source)
    }

    /// Compiles source text without caching, like
    /// [`ScriptRuntime::compile_in`], and returns every diagnostic: the
    /// errors and warnings of a failed compile, or the warnings of a
    /// successful one (with its module). Editors show these live.
    pub fn lint_in(
        &self,
        assets: &dyn AssetSource,
        path: &str,
        source: &str,
    ) -> (Option<Rc<Module>>, Vec<ScriptDiagnostic>) {
        self.lint_with(assets, &HashMap::new(), path, source)
    }

    /// [`ScriptRuntime::lint_in`] with `overrides` (script path → text)
    /// replacing files on disk when imports are resolved, so an editor
    /// checks a script against the unsaved text of the modules it imports.
    pub fn lint_with(
        &self,
        assets: &dyn AssetSource,
        overrides: &HashMap<String, String>,
        path: &str,
        source: &str,
    ) -> (Option<Rc<Module>>, Vec<ScriptDiagnostic>) {
        match self.compile_with(assets, overrides, path, source) {
            Ok(m) => {
                let warnings = script_diagnostics(path, source, m.warnings());
                (Some(m), warnings)
            }
            Err(d) => (None, d),
        }
    }

    /// [`ScriptRuntime::compile_in`] with `overrides` (script path → text)
    /// replacing files on disk when imports are resolved (checking edits
    /// to several files before they are saved).
    pub fn compile_with(
        &self,
        assets: &dyn AssetSource,
        overrides: &HashMap<String, String>,
        path: &str,
        source: &str,
    ) -> Result<Rc<Module>, Vec<ScriptDiagnostic>> {
        let mut resolver = AssetResolver { assets, overrides };
        spark::compile_with_imports(source, path, &self.registry, &mut resolver)
            .map(Rc::new)
            .map_err(|d| script_diagnostics(path, source, &d))
    }

    /// Compiles a script with its `test` blocks (see [`crate::testing`]),
    /// resolving `import`s against `assets`.
    pub fn compile_tests(
        &self,
        assets: &dyn AssetSource,
        path: &str,
        source: &str,
    ) -> Result<Rc<Module>, Vec<ScriptDiagnostic>> {
        self.compile_tests_with(assets, &HashMap::new(), path, source)
    }

    /// [`ScriptRuntime::compile_tests`] with `overrides` (script path →
    /// text) replacing files on disk when imports are resolved.
    pub fn compile_tests_with(
        &self,
        assets: &dyn AssetSource,
        overrides: &HashMap<String, String>,
        path: &str,
        source: &str,
    ) -> Result<Rc<Module>, Vec<ScriptDiagnostic>> {
        let mut resolver = AssetResolver { assets, overrides };
        let options = spark::CompileOptions { tests: true };
        spark::compile_with_options(source, path, &self.registry, &mut resolver, &options)
            .map(Rc::new)
            .map_err(|d| script_diagnostics(path, source, &d))
    }

    /// [`ScriptRuntime::lint_with`] that also checks the script's `test`
    /// blocks (games compile without them), so an editor shows their
    /// errors while they are written.
    pub fn lint_tests_with(
        &self,
        assets: &dyn AssetSource,
        overrides: &HashMap<String, String>,
        path: &str,
        source: &str,
    ) -> (Option<Rc<Module>>, Vec<ScriptDiagnostic>) {
        match self.compile_tests_with(assets, overrides, path, source) {
            Ok(m) => {
                let warnings = script_diagnostics(path, source, m.warnings());
                (Some(m), warnings)
            }
            Err(d) => (None, d),
        }
    }

    /// The members available after the `.` that ends right before byte
    /// `offset` of `source` (editor completion), resolved by the type
    /// checker against the engine API; `imports` resolve against `assets`.
    /// `None` when the receiver's type is unknown.
    pub fn members_at(
        &self,
        assets: &dyn AssetSource,
        path: &str,
        source: &str,
        offset: usize,
    ) -> Option<spark::MemberList> {
        self.members_at_with(assets, &HashMap::new(), path, source, offset)
    }

    /// [`ScriptRuntime::members_at`] with `overrides` (script path → text)
    /// replacing files on disk when imports are resolved, so completion sees
    /// the editor's unsaved buffers of imported modules.
    pub fn members_at_with(
        &self,
        assets: &dyn AssetSource,
        overrides: &HashMap<String, String>,
        path: &str,
        source: &str,
        offset: usize,
    ) -> Option<spark::MemberList> {
        let mut resolver = AssetResolver { assets, overrides };
        spark::members_at(source, path, &self.registry, &mut resolver, offset)
    }

    /// The symbol index of `source` (go to definition, references,
    /// rename, hover; see [`spark::symbols`]), with `overrides` (script
    /// path → text) replacing files on disk when imports are resolved.
    pub fn symbols_with(
        &self,
        assets: &dyn AssetSource,
        overrides: &HashMap<String, String>,
        path: &str,
        source: &str,
    ) -> spark::SymbolIndex {
        let mut resolver = AssetResolver { assets, overrides };
        spark::index_symbols(source, path, &self.registry, &mut resolver)
    }

    /// Compiles every `.spk` file in `assets` and returns all diagnostics.
    pub fn check_all(&self, assets: &dyn AssetSource) -> Vec<ScriptDiagnostic> {
        let mut out = Vec::new();
        for path in assets.list() {
            // Editor plugins compile against the editor's API, not the game's.
            if !path.ends_with(".spk") || crate::export::is_editor_only(&path) {
                continue;
            }
            match assets.read_string(&path) {
                Ok(src) => {
                    if let Err(d) = self.compile_in(assets, &path, &src) {
                        out.extend(d);
                    }
                }
                Err(e) => out.push(ScriptDiagnostic {
                    path: path.clone(),
                    line: 0,
                    col: 0,
                    end_col: 0,
                    severity: ScriptSeverity::Error,
                    message: e.to_string(),
                    help: Vec::new(),
                    suggestion: None,
                    replaces: None,
                    rendered: e.to_string(),
                    unnecessary: false,
                    removal: None,
                }),
            }
        }
        out
    }

    /// Returns the cached module for `path`, compiling it on first use.
    /// Compile errors are logged once and `None` is returned.
    pub(crate) fn module(&mut self, state: &mut GameState, path: &str) -> Option<Rc<Module>> {
        if !self.modules.contains_key(path) {
            let source = match state.assets.read_string(path) {
                Ok(s) => s,
                Err(e) => {
                    state.log.error(path, format!("cannot load script: {e}"));
                    self.modules.insert(
                        path.to_string(),
                        CompiledScript::new(None, String::new(), Vec::new()),
                    );
                    return None;
                }
            };
            let assets = std::sync::Arc::clone(&state.assets);
            let compiled = match self.lint_in(assets.as_ref(), path, &source) {
                (Some(m), warnings) => {
                    log_diagnostics(&mut state.log, path, &warnings);
                    state.preload_prefabs(m.string_constants().iter().map(|s| &**s));
                    CompiledScript::new(Some(m), source, warnings)
                }
                (None, diags) => {
                    log_diagnostics(&mut state.log, path, &diags);
                    CompiledScript::new(None, source, diags)
                }
            };
            self.modules.insert(path.to_string(), compiled);
        }
        self.modules.get(path).and_then(|c| c.module.clone())
    }

    /// Diagnostics of the last compilation of `path`: its errors when it
    /// failed to compile, or its warnings (misspelt hooks, unused results...)
    /// when it compiled.
    pub fn diagnostics(&self, path: &str) -> &[ScriptDiagnostic] {
        self.modules
            .get(path)
            .map(|c| c.diagnostics.as_slice())
            .unwrap_or(&[])
    }

    fn hook_id(&self, hook: Hook) -> HookId {
        match hook {
            Hook::Start => self.hooks.on_start,
            Hook::Update => self.hooks.on_update,
            Hook::FixedUpdate => self.hooks.on_fixed_update,
            Hook::Collision => self.hooks.on_collision,
            Hook::CollisionEnd => self.hooks.on_collision_end,
            Hook::Destroy => self.hooks.on_destroy,
            Hook::Contact => self.on_contact,
            Hook::JointBreak => self.on_joint_break,
            Hook::AnimationEvent => self.on_animation_event,
            Hook::LateUpdate => self.on_late_update,
            Hook::DestinationReached => self.on_destination_reached,
            Hook::PathEnd => self.on_path_end,
            Hook::UiClick => self.ui_hooks[0],
            Hook::UiHover => self.ui_hooks[1],
            Hook::UiValueChanged => self.ui_hooks[2],
            Hook::UiTextChanged => self.ui_hooks[3],
            Hook::UiSubmit => self.ui_hooks[4],
            Hook::UiFocus => self.ui_hooks[5],
            Hook::UiCancel => self.ui_hooks[6],
            Hook::UiSelectionChanged => self.ui_hooks[7],
            Hook::SequenceEvent => self.sequence_hooks[0],
            Hook::SequenceFinished => self.sequence_hooks[1],
            Hook::MontageEnded => self.on_montage_ended,
            Hook::PeerJoined => self.net_hooks[0],
            Hook::PeerLeft => self.net_hooks[1],
            Hook::NetConnected => self.net_hooks[2],
            Hook::NetDisconnected => self.net_hooks[3],
            Hook::DataChanged => self.on_data_changed,
        }
    }

    /// Forwards buffered `print` output to the log and collects the
    /// messages the last call queued.
    fn flush_prints(&mut self, state: &mut GameState, path: &str) {
        for line in self.vm.take_output() {
            state.log.info(path, line);
        }
        self.collect_messages(state);
    }

    pub(crate) fn vm_mut(&mut self) -> &mut Vm {
        &mut self.vm
    }

    /// Delivers one message to every script of an entity that has a
    /// handler for it, in list order. `Delivered` if any handler ran,
    /// otherwise why none did; `None` if the entity runs no (working)
    /// script.
    pub(crate) fn deliver_to(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        msg: &Message,
    ) -> Option<Delivery> {
        let mut outcome = None;
        for serial in slot_serials(state, id) {
            outcome = merge_delivery(outcome, self.deliver_slot(state, id, serial, msg));
        }
        outcome
    }

    /// Delivers one message to one script instance of an entity. `None` if
    /// the slot has no (working) instance.
    pub(crate) fn deliver_slot(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        serial: u64,
        msg: &Message,
    ) -> Option<Delivery> {
        let slot = state.slot_mut(id, serial)?;
        let mut instance = slot.instance.take()?;
        let path = slot.path.clone();
        let scope = self.profile_scope(&path, MESSAGE_FUNCTION, id);
        let started = Instant::now();
        let previous = state.current_entity.replace(id);
        let result = instance.deliver_message(&mut self.vm, msg, state);
        state.current_entity = previous;
        self.profile_end(scope);
        if let Ok(Delivery::Delivered) | Err(_) = &result {
            self.record(&path, started.elapsed());
        }
        self.flush_prints(state, &path);
        if let Some(slot) = state.slot_mut(id, serial) {
            slot.instance = Some(instance);
        }
        match result {
            Ok(d) => Some(d),
            Err(e) => {
                self.report(state, id, &path, &e);
                Some(Delivery::Delivered)
            }
        }
    }

    fn report(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        path: &str,
        err: &spark::RuntimeError,
    ) {
        let mut msg = err.to_string();
        let outer = err.trace.last();
        let hook = outer.map_or("", |f| f.function.as_str());
        self.errors.count += 1;
        self.errors.latest = Some(ScriptErrorInfo {
            entity: id,
            path: err.path.clone(),
            line: err.line(),
            col: err.col(),
            message: err.message.clone(),
            hook: hook.to_string(),
            frame: state.time.frame,
        });
        if !hook.is_empty() {
            msg.push_str("\nnote: ");
            msg.push_str(&cut_short_note(hook));
        }
        if let Some(hook) = outer.filter(|f| ONE_SHOT_HOOKS.contains(&f.function.as_str())) {
            self.aborted.entry(id).or_insert_with(|| Aborted {
                hook: hook.function.clone(),
                path: hook.path.clone(),
                line: hook.line,
                notes: HashMap::new(),
            });
        } else if let Some(note) = self.root_cause_note(state, id, err) {
            msg.push_str("\nnote: ");
            msg.push_str(&note);
        }
        let kind = format!(
            "{}:{}:{}",
            err.path,
            err.span.map_or(0, |s| s.line),
            crate::log::message_kind(&err.message)
        );
        let now = state.time.unscaled_elapsed;
        let runs = self.last_errors.entry(id).or_default();
        if let Some(run) = runs.iter_mut().find(|r| r.kind == kind) {
            // A failing `on_update` must not flood the log every frame:
            // the identical error is reported once, and the same error with
            // other values (`index 178`, `index 179`, ...) at most every
            // `REPEAT_REPORT_INTERVAL` seconds, with the number skipped.
            run.seen_at = now;
            let due = now - run.reported_at >= REPEAT_REPORT_INTERVAL || now < run.reported_at;
            if run.message == msg || !due {
                run.skipped += 1;
                return;
            }
            let skipped = std::mem::take(&mut run.skipped);
            run.message.clone_from(&msg);
            run.reported_at = now;
            let more = if skipped > 0 {
                crate::log::skipped_note(skipped)
            } else {
                String::new()
            };
            let (first, rest) = msg.split_once('\n').unwrap_or((msg.as_str(), ""));
            let sep = if rest.is_empty() { "" } else { "\n" };
            state
                .log
                .error(path, format!("entity {id}: {first}{more}{sep}{rest}"));
            return;
        }
        if runs.len() >= MAX_ERROR_RUNS {
            // Forget the kind seen longest ago (the first of equals, so the
            // choice is deterministic); what it held back is not lost.
            let oldest = runs
                .iter()
                .enumerate()
                .min_by(|a, b| a.1.seen_at.total_cmp(&b.1.seen_at))
                .map_or(0, |(i, _)| i);
            let gone = runs.remove(oldest);
            if gone.skipped > 0 {
                let first = gone.message.lines().next().unwrap_or_default();
                state.log.error(
                    path,
                    format!(
                        "entity {id}: {first}{}",
                        crate::log::skipped_note(gone.skipped)
                    ),
                );
            }
        }
        runs.push(ErrorRun {
            message: msg.clone(),
            kind,
            skipped: 0,
            reported_at: now,
            seen_at: now,
        });
        state.log.error(path, format!("entity {id}: {msg}"));
    }

    /// Creates the script instances of an entity (initializing globals and
    /// applying the component's field overrides), one per enabled script
    /// of its list, replacing any it had. `on_start` is not called.
    pub fn instantiate(&mut self, state: &mut GameState, id: EntityId, script: &Script) {
        let mut slots = Vec::with_capacity(script.len());
        for slot in script.slots() {
            if slot.disabled || slot.path.is_empty() {
                continue;
            }
            slots.push(self.create_slot(state, id, slot.index, slot.path, slot.fields));
        }
        state.instances.insert(id, slots);
    }

    /// Creates the instance of the script at position `source` of an
    /// entity's list (see [`ScriptRuntime::instantiate`]).
    pub(crate) fn create_slot(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        source: usize,
        path: &str,
        fields: &FieldMap<String, FieldValue>,
    ) -> InstanceSlot {
        let serial = state.new_serial();
        let path = path.to_string();
        let Some(module) = self.module(state, &path) else {
            // Remember the failure so we do not retry every frame.
            return InstanceSlot {
                serial,
                source,
                path,
                instance: None,
                started: true,
                failed: true,
                implements: Vec::new(),
            };
        };
        // Prefabs the entity's fields name (a spawner's `export var prefab`).
        state.preload_prefabs(fields.values().filter_map(|v| match v {
            FieldValue::Str(s) => Some(s.as_str()),
            _ => None,
        }));
        state.signal_waits |= module.waits_for_signals();
        let implements = module.interface().implements.clone();
        let mut instance = spark::Instance::new(module, id.0);
        let previous = state.current_entity.replace(id);
        let init = instance.init_globals(&mut self.vm, state);
        state.current_entity = previous;
        self.flush_prints(state, &path);
        if let Err(e) = init {
            self.report(state, id, &path, &e);
        }
        for (name, value) in fields {
            if let Err(e) = instance.set_export(name, field_value(value)) {
                state
                    .log
                    .warn(&path, format!("entity {id}: field `{name}` ignored: {e}"));
            }
        }
        InstanceSlot {
            serial,
            source,
            path,
            instance: Some(instance),
            started: false,
            failed: false,
            implements,
        }
    }

    /// Invokes a hook on every script instance of an entity, in list order
    /// (no-op for scripts that do not define it).
    pub fn call(&mut self, state: &mut GameState, id: EntityId, hook: Hook, args: &[Value]) {
        let hook_id = self.hook_id(hook);
        for serial in slot_serials(state, id) {
            self.call_slot(state, id, serial, hook, hook_id, args);
        }
    }

    /// Invokes a hook on one script instance of an entity.
    pub(crate) fn call_slot(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        serial: u64,
        hook: Hook,
        hook_id: HookId,
        args: &[Value],
    ) {
        let Some(slot) = state.slot_mut(id, serial) else {
            return;
        };
        if !slot
            .instance
            .as_ref()
            .is_some_and(|i| i.has_hook_id(hook_id))
        {
            return;
        }
        let Some(mut instance) = slot.instance.take() else {
            return;
        };
        let path = slot.path.clone();
        let scope = self.profile_scope(&path, hook.function_name(), id);
        let started = Instant::now();
        let previous = state.current_entity.replace(id);
        let result = instance.call_hook_id(&mut self.vm, hook_id, args, state);
        state.current_entity = previous;
        self.profile_end(scope);
        self.record(&path, started.elapsed());
        self.flush_prints(state, &path);
        if let Err(e) = result {
            self.report(state, id, &path, &e);
        }
        if let Some(slot) = state.slot_mut(id, serial) {
            slot.instance = Some(instance);
        }
    }

    /// Calls `function` of the first script instance of `id` that defines
    /// it (see [`crate::Simulation::call_script_function`]).
    pub(crate) fn call_function(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        function: &str,
        args: &[Value],
    ) -> Result<Value, String> {
        let serial = state
            .instances
            .get(&id)
            .and_then(|slots| {
                slots.iter().find(|s| {
                    s.instance
                        .as_ref()
                        .is_some_and(|i| i.module().has_function(function))
                })
            })
            .map(|s| s.serial)
            .ok_or_else(|| format!("no script of entity {id} defines `{function}`"))?;
        let Some(slot) = state.slot_mut(id, serial) else {
            return Err(format!("entity {id} has no running script"));
        };
        let Some(mut instance) = slot.instance.take() else {
            return Err(format!("entity {id}'s script is executing"));
        };
        let path = slot.path.clone();
        let started = Instant::now();
        let previous = state.current_entity.replace(id);
        let result = instance.call(&mut self.vm, function, args, state);
        state.current_entity = previous;
        self.record(&path, started.elapsed());
        self.flush_prints(state, &path);
        if let Some(slot) = state.slot_mut(id, serial) {
            slot.instance = Some(instance);
        }
        result.map_err(|e| {
            self.report(state, id, &path, &e);
            e.to_string()
        })
    }

    /// Does any script running on `id` define `hook`?
    pub fn has_hook(&self, state: &GameState, id: EntityId, hook: Hook) -> bool {
        let hook_id = self.hook_id(hook);
        state.instances.get(&id).is_some_and(|slots| {
            slots
                .iter()
                .filter_map(|s| s.instance.as_ref())
                .any(|i| i.has_hook_id(hook_id))
        })
    }

    /// Invokes a hook on every instance in ascending entity order, skipping
    /// destroyed and inactive entities (activity is checked right before
    /// each call, so an entity deactivated by an earlier script this frame
    /// is skipped too).
    pub fn call_all(&mut self, state: &mut GameState, hook: Hook, args: &[Value]) {
        let ids: Vec<EntityId> = state.instances.keys().copied().collect();
        for id in ids {
            if !state.is_alive(id) || !state.world.is_active(id) {
                continue;
            }
            self.call(state, id, hook, args);
        }
    }

    /// Recompiles `path` from `source` and migrates every running instance of
    /// it, preserving globals whose name and type are unchanged (struct
    /// values whose layout changed are migrated field by field). Every loaded
    /// script that imports `path` (directly or indirectly) is recompiled and
    /// migrated as well. On compile errors the affected scripts keep running
    /// their previous code and the diagnostics are returned.
    pub fn hot_reload(
        &mut self,
        state: &mut GameState,
        path: &str,
        source: &str,
    ) -> Result<usize, Vec<ScriptDiagnostic>> {
        let overrides = HashMap::from([(path.to_string(), source.to_string())]);
        let mut dependents: Vec<String> = self
            .modules
            .iter()
            .filter(|(p, c)| p.as_str() != path && c.deps.iter().any(|(d, _)| d == path))
            .map(|(p, _)| p.clone())
            .collect();
        dependents.sort();
        let mut migrated = 0;
        let mut errors = Vec::new();
        if self.modules.contains_key(path) || dependents.is_empty() {
            match self.reload_script(state, path, source, &overrides) {
                Ok(n) => migrated += n,
                Err(d) => errors.extend(d),
            }
        }
        for dep in dependents {
            let text = self
                .modules
                .get(&dep)
                .map(|c| c.source.clone())
                .unwrap_or_default();
            match self.reload_script(state, &dep, &text, &overrides) {
                Ok(n) => migrated += n,
                Err(d) => errors.extend(d),
            }
        }
        if errors.is_empty() {
            Ok(migrated)
        } else {
            Err(errors)
        }
    }

    /// Recompiles one script and migrates its instances (see
    /// [`ScriptRuntime::hot_reload`]).
    fn reload_script(
        &mut self,
        state: &mut GameState,
        path: &str,
        source: &str,
        overrides: &HashMap<String, String>,
    ) -> Result<usize, Vec<ScriptDiagnostic>> {
        let assets = std::sync::Arc::clone(&state.assets);
        let module = match self.compile_with(assets.as_ref(), overrides, path, source) {
            Ok(m) => m,
            Err(diags) => {
                log_diagnostics(&mut state.log, path, &diags);
                // Remember the failing text (and the current state of the
                // imports it had) so change polling does not retry (and
                // re-log) it until something changes again. The previous
                // module keeps running.
                let deps_now = |old: &[(String, u64)]| -> Vec<(String, u64)> {
                    old.iter()
                        .map(|(p, _)| {
                            let hash = overrides.get(p).map_or_else(
                                || asset_hash(assets.as_ref(), p),
                                |s| spark::source_hash(s),
                            );
                            (p.clone(), hash)
                        })
                        .collect()
                };
                match self.modules.get_mut(path) {
                    Some(c) => {
                        c.diagnostics = diags.clone();
                        c.source = source.to_string();
                        c.deps = deps_now(&c.deps);
                    }
                    None => {
                        self.modules.insert(
                            path.to_string(),
                            CompiledScript::new(None, source.to_string(), diags.clone()),
                        );
                    }
                }
                return Err(diags);
            }
        };
        let warnings = script_diagnostics(path, source, module.warnings());
        log_diagnostics(&mut state.log, path, &warnings);
        state.preload_prefabs(module.string_constants().iter().map(|s| &**s));
        self.modules.insert(
            path.to_string(),
            CompiledScript::new(Some(module.clone()), source.to_string(), warnings),
        );
        let targets: Vec<(EntityId, u64)> = state
            .instances
            .iter()
            .flat_map(|(id, slots)| {
                slots
                    .iter()
                    .filter(|s| s.path == path)
                    .map(move |s| (*id, s.serial))
            })
            .collect();
        let mut migrated = 0;
        for (id, serial) in targets {
            let Some(slot) = state.slot_mut(id, serial) else {
                continue;
            };
            let (failed, source) = (slot.failed, slot.source);
            let old = slot.instance.take();
            let Some(old) = old else {
                if !failed {
                    // Paused in the debugger: it keeps its code until the
                    // paused call ends.
                    continue;
                }
                // The previous version never ran (load or compile error):
                // start it fresh with the entity's field overrides; `on_start`
                // runs in the next lifecycle pass.
                self.last_errors.remove(&id);
                let fields = state
                    .world
                    .get::<Script>(id)
                    .and_then(|s| s.slot(source).map(|x| x.fields.clone()))
                    .unwrap_or_default();
                let fresh = self.create_slot(state, id, source, path, &fields);
                if let Some(slot) = state.slot_mut(id, serial) {
                    *slot = fresh;
                }
                migrated += 1;
                continue;
            };
            state.signal_waits |= module.waits_for_signals();
            crate::signals::forget_function_values(state, id, path);
            let new_instance = match old.migrate(module.clone(), &mut self.vm, state) {
                Ok((inst, report)) => {
                    for reset in report.reset.iter().chain(&report.removed) {
                        state
                            .log
                            .info(path, format!("entity {id}: hot reload reset `{reset}`"));
                    }
                    // One line per migrated variable, with its changes.
                    for name in &report.migrated {
                        let prefix = format!("`{name}`: ");
                        let line = match report.notes.iter().find(|n| n.starts_with(&prefix)) {
                            Some(note) => format!(
                                "entity {id}: hot reload migrated `{name}` to its new type ({})",
                                &note[prefix.len()..]
                            ),
                            None => {
                                format!("entity {id}: hot reload migrated `{name}` to its new type")
                            }
                        };
                        state.log.info(path, line);
                    }
                    if report.stopped_coroutines > 0 {
                        state.log.warn(
                            path,
                            format!(
                                "entity {id}: hot reload stopped {} coroutine(s): their suspended code was replaced (start them again)",
                                report.stopped_coroutines
                            ),
                        );
                    }
                    inst
                }
                Err(e) => {
                    // Keep the old instance running; the new code is still
                    // compiled in and used for new instances.
                    self.report(state, id, path, &e);
                    old
                }
            };
            self.flush_prints(state, path);
            if let Some(slot) = state.slot_mut(id, serial) {
                slot.implements = new_instance.module().interface().implements.clone();
                slot.instance = Some(new_instance);
            }
            self.last_errors.remove(&id);
            migrated += 1;
        }
        state
            .log
            .info(path, format!("hot reloaded ({migrated} instance(s))"));
        Ok(migrated)
    }

    /// Loaded scripts whose source or whose imported modules changed in
    /// `assets` since they were last compiled, with their current text.
    pub fn changed_scripts(&self, assets: &dyn AssetSource) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for path in self.loaded_paths() {
            let Some(compiled) = self.modules.get(&path) else {
                continue;
            };
            let Ok(text) = assets.read_string(&path) else {
                continue;
            };
            let own = compiled.source != text;
            let deps = compiled
                .deps
                .iter()
                .any(|(p, h)| asset_hash(assets, p) != *h);
            if own || deps {
                out.push((path, text));
            }
        }
        out
    }

    /// Source text of a loaded script (for change detection).
    pub fn cached_source(&self, path: &str) -> Option<&str> {
        self.modules.get(path).map(|c| c.source.as_str())
    }

    /// Paths of all loaded scripts.
    pub fn loaded_paths(&self) -> Vec<String> {
        let mut v: Vec<String> = self.modules.keys().cloned().collect();
        v.sort();
        v
    }

    /// The profiler span name of `function` in `path` (interned once).
    fn span_name(&mut self, path: &str, function: &str) -> &'static str {
        if let Some(name) = self.span_names.get(path).and_then(|m| m.get(function)) {
            return name;
        }
        let name = profiler::intern(&format!("{path}::{function}"));
        self.span_names
            .entry(path.to_string())
            .or_default()
            .insert(function.to_string(), name);
        name
    }

    /// Opens the profiler scope of a script call (`path::function`) for
    /// entity `id` while a capture runs (the profiler can break hooks
    /// down by entity), switching the VM's per-function timing to match
    /// [`profiler::is_deep`]. Free (one atomic load) otherwise.
    pub(crate) fn profile_scope(
        &mut self,
        path: &str,
        function: &str,
        id: EntityId,
    ) -> Option<profiler::Scope> {
        if !profiler::is_enabled() {
            if self.vm.is_call_profiling() {
                self.vm.set_call_profiling(false);
            }
            return None;
        }
        let deep = profiler::is_deep();
        if deep != self.vm.is_call_profiling() {
            self.vm.set_call_profiling(deep);
        }
        if deep {
            // Calls made outside hooks (global initializers) belong to
            // no scope.
            self.vm.take_call_records();
        }
        Some(profiler::entity_scope(self.span_name(path, function), id.0))
    }

    /// Closes a [`Self::profile_scope`], first recording the functions
    /// the call ran (deep profiling) as spans nested under it.
    pub(crate) fn profile_end(&mut self, scope: Option<profiler::Scope>) {
        if scope.is_some() && self.vm.is_call_profiling() {
            for r in self.vm.take_call_records() {
                // Depth 0 is the hook itself: the scope.
                if r.depth == 0 {
                    continue;
                }
                let name = self.span_name(&r.path, &r.function);
                profiler::record_nested_span(name, r.start, r.duration, r.depth - 1);
            }
        }
        drop(scope);
    }

    fn record(&mut self, path: &str, elapsed: Duration) {
        let instructions = self.vm.last_instruction_count();
        if !self.stats.contains_key(path) {
            self.stats.insert(path.to_string(), ScriptStats::default());
        }
        if let Some(entry) = self.stats.get_mut(path) {
            entry.calls += 1;
            entry.instructions += instructions;
            entry.time += elapsed;
        }
    }

    /// Is per-function call timing on in the VM (deep profiling during a
    /// capture; see [`profiler::set_deep`])?
    pub fn is_call_profiling(&self) -> bool {
        self.vm.is_call_profiling()
    }

    /// Accumulated cost per script path since the runtime was created or
    /// [`ScriptRuntime::reset_stats`] was last called.
    pub fn stats(&self) -> &BTreeMap<String, ScriptStats> {
        &self.stats
    }

    /// Clears the accumulated [`ScriptStats`].
    pub fn reset_stats(&mut self) {
        self.stats.clear();
    }

    /// Forgets the error-suppression state of an entity.
    pub fn forget(&mut self, id: EntityId) {
        self.last_errors.remove(&id);
        self.aborted.remove(&id);
    }

    /// The note naming an earlier failed `on_start` of entity `id` as the
    /// cause of `err` (see [`Aborted`]): the script variables used on the
    /// failing line that `on_start` would have assigned after the point
    /// where it stopped, or, when none can be named, the failed hook itself.
    fn root_cause_note(
        &mut self,
        state: &GameState,
        id: EntityId,
        err: &spark::RuntimeError,
    ) -> Option<String> {
        let line = err.span.map_or(0, |s| s.line);
        let key = (err.path.clone(), line);
        if let Some(note) = self.aborted.get(&id)?.notes.get(&key) {
            return note.clone();
        }
        let a = self.aborted.get(&id)?.clone();
        let names = match self.modules.get(&a.path) {
            Some(c) if err.path == a.path && line > 0 => {
                let index =
                    self.symbols_with(state.assets.as_ref(), &HashMap::new(), &a.path, &c.source);
                never_assigned(&index, &c.source, &a, line)
            }
            _ => Vec::new(),
        };
        let at = format!("{}:{}", a.path, a.line);
        let note = if names.is_empty() {
            format!(
                "this entity's `{}` stopped at {at} with an error (reported earlier), so what it sets after that line was never set",
                a.hook
            )
        } else {
            let list = names
                .iter()
                .map(|(n, l)| format!("`{n}` (set on line {l})"))
                .collect::<Vec<_>>()
                .join(", ");
            let verb = if names.len() == 1 { "was" } else { "were" };
            format!(
                "{list} {verb} never set because `{}` stopped at {at} with an error (reported earlier) before reaching that line",
                a.hook
            )
        };
        if let Some(entry) = self.aborted.get_mut(&id) {
            entry.notes.insert(key, Some(note.clone()));
        }
        Some(note)
    }
}

/// Serials of an entity's script slots, in list order.
pub(crate) fn slot_serials(state: &GameState, id: EntityId) -> Vec<u64> {
    state
        .instances
        .get(&id)
        .map(|slots| slots.iter().map(|s| s.serial).collect())
        .unwrap_or_default()
}

/// Combines the delivery outcomes of an entity's scripts: delivered if
/// any handler ran, otherwise a handler of another type over none.
pub(crate) fn merge_delivery(a: Option<Delivery>, b: Option<Delivery>) -> Option<Delivery> {
    match (a, b) {
        (Some(Delivery::Delivered), _) | (_, Some(Delivery::Delivered)) => {
            Some(Delivery::Delivered)
        }
        (Some(Delivery::TypeMismatch), _) | (_, Some(Delivery::TypeMismatch)) => {
            Some(Delivery::TypeMismatch)
        }
        (Some(x), _) => Some(x),
        (None, y) => y,
    }
}
