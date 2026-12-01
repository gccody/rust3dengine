//! Script compilation, caching, instancing and hook dispatch.
//!
//! This module is the only place that talks to the Spark compiler/VM API;
//! the rest of the runtime works in terms of entity ids and hook kinds.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::time::{Duration, Instant};

use ember_core::assets::AssetSource;
use ember_core::{EntityId, Script};
use serde::Serialize;
use spark::{HookId, HostRegistry, StandardHooks, Value, Vm, VmConfig};

type Module = spark::Module<GameState>;

use crate::bindings::{build_registry, field_value};
use crate::state::{GameState, InstanceSlot};

/// A compiler diagnostic in a form suitable for the editor and RPC clients.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScriptDiagnostic {
    /// Script asset path.
    pub path: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column.
    pub col: u32,
    /// Message.
    pub message: String,
    /// Rustc-style rendering with source excerpt.
    pub rendered: String,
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
}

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

struct CompiledScript {
    module: Option<Rc<Module>>,
    source: String,
    diagnostics: Vec<ScriptDiagnostic>,
}

/// Compiler, VM and module cache for one running game.
pub struct ScriptRuntime {
    registry: HostRegistry<GameState>,
    hooks: StandardHooks,
    on_contact: HookId,
    on_joint_break: HookId,
    on_animation_event: HookId,
    vm: Vm,
    modules: HashMap<String, CompiledScript>,
    last_errors: HashMap<EntityId, String>,
    stats: BTreeMap<String, ScriptStats>,
}

impl std::fmt::Debug for ScriptRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptRuntime")
            .field("modules", &self.modules.len())
            .finish_non_exhaustive()
    }
}

