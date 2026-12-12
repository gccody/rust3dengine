//! The script debugger, editor side: breakpoints persisted per project,
//! pause-on-error, watch expressions, and the play-mode controls (continue,
//! step over/into/out, pause) shared by the GUI and the `debug.*` RPC
//! methods.
//!
//! Breakpoints belong to the project, not to a play session: they are kept
//! in `<project>/.ember/debug.json` (written atomically) and pushed into
//! every game the editor starts, and into the running one whenever they
//! change. While a script is paused the game's frame is suspended in the
//! middle of that hook (see `ember_runtime::simulation`), so the editor's
//! own loop keeps drawing and answering requests; [`EditorCore::tick`]
//! simply does not advance the game until it is resumed.
//!
//! Saved breakpoints are relative to the script text **on disk**, which is
//! what a running game executes. Unsaved edits in the script editor never
//! move them (the editor keeps its own display positions for the buffer and
//! re-anchors the saved set when the buffer is saved); writes of the file
//! through the editor shift them with their statements. Breakpoints on
//! lines without code snap to the next line that has some, so every
//! breakpoint is one the game can actually stop at.
//!
//! A breakpoint can carry a [`BreakpointRule`] (a condition, a hit count, a
//! log message that makes it a logpoint). Rules are saved next to the
//! breakpoints, keyed by the same lines, and move with them; a rule never
//! outlives its breakpoint.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ember_runtime::core::EntityId;
use ember_runtime::core::assets::{AssetSource, normalize_path};
use ember_runtime::core::fsutil::atomic_write;
use ember_runtime::scripts::{BreakpointRule, DebugPause, DebugScopes, DebugVar, ScriptDiagnostic};
use serde::{Deserialize, Serialize};
use spark::Resume;

use super::{EditorCore, EditorError, EditorResult, invalid};

/// Most scripts with breakpoints.
pub const MAX_BREAKPOINT_FILES: usize = 1024;
/// Most breakpoints per script.
pub const MAX_BREAKPOINTS_PER_FILE: usize = 1024;
/// Most watch expressions.
pub const MAX_WATCHES: usize = 64;
/// Largest line number a breakpoint may have.
pub const MAX_LINE: u32 = 1_000_000;
/// Largest settings file read back (bytes).
const MAX_SETTINGS_BYTES: u64 = 4 << 20;

/// The debugger settings saved with the project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DebugSettings {
    /// Breakpoint lines per script path.
    pub breakpoints: BTreeMap<String, BTreeSet<u32>>,
    /// Pause when a script raises a runtime error.
    pub pause_on_error: bool,
    /// Watch expressions, in display order.
    pub watches: Vec<String>,
    /// Conditions, hit counts and logpoints, per script and breakpoint
    /// line (only lines that have a breakpoint).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub rules: BTreeMap<String, BTreeMap<u32, BreakpointRule>>,
}

impl DebugSettings {
    /// Drops everything invalid (bad paths, line 0, oversized lists): the
    /// file is user-editable.
    fn sanitized(mut self) -> Self {
        let mut clean = BTreeMap::new();
        for (path, lines) in std::mem::take(&mut self.breakpoints) {
            let Ok(path) = normalize_path(&path) else {
                continue;
            };
            if !path.ends_with(".spk") || clean.len() >= MAX_BREAKPOINT_FILES {
                continue;
            }
            let lines: BTreeSet<u32> = lines
                .into_iter()
                .filter(|l| (1..=MAX_LINE).contains(l))
                .take(MAX_BREAKPOINTS_PER_FILE)
                .collect();
            if !lines.is_empty() {
                clean.insert(path, lines);
            }
        }
        self.breakpoints = clean;
        let rules = std::mem::take(&mut self.rules);
        for (path, by_line) in rules {
            let Ok(path) = normalize_path(&path) else {
                continue;
            };
            let kept: BTreeMap<u32, BreakpointRule> = by_line
                .into_iter()
                .map(|(l, r)| (l, r.normalized()))
                .filter(|(l, r)| {
                    !r.is_plain()
                        && r.validate().is_ok()
                        && self.breakpoints.get(&path).is_some_and(|b| b.contains(l))
                })
                .collect();
            if !kept.is_empty() {
                self.rules.insert(path, kept);
            }
        }
        self.watches
            .retain(|w| !w.trim().is_empty() && !spark::debug::watch_too_long(w));
        self.watches.truncate(MAX_WATCHES);
        self
    }
}

