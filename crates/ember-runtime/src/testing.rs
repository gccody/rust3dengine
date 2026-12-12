//! Unit tests written in Spark: discovery and the runner.
//!
//! A script or module declares tests next to the code they check:
//!
//! ```text
//! fn add(a: int, b: int) -> int { return a + b }
//!
//! test "adds two numbers" {
//!     assert_eq(add(2, 3), 5)
//! }
//! ```
//!
//! Games never contain them: a normal compile leaves `test` blocks out
//! entirely (neither checked nor compiled, so a broken test cannot break
//! play mode or an export), and only this runner compiles a file with them
//! (`spark::CompileOptions::tests`). The editor's live checks include
//! them so their errors show while they are written.
//!
//! Each test runs on its own: a fresh, empty game (a [`Simulation`] of an
//! empty scene with the project's assets and settings) holding one entity
//! named `Test` that is `self`, with the file's variables at their initial
//! values. Hooks do not run by themselves; a test calls what it checks,
//! hooks included (`on_update(0.1)`). Engine functions act on that game,
//! so `world.spawn(...)` in one test is gone in the next. A test passes
//! when its block finishes and fails at the first runtime error: a failed
//! `assert`, `assert_eq` or `assert_ne`, or any other fault, with its
//! message and line. An instruction budget stops runaway loops.
//!
//! The editor's Test Runner panel, `ember-editor test` and the `test.*`
//! RPC methods all call [`run_tests`].

use std::sync::Arc;
use std::time::Instant;

use ember_core::assets::AssetSource;
use ember_core::project::SimulationSettings;
use ember_core::scene::{SceneFile, SceneSettings};
use ember_core::world::World;
use serde::Serialize;
use spark::{Instance, Vm, VmConfig};

use crate::audio::Audio;
use crate::simulation::Simulation;

/// Instructions one test may run before it is stopped (a loop that never
/// ends fails instead of hanging the runner).
pub const TEST_INSTRUCTION_BUDGET: u64 = 200_000_000;

/// Most output lines (`print`) kept per test.
pub const MAX_TEST_OUTPUT: usize = 200;

/// Folders whose scripts are not game code (editor plugins and add-ons run
/// against the editor API) and are not searched for tests.
const NOT_GAME_CODE: [&str; 2] = ["editor/", "addons/"];

/// One `test "name" { ... }` block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TestCase {
    /// The script or module declaring it.
    pub path: String,
    /// The name as written.
    pub name: String,
    /// 1-based line of `test`.
    pub line: u32,
}

/// Which tests to run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TestSelection {
    /// Only this file (`None`: every file with tests).
    pub path: Option<String>,
    /// Only the test of this name (needs `path`), or with `filter`
    /// semantics when `path` is `None`.
    pub name: Option<String>,
    /// Only tests whose name or path contains this text (case-insensitive).
    pub filter: Option<String>,
}

impl TestSelection {
    fn wants(&self, case: &TestCase) -> bool {
        if self.path.as_deref().is_some_and(|p| p != case.path) {
            return false;
        }
        if self.name.as_deref().is_some_and(|n| n != case.name) {
            return false;
        }
        match &self.filter {
            Some(f) => {
                let f = f.to_lowercase();
                case.name.to_lowercase().contains(&f) || case.path.to_lowercase().contains(&f)
            }
            None => true,
        }
    }
}

/// Where a failure happened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TestLocation {
    /// Script path.
    pub path: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column.
    pub col: u32,
    /// The function (`test "name"` for the test block itself).
    pub function: String,
}

/// The result of one test.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TestResult {
    /// The test.
    #[serde(flatten)]
    pub case: TestCase,
    /// It finished without an error.
    pub passed: bool,
    /// Why it failed.
    pub message: Option<String>,
    /// The call stack of the failure, innermost first (the first frame is
    /// the failing line).
    pub trace: Vec<TestLocation>,
    /// What it printed.
    pub output: Vec<String>,
    /// How long it ran, in milliseconds.
    pub millis: f64,
}