fn diagnostics_of(path: &str, source: &str, diags: &[spark::Diagnostic]) -> Vec<ScriptDiagnostic> {
    diags
        .iter()
        .map(|d| ScriptDiagnostic {
            path: path.to_string(),
            line: d.span.line,
            col: d.span.col,
            message: d.message.clone(),
            rendered: d.render(source, path),
        })
        .collect()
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
            vm,
            modules: HashMap::new(),
            last_errors: HashMap::new(),
            stats: BTreeMap::new(),
        })
    }

    /// The registry (used by tooling to list the API).
    pub fn registry(&self) -> &HostRegistry<GameState> {
        &self.registry
    }

    /// Compiles source text without caching.
    pub fn compile(&self, path: &str, source: &str) -> Result<Rc<Module>, Vec<ScriptDiagnostic>> {
        spark::compile(source, path, &self.registry)
            .map(Rc::new)
            .map_err(|d| diagnostics_of(path, source, &d))
    }

    /// Compiles every `.spk` file in `assets` and returns all diagnostics.
    pub fn check_all(&self, assets: &dyn AssetSource) -> Vec<ScriptDiagnostic> {
        let mut out = Vec::new();
        for path in assets.list() {
            if !path.ends_with(".spk") {
                continue;
            }
            match assets.read_string(&path) {
                Ok(src) => {
                    if let Err(d) = self.compile(&path, &src) {
                        out.extend(d);
                    }
                }
                Err(e) => out.push(ScriptDiagnostic {
                    path: path.clone(),
                    line: 0,
                    col: 0,
                    message: e.to_string(),
                    rendered: e.to_string(),
                }),
            }
        }
        out
    }

    /// Returns the cached module for `path`, compiling it on first use.
    /// Compile errors are logged once and `None` is returned.
    fn module(&mut self, state: &mut GameState, path: &str) -> Option<Rc<Module>> {
        if !self.modules.contains_key(path) {
            let source = match state.assets.read_string(path) {
                Ok(s) => s,
                Err(e) => {
                    state.log.error(path, format!("cannot load script: {e}"));
                    self.modules.insert(
                        path.to_string(),
                        CompiledScript {
                            module: None,
                            source: String::new(),
                            diagnostics: Vec::new(),
                        },
                    );
                    return None;
                }
            };
            let compiled = match self.compile(path, &source) {
                Ok(m) => CompiledScript {
                    module: Some(m),
                    source,
                    diagnostics: Vec::new(),
                },
                Err(diags) => {
                    for d in &diags {
                        state.log.error(path, d.rendered.clone());
                    }
                    CompiledScript {
                        module: None,
                        source,
                        diagnostics: diags,
                    }
                }
            };
            self.modules.insert(path.to_string(), compiled);
        }
        self.modules.get(path).and_then(|c| c.module.clone())
    }

    /// Diagnostics of the last compilation of `path`.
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
        }
    }

    fn flush_prints(&mut self, state: &mut GameState, path: &str) {
        for line in self.vm.take_output() {
            state.log.info(path, line);
        }
    }

    fn report(
        &mut self,
        state: &mut GameState,
        id: EntityId,
        path: &str,
        err: &spark::RuntimeError,
    ) {
        let msg = err.to_string();
        // Suppress identical consecutive errors from the same entity so a
        // failing `on_update` does not flood the log every frame.
        if self.last_errors.get(&id) == Some(&msg) {
            return;
        }
        self.last_errors.insert(id, msg.clone());
        state.log.error(path, format!("entity {id}: {msg}"));
    }

    /// Creates the script instance of an entity (initializing globals and
    /// applying the component's field overrides). `on_start` is not called.
    pub fn instantiate(&mut self, state: &mut GameState, id: EntityId, script: &Script) {
        let path = script.path.clone();
        let Some(module) = self.module(state, &path) else {
            // Remember the failure so we do not retry every frame.
            state.instances.insert(
                id,
                InstanceSlot {
                    path,
                    instance: None,
                    started: true,
                },
            );
            return;
        };
        let mut instance = spark::Instance::new(module, id.0);
        let init = instance.init_globals(&mut self.vm, state);
        self.flush_prints(state, &path);
        if let Err(e) = init {
            self.report(state, id, &path, &e);
        }
        for (name, value) in &script.fields {
            if let Err(e) = instance.set_export(name, field_value(value)) {
                state
                    .log
                    .warn(&path, format!("entity {id}: field `{name}` ignored: {e}"));
            }
        }
        state.instances.insert(
            id,
            InstanceSlot {
                path,
                instance: Some(instance),
                started: false,
            },
        );
    }

    /// Invokes a hook on one entity's instance (no-op if it has none or the
    /// script does not define the hook).
    pub fn call(&mut self, state: &mut GameState, id: EntityId, hook: Hook, args: &[Value]) {
        let hook_id = self.hook_id(hook);
        let Some(slot) = state.instances.get_mut(&id) else {
            return;
        };
        let Some(mut instance) = slot.instance.take() else {
            return;
        };
        let path = slot.path.clone();
        if instance.has_hook_id(hook_id) {
            let started = Instant::now();
            let result = instance.call_hook_id(&mut self.vm, hook_id, args, state);
            self.record(&path, started.elapsed());
            self.flush_prints(state, &path);
            if let Err(e) = result {
                self.report(state, id, &path, &e);
            }
        }
        if let Some(slot) = state.instances.get_mut(&id) {
            slot.instance = Some(instance);
        }
    }

    /// Invokes a hook on every instance in ascending entity order.
    pub fn call_all(&mut self, state: &mut GameState, hook: Hook, args: &[Value]) {
        let ids: Vec<EntityId> = state.instances.keys().copied().collect();
        for id in ids {
            if !state.is_alive(id) {
                continue;
            }
            self.call(state, id, hook, args);
        }
    }

    /// Recompiles `path` from `source` and migrates every running instance of
    /// it, preserving globals whose name and type are unchanged. On compile
    /// errors nothing changes and the diagnostics are returned.
    pub fn hot_reload(
        &mut self,
        state: &mut GameState,
        path: &str,
        source: &str,
    ) -> Result<usize, Vec<ScriptDiagnostic>> {
        let module = match self.compile(path, source) {
            Ok(m) => m,
            Err(diags) => {
                for d in &diags {
                    state.log.error(path, d.rendered.clone());
                }
                // Remember the failing text so change polling does not retry
                // (and re-log) it until the file changes again. The previous
                // module keeps running.
                match self.modules.get_mut(path) {
                    Some(c) => {
                        c.diagnostics = diags.clone();
                        c.source = source.to_string();
                    }
                    None => {
                        self.modules.insert(
                            path.to_string(),
                            CompiledScript {
                                module: None,
                                source: source.to_string(),
                                diagnostics: diags.clone(),
                            },
                        );
                    }
                }
                return Err(diags);
            }
        };
        self.modules.insert(
            path.to_string(),
            CompiledScript {
                module: Some(module.clone()),
                source: source.to_string(),
                diagnostics: Vec::new(),
            },
        );
        let ids: Vec<EntityId> = state
            .instances
            .iter()
            .filter(|(_, s)| s.path == path)
            .map(|(id, _)| *id)
            .collect();
        let mut migrated = 0;
        for id in ids {
            let old = state.instances.get_mut(&id).and_then(|s| s.instance.take());
            let Some(old) = old else {
                // The previous version never ran (load or compile error):
                // start it fresh with the entity's field overrides; `on_start`
                // runs in the next lifecycle pass.
                state.instances.remove(&id);
                self.last_errors.remove(&id);
                if let Some(script) = state.world.get::<Script>(id).map(|s| (*s).clone()) {
                    self.instantiate(state, id, &script);
                    migrated += 1;
                }
                continue;
            };
            let new_instance = match old.migrate(module.clone(), &mut self.vm, state) {
                Ok((inst, report)) => {
                    for reset in report.reset.iter().chain(&report.removed) {
                        state
                            .log
                            .info(path, format!("entity {id}: hot reload reset `{reset}`"));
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
            if let Some(slot) = state.instances.get_mut(&id) {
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
    }
}