/// A watch expression and its value in the selected frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WatchResult {
    /// The expression.
    pub expr: String,
    /// Its value (when it could be evaluated).
    pub value: Option<DebugVar>,
    /// Why it could not be evaluated.
    pub error: Option<String>,
    /// It failed only because a name it uses is not in scope at the paused
    /// line (shown quietly as "not in scope", not as an error).
    pub out_of_scope: bool,
    /// Evaluated live, while the game runs (not in a paused frame).
    pub live: bool,
}

/// Everything a debugger front end shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DebugState {
    /// Is the game running?
    pub playing: bool,
    /// Is a script paused?
    pub paused: bool,
    /// The paused hook (entity, script, reason, stack).
    pub pause: Option<DebugPause>,
    /// Breakpoint lines per script.
    pub breakpoints: BTreeMap<String, Vec<u32>>,
    /// Breakpoint rules per script and line.
    pub rules: BTreeMap<String, BTreeMap<u32, BreakpointRule>>,
    /// Pause on runtime errors.
    pub pause_on_error: bool,
    /// Watch expressions.
    pub watches: Vec<String>,
}

/// How to continue a paused script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DebugAction {
    /// Run to the next breakpoint.
    Continue,
    /// Next line of this function.
    StepOver,
    /// Next line, entering calls.
    StepInto,
    /// Next line after this function returns.
    StepOut,
}

impl DebugAction {
    fn resume(self) -> Resume {
        match self {
            DebugAction::Continue => Resume::Continue,
            DebugAction::StepOver => Resume::StepOver,
            DebugAction::StepInto => Resume::StepInto,
            DebugAction::StepOut => Resume::StepOut,
        }
    }
}

/// Moves breakpoints after an edit of a script's text so they stay on the
/// same statements: lines below the edited region shift by the number of
/// lines added or removed; breakpoints on removed lines move to the first
/// line of the edit. Returns the new set.
#[must_use]
pub fn shift_breakpoints(before: &str, after: &str, lines: &BTreeSet<u32>) -> BTreeSet<u32> {
    if before == after || lines.is_empty() {
        return lines.clone();
    }
    let shift = LineShift::new(before, after);
    lines.iter().filter_map(|&l| shift.map(l)).collect()
}

/// Where the lines of a text go after an edit (see [`shift_breakpoints`]).
#[derive(Clone, Copy, Debug)]
pub struct LineShift {
    /// Unchanged lines at the start.
    prefix: usize,
    /// First unchanged line after the edit in the old text (0-based).
    old_end: usize,
    /// Lines added (negative: removed).
    delta: i64,
    /// Lines of the new text.
    new_len: usize,
    /// Unchanged lines at the end.
    suffix: usize,
}

impl LineShift {
    /// The line mapping of the edit from `before` to `after`.
    #[must_use]
    pub fn new(before: &str, after: &str) -> Self {
        let a: Vec<&str> = before.split('\n').collect();
        let b: Vec<&str> = after.split('\n').collect();
        let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        let max_suffix = a.len().min(b.len()) - prefix;
        let suffix = a
            .iter()
            .rev()
            .zip(b.iter().rev())
            .take(max_suffix)
            .take_while(|(x, y)| x == y)
            .count();
        LineShift {
            prefix,
            old_end: a.len() - suffix,
            delta: b.len() as i64 - a.len() as i64,
            new_len: b.len(),
            suffix,
        }
    }

    /// The new number of 1-based line `line`, if it still exists.
    #[must_use]
    pub fn map(&self, line: u32) -> Option<u32> {
        let i = i64::from(line) - 1; // 0-based
        let moved = if (i as usize) < self.prefix {
            i
        } else if (i as usize) >= self.old_end {
            i + self.delta
        } else {
            // Inside the replaced region: keep it if the line survived in
            // place, otherwise put it at the start of the edit.
            i.min(self.prefix as i64 + (self.new_len - self.suffix - self.prefix) as i64 - 1)
                .max(self.prefix as i64)
        };
        (0..self.new_len as i64)
            .contains(&moved)
            .then(|| u32::try_from(moved + 1).ok())
            .flatten()
    }
}