/// A file whose tests could not run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TestFileError {
    /// The file.
    pub path: String,
    /// What is wrong: its compile errors (`path:line:col: message`, one per
    /// line) or why it could not be read.
    pub message: String,
    /// 1-based line of the first error (0 when unknown).
    pub line: u32,
}

/// The results of a run.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct TestReport {
    /// Every test that ran, by file then source order.
    pub results: Vec<TestResult>,
    /// Files with tests that did not compile (their tests did not run).
    pub errors: Vec<TestFileError>,
    /// How many passed.
    pub passed: usize,
    /// How many failed.
    pub failed: usize,
}

impl TestReport {
    /// Every selected test ran and passed (and no file failed to compile).
    #[must_use]
    pub fn ok(&self) -> bool {
        self.failed == 0 && self.errors.is_empty()
    }

    /// A one-line summary: "12 passed, 1 failed (2 files did not compile)".
    #[must_use]
    pub fn summary(&self) -> String {
        let mut s = format!("{} passed, {} failed", self.passed, self.failed);
        match self.errors.len() {
            0 => {}
            1 => s.push_str(" (1 file did not compile)"),
            n => s.push_str(&format!(" ({n} files did not compile)")),
        }
        s
    }
}

/// The report as text for a terminal: one line per test (`ok` or
/// `FAIL`, `path:line`, name), under each failure its message, call stack
/// and output, the files that did not compile, and the summary last.
#[must_use]
pub fn report_text(report: &TestReport) -> String {
    let mut out = String::new();
    for r in &report.results {
        let mark = if r.passed { "ok  " } else { "FAIL" };
        out.push_str(&format!(
            "{mark} {}:{}  {}\n",
            r.case.path, r.case.line, r.case.name
        ));
        if r.passed {
            continue;
        }
        if let Some(m) = &r.message {
            for line in m.lines() {
                out.push_str(&format!("       {line}\n"));
            }
        }
        for f in &r.trace {
            out.push_str(&format!(
                "         at {} ({}:{}:{})\n",
                f.function, f.path, f.line, f.col
            ));
        }
        for line in &r.output {
            out.push_str(&format!("       | {line}\n"));
        }
    }
    for e in &report.errors {
        out.push_str(&format!("ERROR {}: its tests did not compile\n", e.path));
        for line in e.message.lines() {
            out.push_str(&format!("       {line}\n"));
        }
    }
    if report.results.is_empty() && report.errors.is_empty() {
        out.push_str("no tests found (write `test \"name\" { ... }` blocks in a script)\n");
    }
    out.push_str(&report.summary());
    out.push('\n');
    out
}

/// Is `path` game code that may hold tests?
fn is_test_candidate(path: &str) -> bool {
    path.ends_with(".spk") && !NOT_GAME_CODE.iter().any(|d| path.starts_with(d))
}

/// The tests a source declares, by parsing only (no type check), so a file
/// with errors still lists them.
#[must_use]
pub fn tests_in_source(path: &str, source: &str) -> Vec<TestCase> {
    // Most files have none; skip the parse.
    if !source.contains("test") {
        return Vec::new();
    }
    let (program, _) = spark::parser::parse(source);
    program
        .tests()
        .map(|(name, f)| TestCase {
            path: path.to_string(),
            name: name.to_string(),
            line: f.span.line,
        })
        .collect()
}

/// Every test of the project's game scripts (outside `editor/` and
/// `addons/`), by path then source order.
#[must_use]
pub fn discover(assets: &dyn AssetSource) -> Vec<TestCase> {
    let mut paths: Vec<String> = assets
        .list()
        .into_iter()
        .filter(|p| is_test_candidate(p))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        if let Ok(source) = assets.read_string(&path) {
            out.extend(tests_in_source(&path, &source));
        }
    }
    out
}