/// The first line with code at or after `line` (or `line` itself when the
/// lines with code are unknown or all above it).
#[must_use]
pub fn snap_line(line: u32, code: Option<&BTreeSet<u32>>) -> u32 {
    code.and_then(|c| c.range(line..).next().copied())
        .unwrap_or(line)
}

/// [`snap_line`] for every line of a set.
fn snap_lines(lines: &BTreeSet<u32>, code: &BTreeSet<u32>) -> BTreeSet<u32> {
    lines.iter().map(|&l| snap_line(l, Some(code))).collect()
}

/// Adds `line` to `lines`, or removes it if present. Returns whether it is
/// in the set now.
fn toggle_in(lines: &mut BTreeSet<u32>, line: u32) -> bool {
    if lines.remove(&line) {
        false
    } else {
        lines.insert(line);
        true
    }
}

/// Normalizes a script path for breakpoints.
fn script_path(path: &str) -> EditorResult<String> {
    let path = normalize_path(path).map_err(|e| invalid(e.to_string()))?;
    if !path.ends_with(".spk") {
        return Err(invalid("breakpoints can only be set in .spk scripts"));
    }
    Ok(path)
}

impl EditorCore {
    /// Where the debugger settings are saved.
    fn debug_settings_path(&self) -> PathBuf {
        self.project_dir.join(".ember").join("debug.json")
    }