/// Runs the selected tests (see the module docs). Each file is compiled
/// once with its tests; each test runs in a fresh game.
#[must_use]
pub fn run_tests(
    assets: Arc<dyn AssetSource>,
    settings: &SimulationSettings,
    selection: &TestSelection,
) -> TestReport {
    let cases: Vec<TestCase> = discover(assets.as_ref())
        .into_iter()
        .filter(|c| selection.wants(c))
        .collect();
    let mut report = TestReport::default();
    let empty = SceneFile::from_world(&World::new(), "Tests", SceneSettings::default());
    let mut start = 0;
    while start < cases.len() {
        let path = cases[start].path.clone();
        let end = start + cases[start..].iter().take_while(|c| c.path == path).count();
        run_file(
            &assets,
            settings,
            &empty,
            &path,
            &cases[start..end],
            &mut report,
        );
        start = end;
    }
    report.passed = report.results.iter().filter(|r| r.passed).count();
    report.failed = report.results.len() - report.passed;
    report
}

fn run_file(
    assets: &Arc<dyn AssetSource>,
    settings: &SimulationSettings,
    empty: &SceneFile,
    path: &str,
    cases: &[TestCase],
    report: &mut TestReport,
) {
    let fail_file = |report: &mut TestReport, message: String, line: u32| {
        report.errors.push(TestFileError {
            path: path.to_string(),
            message,
            line,
        });
    };
    let source = match assets.read_string(path) {
        Ok(s) => s,
        Err(e) => return fail_file(report, format!("cannot read the script: {e}"), 0),
    };
    for case in cases {
        let mut sim = match Simulation::new(empty, Arc::clone(assets), Audio::silent(), settings) {
            Ok(s) => s,
            Err(e) => return fail_file(report, format!("cannot start a test game: {e}"), 0),
        };
        let module = match sim.scripts().compile_tests(assets.as_ref(), path, &source) {
            Ok(m) => m,
            Err(diags) => {
                let errors: Vec<_> = diags
                    .iter()
                    .filter(|d| d.severity == crate::scripts::ScriptSeverity::Error)
                    .collect();
                let line = errors.first().map_or(0, |d| d.line);
                let text = errors
                    .iter()
                    .map(|d| format!("{}:{}:{}: {}", d.path, d.line, d.col, d.message))
                    .collect::<Vec<_>>()
                    .join("\n");
                return fail_file(report, text, line);
            }
        };
        let Some(info) = module.tests().iter().find(|t| t.name == case.name).cloned() else {
            continue;
        };
        report
            .results
            .push(run_one(&mut sim, module, case, &info.function));
    }
}

/// Runs one compiled test in `sim` (a fresh game).
fn run_one(
    sim: &mut Simulation,
    module: std::rc::Rc<spark::Module<crate::state::GameState>>,
    case: &TestCase,
    function: &str,
) -> TestResult {
    let id = sim.state.world.spawn_named("Test");
    let mut vm = Vm::with_config(VmConfig {
        instruction_budget: Some(TEST_INSTRUCTION_BUDGET),
        ..VmConfig::default()
    });
    let started = Instant::now();
    let mut instance = Instance::new(module, id.0);
    let previous = sim.state.current_entity.replace(id);
    let result = instance
        .init_globals(&mut vm, &mut sim.state)
        .and_then(|()| instance.call(&mut vm, function, &[], &mut sim.state));
    sim.state.current_entity = previous;
    let millis = started.elapsed().as_secs_f64() * 1000.0;
    let mut output = vm.take_output();
    output.truncate(MAX_TEST_OUTPUT);
    let (passed, message, trace) = match result {
        Ok(_) => (true, None, Vec::new()),
        Err(e) => {
            let mut trace: Vec<TestLocation> = e
                .trace
                .iter()
                .filter(|f| !f.path.is_empty())
                .map(|f| TestLocation {
                    path: f.path.clone(),
                    line: f.line,
                    col: f.col,
                    function: f.function.clone(),
                })
                .collect();
            if trace.is_empty()
                && let Some(span) = e.span
            {
                trace.push(TestLocation {
                    path: e.path.clone(),
                    line: span.line,
                    col: span.col,
                    function: function.to_string(),
                });
            }
            (false, Some(e.message), trace)
        }
    };
    TestResult {
        case: case.clone(),
        passed,
        message,
        trace,
        output,
        millis,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_are_found_by_parsing_and_selected_by_name_path_and_filter() {
        let src =
            "fn f() { }\ntest \"adds\" {\n    assert_eq(1 + 1, 2)\n}\ntest \"Jump height\" { }\n";
        let cases = tests_in_source("scripts/a.spk", src);
        assert_eq!(
            cases,
            [
                TestCase {
                    path: "scripts/a.spk".into(),
                    name: "adds".into(),
                    line: 2
                },
                TestCase {
                    path: "scripts/a.spk".into(),
                    name: "Jump height".into(),
                    line: 5
                },
            ]
        );
        assert!(tests_in_source("scripts/b.spk", "fn f() { }").is_empty());
        let only = |path: Option<&str>, name: Option<&str>, filter: Option<&str>| {
            let sel = TestSelection {
                path: path.map(str::to_string),
                name: name.map(str::to_string),
                filter: filter.map(str::to_string),
            };
            cases
                .iter()
                .filter(|c| sel.wants(c))
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(only(None, None, None), ["adds", "Jump height"]);
        assert_eq!(only(Some("scripts/a.spk"), Some("adds"), None), ["adds"]);
        assert_eq!(only(Some("scripts/x.spk"), None, None), Vec::<&str>::new());
        assert_eq!(only(None, None, Some("jump")), ["Jump height"]);
        assert_eq!(only(None, None, Some("A.SPK")), ["adds", "Jump height"]);
        assert!(is_test_candidate("scripts/a.spk"));
        assert!(!is_test_candidate("editor/tool.spk"));
        assert!(!is_test_candidate("addons/doors/door.spk"));
        assert!(!is_test_candidate("scripts/a.txt"));
    }

    #[test]
    fn report_text_lists_every_test_and_explains_failures() {
        let case = |name: &str, line| TestCase {
            path: "scripts/p.spk".into(),
            name: name.into(),
            line,
        };
        let report = TestReport {
            results: vec![
                TestResult {
                    case: case("moves", 3),
                    passed: true,
                    message: None,
                    trace: Vec::new(),
                    output: vec!["hidden".into()],
                    millis: 0.1,
                },
                TestResult {
                    case: case("jumps", 9),
                    passed: false,
                    message: Some(
                        "assert_eq failed: the values differ\n  left:  1\n  right: 2".into(),
                    ),
                    trace: vec![TestLocation {
                        path: "scripts/p.spk".into(),
                        line: 11,
                        col: 5,
                        function: "test \"jumps\"".into(),
                    }],
                    output: vec!["hp 3".into()],
                    millis: 0.2,
                },
            ],
            errors: vec![TestFileError {
                path: "scripts/b.spk".into(),
                message: "scripts/b.spk:2:5: unknown function `f`".into(),
                line: 2,
            }],
            passed: 1,
            failed: 1,
        };
        assert_eq!(
            report_text(&report),
            "\
ok   scripts/p.spk:3  moves
FAIL scripts/p.spk:9  jumps
       assert_eq failed: the values differ
         left:  1
         right: 2
         at test \"jumps\" (scripts/p.spk:11:5)
       | hp 3
ERROR scripts/b.spk: its tests did not compile
       scripts/b.spk:2:5: unknown function `f`
1 passed, 1 failed (1 file did not compile)
"
        );
        assert!(report_text(&TestReport::default()).starts_with("no tests found"));
    }

    #[test]
    fn summaries_count_failures_and_broken_files() {
        let mut r = TestReport {
            passed: 3,
            failed: 1,
            ..TestReport::default()
        };
        assert_eq!(r.summary(), "3 passed, 1 failed");
        assert!(!r.ok());
        r.failed = 0;
        assert!(r.ok());
        r.errors.push(TestFileError {
            path: "a.spk".into(),
            message: "x".into(),
            line: 1,
        });
        assert_eq!(r.summary(), "3 passed, 0 failed (1 file did not compile)");
        assert!(!r.ok());
    }
}