    /// Loads the saved debugger settings (missing or broken files give the
    /// defaults, with a warning for broken ones).
    pub(super) fn load_debug_settings(&mut self) {
        let path = self.debug_settings_path();
        let Ok(meta) = std::fs::metadata(&path) else {
            return;
        };
        if meta.len() > MAX_SETTINGS_BYTES {
            self.log
                .warn("editor", ".ember/debug.json is too large; ignored");
            return;
        }
        match std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str::<DebugSettings>(&t).map_err(|e| e.to_string()))
        {
            Ok(s) => self.debug = s.sanitized(),
            Err(e) => {
                self.log
                    .warn("editor", format!(".ember/debug.json ignored: {e}"));
            }
        }
    }

    /// Saves the settings; a failure is reported as a warning (the change
    /// is already in effect for this session).
    fn persist_debug_settings(&mut self) {
        if let Err(e) = self.save_debug_settings() {
            self.log
                .warn("editor", format!("debugger settings not saved: {e}"));
        }
    }

    fn save_debug_settings(&mut self) -> EditorResult<()> {
        let path = self.debug_settings_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| EditorError::Io(e.to_string()))?;
        }
        let text = serde_json::to_string_pretty(&self.debug)
            .map_err(|e| EditorError::Io(e.to_string()))?;
        atomic_write(&path, text.as_bytes())
            .map_err(|e| EditorError::Io(format!("{}: {e}", path.display())))
    }

    /// The saved debugger settings.
    pub fn debug_settings(&self) -> &DebugSettings {
        &self.debug
    }

    /// Breakpoint lines of one script.
    pub fn breakpoints_in(&self, path: &str) -> BTreeSet<u32> {
        self.debug
            .breakpoints
            .get(path)
            .cloned()
            .unwrap_or_default()
    }

    /// Changes whenever the saved breakpoints change (front ends showing
    /// breakpoints refresh then).
    pub fn breakpoint_generation(&self) -> u64 {
        self.breakpoint_generation
    }

    /// The lines of `path` where a breakpoint can stop, compiled from
    /// `source` (or the file on disk). `None` if it does not compile.
    pub fn breakable_lines(&self, path: &str, source: Option<&str>) -> Option<BTreeSet<u32>> {
        let disk;
        let source = match source {
            Some(s) => s,
            None => {
                disk = self.assets.read_string(path).ok()?;
                &disk
            }
        };
        self.checker
            .compile_in(self.assets.as_ref(), path, source)
            .ok()
            .map(|m| m.breakable_lines(path))
    }

    /// Compiles one script from source (without saving), like
    /// [`EditorCore::lint_script_source`] (errors, or the warnings of a
    /// script that compiles), and also returns the lines a breakpoint can
    /// stop at when it compiles.
    pub fn check_script_lines(
        &self,
        path: &str,
        source: &str,
    ) -> (Vec<ScriptDiagnostic>, Option<BTreeSet<u32>>) {
        let no_overrides = std::collections::HashMap::new();
        let (module, mut diags) =
            self.checker
                .lint_tests_with(self.assets.as_ref(), &no_overrides, path, source);
        if let Some(module) = &module {
            diags.extend(self.project_lints(path, source, module));
        }
        (diags, module.map(|m| m.breakable_lines(path)))
    }

    /// Replaces the breakpoints of a script (an empty list clears them),
    /// applies them to the running game and saves them. Lines without code
    /// move to the next line with code (when the script compiles). Returns
    /// the sorted lines.
    ///
    /// # Errors
    /// Invalid path, line 0 or above [`MAX_LINE`], or too many breakpoints.
    /// A settings file that cannot be written is only a warning.
    pub fn set_breakpoints(&mut self, path: &str, lines: &[u32]) -> EditorResult<Vec<u32>> {
        let path = script_path(path)?;
        if let Some(bad) = lines.iter().find(|l| !(1..=MAX_LINE).contains(*l)) {
            return Err(invalid(format!(
                "breakpoint line {bad} is out of range (1..={MAX_LINE})"
            )));
        }
        let mut set: BTreeSet<u32> = lines.iter().copied().collect();
        if !set.is_empty()
            && let Some(code) = self.breakable_lines(&path, None)
        {
            set = snap_lines(&set, &code);
        }
        if set.len() > MAX_BREAKPOINTS_PER_FILE {
            return Err(invalid(format!(
                "too many breakpoints in {path} (the limit is {MAX_BREAKPOINTS_PER_FILE})"
            )));
        }
        if set.is_empty() {
            self.debug.breakpoints.remove(&path);
        } else {
            if !self.debug.breakpoints.contains_key(&path)
                && self.debug.breakpoints.len() >= MAX_BREAKPOINT_FILES
            {
                return Err(invalid(format!(
                    "too many scripts with breakpoints (the limit is {MAX_BREAKPOINT_FILES})"
                )));
            }
            self.debug.breakpoints.insert(path.clone(), set.clone());
        }
        self.breakpoints_changed(&path);
        Ok(set.into_iter().collect())
    }

    /// Drops the rules of `path` whose breakpoint is gone.
    fn prune_rules(&mut self, path: &str) {
        let lines = self.debug.breakpoints.get(path);
        if let Some(rules) = self.debug.rules.get_mut(path) {
            rules.retain(|l, _| lines.is_some_and(|b| b.contains(l)));
            if rules.is_empty() {
                self.debug.rules.remove(path);
            }
        }
    }

    /// The rule of the breakpoint at `path:line`, if it has one.
    pub fn breakpoint_rule(&self, path: &str, line: u32) -> Option<&BreakpointRule> {
        self.debug.rules.get(path)?.get(&line)
    }

    /// The rules of one script's breakpoints, by line.
    pub fn breakpoint_rules_in(&self, path: &str) -> BTreeMap<u32, BreakpointRule> {
        self.debug.rules.get(path).cloned().unwrap_or_default()
    }

    /// Gives the breakpoint at `path:line` a condition, hit count or log
    /// message (adding the breakpoint when there is none; a line without
    /// code means the next line with code). A plain rule keeps the
    /// breakpoint and removes its rule. Saved and applied to the running
    /// game. Returns the breakpoint's line.
    ///
    /// # Errors
    /// Invalid path, line or rule (see [`BreakpointRule::validate`]), or
    /// too many breakpoints.
    pub fn set_breakpoint_rule(
        &mut self,
        path: &str,
        line: u32,
        rule: &BreakpointRule,
    ) -> EditorResult<u32> {
        let path = script_path(path)?;
        let rule = rule.normalized();
        rule.validate().map_err(invalid)?;
        if !(1..=MAX_LINE).contains(&line) {
            return Err(invalid(format!(
                "breakpoint line {line} is out of range (1..={MAX_LINE})"
            )));
        }
        let line = snap_line(line, self.breakable_lines(&path, None).as_ref());
        let mut lines = self.breakpoints_in(&path);
        if lines.insert(line) {
            let lines: Vec<u32> = lines.into_iter().collect();
            self.set_breakpoints(&path, &lines)?;
        }
        let rules = self.debug.rules.entry(path.clone()).or_default();
        if rule.is_plain() {
            rules.remove(&line);
        } else {
            rules.insert(line, rule);
        }
        if rules.is_empty() {
            self.debug.rules.remove(&path);
        }
        self.breakpoints_changed(&path);
        Ok(line)
    }

    /// Applies, saves and announces a change of one script's breakpoints.
    fn breakpoints_changed(&mut self, path: &str) {
        self.prune_rules(path);
        self.breakpoint_generation += 1;
        self.apply_breakpoints(path);
        self.persist_debug_settings();
    }

    /// Adds or removes the breakpoint at `path:line` (a line without code
    /// means the next line with code). Returns whether it is set now and
    /// its line.
    ///
    /// # Errors
    /// See [`EditorCore::set_breakpoints`].
    pub fn toggle_breakpoint(&mut self, path: &str, line: u32) -> EditorResult<(bool, u32)> {
        let path = script_path(path)?;
        let line = snap_line(line, self.breakable_lines(&path, None).as_ref());
        let mut lines = self.breakpoints_in(&path);
        let now = toggle_in(&mut lines, line);
        let lines: Vec<u32> = lines.into_iter().collect();
        self.set_breakpoints(&path, &lines)?;
        Ok((now, line))
    }

    /// Toggles a breakpoint in an editor buffer that may have unsaved edits:
    /// `display` are the breakpoints as shown for `buffer` (whose last saved
    /// text is `saved`), `line` a line of `buffer`. The saved breakpoints
    /// get the same change mapped back onto the saved text (a line that
    /// only exists in the buffer maps to its nearest saved neighbour until
    /// the buffer is saved). Returns the new display set, whether the
    /// breakpoint is set now, and its line in the buffer.
    ///
    /// # Errors
    /// See [`EditorCore::set_breakpoints`].
    pub fn toggle_buffer_breakpoint(
        &mut self,
        path: &str,
        saved: &str,
        buffer: &str,
        display: &BTreeSet<u32>,
        line: u32,
    ) -> EditorResult<(BTreeSet<u32>, bool, u32)> {
        let path = script_path(path)?;
        let line = snap_line(line, self.breakable_lines(&path, Some(buffer)).as_ref());
        let mut shown = display.clone();
        let now = toggle_in(&mut shown, line);
        let on_disk = shift_breakpoints(buffer, saved, &shown);
        let on_disk: Vec<u32> = on_disk.into_iter().collect();
        self.set_breakpoints(&path, &on_disk)?;
        Ok((shown, now, line))
    }

    /// The text of a script changed from `before` to `after` (a write
    /// through the editor, a change on disk): its saved breakpoints move
    /// with their statements.
    pub fn rebase_breakpoints(&mut self, path: &str, before: &str, after: &str) {
        let Some(lines) = self.debug.breakpoints.get(path) else {
            return;
        };
        let moved = shift_breakpoints(before, after, lines);
        if &moved == lines {
            return;
        }
        if let Some(rules) = self.debug.rules.remove(path) {
            let shift = LineShift::new(before, after);
            let rules: BTreeMap<u32, BreakpointRule> = rules
                .into_iter()
                .filter_map(|(l, r)| Some((shift.map(l)?, r)))
                .collect();
            self.debug.rules.insert(path.to_string(), rules);
        }
        if moved.is_empty() {
            self.debug.breakpoints.remove(path);
        } else {
            self.debug.breakpoints.insert(path.to_string(), moved);
        }
        self.breakpoints_changed(path);
    }

    /// Removes the breakpoints of one script, or all of them.
    ///
    /// # Errors
    /// Invalid path or the settings file cannot be written.
    pub fn clear_breakpoints(&mut self, path: Option<&str>) -> EditorResult<()> {
        match path {
            Some(p) => {
                self.set_breakpoints(p, &[])?;
            }
            None => {
                let paths: Vec<String> = self.debug.breakpoints.keys().cloned().collect();
                self.debug.breakpoints.clear();
                self.debug.rules.clear();
                self.breakpoint_generation += 1;
                for p in paths {
                    self.apply_breakpoints(&p);
                }
                self.persist_debug_settings();
            }
        }
        Ok(())
    }

    /// Turns pause-on-error on or off (saved, applied to the running game).
    ///
    /// # Errors
    /// None today (a settings file that cannot be written is a warning).
    pub fn set_pause_on_error(&mut self, on: bool) -> EditorResult<()> {
        self.debug.pause_on_error = on;
        if let Some(play) = &mut self.play {
            play.sim.set_pause_on_error(on);
        }
        self.persist_debug_settings();
        Ok(())
    }

    /// Replaces the watch expressions (saved).
    ///
    /// # Errors
    /// Too many or too long expressions (a settings file that cannot be
    /// written is a warning).
    pub fn set_watches(&mut self, watches: Vec<String>) -> EditorResult<()> {
        if watches.len() > MAX_WATCHES {
            return Err(invalid(format!(
                "too many watch expressions (the limit is {MAX_WATCHES})"
            )));
        }
        let mut clean = Vec::with_capacity(watches.len());
        for w in watches {
            let w = w.trim().to_string();
            if spark::debug::watch_too_long(&w) {
                return Err(invalid(format!(
                    "watch expression too long (the limit is {} characters)",
                    spark::debug::MAX_WATCH_LEN
                )));
            }
            if !w.is_empty() {
                clean.push(w);
            }
        }
        self.debug.watches = clean;
        self.persist_debug_settings();
        Ok(())
    }

    /// Pushes one script's breakpoints into the running game.
    fn apply_breakpoints(&mut self, path: &str) {
        let lines: Vec<u32> = self.breakpoints_in(path).into_iter().collect();
        let rules = self.breakpoint_rules_in(path);
        if let Some(play) = &mut self.play
            && let Err(e) = play
                .sim
                .set_breakpoints(path, &lines)
                .and_then(|()| play.sim.set_breakpoint_rules(path, &rules))
        {
            self.log
                .warn("editor", format!("breakpoints in {path}: {e}"));
        }
    }

    /// Attaches the debugger with the saved settings to a new game.
    pub(super) fn configure_debugger(&self, sim: &mut ember_runtime::Simulation) {
        sim.set_debugging(true);
        sim.set_pause_on_error(self.debug.pause_on_error);
        for (path, lines) in &self.debug.breakpoints {
            let lines: Vec<u32> = lines.iter().copied().collect();
            let _ = sim.set_breakpoints(path, &lines);
        }
        for (path, rules) in &self.debug.rules {
            let _ = sim.set_breakpoint_rules(path, rules);
        }
    }

    /// Is a script paused in the debugger?
    pub fn is_debug_paused(&self) -> bool {
        self.play.as_ref().is_some_and(|p| p.sim.is_debug_paused())
    }

    /// Counts pauses: changes every time the game pauses in the debugger
    /// (front ends use it to reveal the new location once).
    pub fn debug_pause_count(&self) -> u64 {
        self.debug_pauses
    }

    /// Notes a pause that just happened (`was` = paused before the
    /// operation): bumps the counter and logs where.
    pub(super) fn note_debug_pause(&mut self, was: bool) {
        let Some(play) = &self.play else {
            return;
        };
        if was || !play.sim.is_debug_paused() {
            return;
        }
        self.debug_pauses += 1;
        self.last_paused_entity = play.sim.debug_pause().map(|p| EntityId(p.entity));
        // Breakpoints, errors and pause requests are logged; steps are not
        // (they would flood the console).
        if let Some(p) = play.sim.debug_pause().filter(|p| p.reason != "step") {
            let at = p
                .frames
                .first()
                .map(|f| format!("{}:{}:{}", f.path, f.line, f.col))
                .unwrap_or_default();
            let msg = match &p.error {
                Some(e) => format!("paused on {} at {at}: {e}", p.reason),
                None => format!(
                    "paused ({}) at {at} in entity {} ({})",
                    p.reason, p.entity, p.entity_name
                ),
            };
            self.log.info("debugger", msg);
        }
    }

    /// The paused hook (entity, script, reason, stack), if any.
    pub fn debug_pause(&self) -> Option<DebugPause> {
        self.play.as_ref().and_then(|p| p.sim.debug_pause())
    }

    /// The debugger's state: pause location and stack, breakpoints,
    /// settings.
    pub fn debug_state(&self) -> DebugState {
        let pause = self.play.as_ref().and_then(|p| p.sim.debug_pause());
        DebugState {
            playing: self.play.is_some(),
            paused: pause.is_some(),
            pause,
            breakpoints: self
                .debug
                .breakpoints
                .iter()
                .map(|(p, l)| (p.clone(), l.iter().copied().collect()))
                .collect(),
            rules: self.debug.rules.clone(),
            pause_on_error: self.debug.pause_on_error,
            watches: self.debug.watches.clone(),
        }
    }

    fn require_paused(&self) -> EditorResult<&ember_runtime::Simulation> {
        let play = self
            .play
            .as_ref()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        if !play.sim.is_debug_paused() {
            return Err(EditorError::State(
                "no script is paused in the debugger".into(),
            ));
        }
        Ok(&play.sim)
    }

    fn require_paused_mut(&mut self) -> EditorResult<&mut ember_runtime::Simulation> {
        self.require_paused()?;
        self.play
            .as_mut()
            .map(|p| &mut p.sim)
            .ok_or_else(|| EditorError::State("not in play mode".into()))
    }

    /// Continues or steps the paused script; the rest of the frame runs
    /// unless it pauses again. Returns the new state.
    ///
    /// # Errors
    /// Not in play mode, or nothing is paused.
    pub fn debug_resume(&mut self, action: DebugAction) -> EditorResult<DebugState> {
        self.require_paused()?;
        let paused_again = match &mut self.play {
            Some(play) => play.sim.debug_resume(action.resume()),
            None => false,
        };
        if paused_again {
            // A new location, even though the game never stopped pausing.
            self.note_debug_pause(false);
        }
        self.pump_play_log();
        Ok(self.debug_state())
    }

    /// Pauses at the next script line the game executes.
    ///
    /// # Errors
    /// Not in play mode, or a script is already paused.
    pub fn debug_request_pause(&mut self) -> EditorResult<()> {
        let play = self
            .play
            .as_mut()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        if play.sim.is_debug_paused() {
            return Err(EditorError::State(
                "a script is already paused in the debugger".into(),
            ));
        }
        play.sim.request_debug_pause();
        // A game paused with the play controls would never reach a line.
        if play.paused {
            play.paused = false;
            play.sim.set_paused(false);
        }
        Ok(())
    }

    /// The running game's suspended coroutines (of `entity`'s scripts, or
    /// every entity's), in entity, script and start order: what each
    /// waits for and the line it waits at. Works whether or not a script
    /// is paused.
    ///
    /// # Errors
    /// Not in play mode.
    pub fn debug_coroutines(
        &self,
        entity: Option<u64>,
    ) -> EditorResult<Vec<ember_runtime::CoroutineEntry>> {
        let play = self
            .play
            .as_ref()
            .ok_or_else(|| EditorError::State("not in play mode".into()))?;
        Ok(play.sim.debug_coroutines(entity.map(EntityId)))
    }

    /// Locals and script variables of a frame of the paused script.
    ///
    /// # Errors
    /// Nothing is paused or the frame does not exist.
    pub fn debug_scopes(&self, frame: usize) -> EditorResult<DebugScopes> {
        self.require_paused()?
            .debug_scopes(frame)
            .map_err(EditorError::Invalid)
    }

    /// Evaluates a watch expression in a frame of the paused script (entity
    /// properties such as `other.name` are read through their getters).
    ///
    /// # Errors
    /// Nothing is paused, or the expression cannot be evaluated.
    pub fn debug_evaluate(&mut self, frame: usize, expr: &str) -> EditorResult<DebugVar> {
        self.require_paused_mut()?
            .debug_watch(frame, expr)
            .map_err(EditorError::Invalid)
    }

    /// The entity live watches read while the game runs (nothing paused):
    /// the selected entity when it runs a script, otherwise the entity of
    /// the last pause while it still runs one. With its name.
    pub fn live_watch_context(&self) -> Option<(EntityId, String)> {
        let play = self.play.as_ref()?;
        if play.sim.is_debug_paused() {
            return None;
        }
        let world = &play.sim.state.world;
        let scripted = |id: EntityId| {
            world.contains(id) && world.get::<ember_runtime::core::Script>(id).is_some()
        };
        let id = self
            .selection
            .primary()
            .filter(|&id| scripted(id))
            .or(self.last_paused_entity.filter(|&id| scripted(id)))?;
        Some((id, world.name(id)))
    }

    /// Every watch expression evaluated in `frame` of the paused script
    /// (errors per entry). While the game runs, they are evaluated live
    /// against the scripts of [`EditorCore::live_watch_context`] (read
    /// only, every call); outside play mode they stay unevaluated.
    pub fn evaluate_watches(&mut self, frame: usize) -> Vec<WatchResult> {
        let watches = self.debug.watches.clone();
        let live = self.live_watch_context().map(|(id, _)| id);
        let paused = self.is_debug_paused();
        let playing = self.play.is_some();
        let mut sim = self.play.as_mut().map(|p| &mut p.sim);
        watches
            .iter()
            .map(|w| {
                let r = match (sim.as_mut(), paused, live) {
                    (Some(s), true, _) => Some(s.debug_watch(frame, w)),
                    (Some(s), false, Some(id)) => Some(s.live_watch(id, w)),
                    _ => None,
                };
                match r {
                    Some(Ok(v)) => WatchResult {
                        expr: w.clone(),
                        value: Some(v),
                        error: None,
                        out_of_scope: false,
                        live: !paused,
                    },
                    Some(Err(e)) => WatchResult {
                        expr: w.clone(),
                        value: None,
                        out_of_scope: spark::watch::is_unknown_name(&e),
                        error: Some(e),
                        live: !paused,
                    },
                    None => WatchResult {
                        expr: w.clone(),
                        value: None,
                        error: Some(if playing {
                            "select an entity that runs a script to watch it live".into()
                        } else {
                            "the game is not running".into()
                        }),
                        out_of_scope: false,
                        live: false,
                    },
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(v: &[u32]) -> BTreeSet<u32> {
        v.iter().copied().collect()
    }

    #[test]
    fn breakpoints_follow_inserted_and_removed_lines() {
        let before = "a\nb\nc\nd\n";
        // A line inserted above line 3.
        let after = "a\nb\nNEW\nc\nd\n";
        assert_eq!(
            shift_breakpoints(before, after, &set(&[1, 3, 4])),
            set(&[1, 4, 5])
        );
        // Line 2 removed.
        let after = "a\nc\nd\n";
        assert_eq!(
            shift_breakpoints(before, after, &set(&[1, 2, 3, 4])),
            set(&[1, 2, 3])
        );
        // Edits within a line keep it.
        let after = "a\nB!\nc\nd\n";
        assert_eq!(shift_breakpoints(before, after, &set(&[2])), set(&[2]));
        // Unchanged text or no breakpoints.
        assert_eq!(shift_breakpoints(before, before, &set(&[2])), set(&[2]));
        assert!(shift_breakpoints(before, "x", &BTreeSet::new()).is_empty());
        // Everything deleted: breakpoints collapse onto the remaining line.
        assert_eq!(shift_breakpoints(before, "", &set(&[2, 4])), set(&[1]));
    }

    #[test]
    fn lines_without_code_snap_to_the_next_line_with_code() {
        let code = set(&[3, 5, 9]);
        assert_eq!(snap_line(1, Some(&code)), 3);
        assert_eq!(snap_line(5, Some(&code)), 5);
        assert_eq!(snap_line(6, Some(&code)), 9);
        assert_eq!(snap_line(12, Some(&code)), 12, "nothing below: kept");
        assert_eq!(snap_line(4, None), 4, "unknown code lines: kept");
        assert_eq!(snap_lines(&set(&[1, 2, 4]), &code), set(&[3, 5]));
    }

    #[test]
    fn saved_settings_are_sanitized() {
        let mut s = DebugSettings::default();
        s.breakpoints.insert("../evil.spk".into(), set(&[1]));
        s.breakpoints.insert("scripts/a.txt".into(), set(&[1]));
        s.breakpoints.insert("scripts\\b.spk".into(), set(&[0, 2]));
        s.breakpoints.insert("scripts/c.spk".into(), set(&[0]));
        s.watches = vec![" ".into(), "x".into(), "y".repeat(1000)];
        let rule = |c: &str| BreakpointRule {
            condition: Some(c.into()),
            ..BreakpointRule::default()
        };
        s.rules.insert(
            "scripts/b.spk".into(),
            BTreeMap::from([
                (2, rule(" hp < 0 ")),
                (3, rule("no breakpoint here")),
                (4, rule(" ")),
            ]),
        );
        s.rules
            .insert("scripts/c.spk".into(), BTreeMap::from([(1, rule("x"))]));
        let s = s.sanitized();
        assert_eq!(s.breakpoints.len(), 1);
        assert_eq!(s.breakpoints["scripts/b.spk"], set(&[2]));
        assert_eq!(s.watches, vec!["x".to_string()]);
        assert_eq!(
            s.rules,
            BTreeMap::from([(
                "scripts/b.spk".to_string(),
                BTreeMap::from([(2, rule("hp < 0"))])
            )])
        );
    }
}
