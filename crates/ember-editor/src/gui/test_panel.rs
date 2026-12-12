//! The Test Runner panel: the project's Spark tests (`test "name" { ... }`
//! blocks, see [`ember_runtime::testing`]) with their results.
//!
//! Unity's Test Runner and Godot's GUT show the same thing: every test,
//! grouped by file, with a status mark; **Run All**, run one file or one
//! test from its row; a failed test opens its message, the call stack and
//! what it printed, and clicking a test or a stack line opens the script
//! at that line. Tests run against the saved files, each in a fresh empty
//! game, so they never disturb the open scene or a play session; scripts
//! with unsaved edits are named above the list.
//!
//! The list is read again when the panel is shown, on Refresh and every
//! few seconds while it is visible (discovery only parses the scripts).

use std::collections::BTreeMap;

use egui::{RichText, Ui};
use ember_runtime::testing::{TestCase, TestReport, TestResult, TestSelection};

use super::commands::{self, Command};
use super::icons;
use super::script_editor;
use super::state::{Tab, UiState};
use super::theme::PALETTE;
use crate::core::EditorCore;

/// How often the test list is read again while the panel is visible.
const REFRESH_SECONDS: f64 = 3.0;

/// The Test Runner panel's own state.
#[derive(Debug, Default)]
pub struct TestsUi {
    /// Every test of the project, as last discovered.
    pub cases: Vec<TestCase>,
    /// The results of the last run, by `(path, name)`.
    pub results: BTreeMap<(String, String), TestResult>,
    /// Files whose tests did not compile in the last run: path → message.
    pub broken: BTreeMap<String, String>,
    /// The last run's summary line.
    pub summary: Option<String>,
    /// The test whose details are shown.
    pub selected: Option<(String, String)>,
    /// Only tests whose name or path contains this.
    pub filter: String,
    /// When the list was read (`egui` time), `None` to read now.
    pub read_at: Option<f64>,
}

impl TestsUi {
    /// Takes in a run's results: they replace those of the tests that ran.
    pub fn absorb(&mut self, report: TestReport, ran: &TestSelection) {
        for path in self
            .cases
            .iter()
            .filter(|c| ran.path.as_deref().is_none_or(|p| p == c.path))
            .map(|c| c.path.clone())
        {
            self.broken.remove(&path);
        }
        self.summary = Some(report.summary());
        for e in report.errors {
            self.broken.insert(e.path, e.message);
        }
        let failed = report
            .results
            .iter()
            .find(|r| !r.passed)
            .map(|r| (r.case.path.clone(), r.case.name.clone()));
        for r in report.results {
            self.results
                .insert((r.case.path.clone(), r.case.name.clone()), r);
        }
        // Show the first failure at once.
        if let Some(key) = failed {
            self.selected = Some(key);
        }
    }

    /// The status of a test: passed (`Some(true)`), failed (`Some(false)`)
    /// or not run yet.
    pub fn status(&self, case: &TestCase) -> Option<bool> {
        self.results
            .get(&(case.path.clone(), case.name.clone()))
            .map(|r| r.passed)
    }

    /// The tests the filter lets through, grouped by file in order.
    pub fn groups(&self) -> Vec<(&str, Vec<&TestCase>)> {
        let f = self.filter.trim().to_lowercase();
        let mut out: Vec<(&str, Vec<&TestCase>)> = Vec::new();
        for c in &self.cases {
            if !f.is_empty()
                && !c.name.to_lowercase().contains(&f)
                && !c.path.to_lowercase().contains(&f)
            {
                continue;
            }
            match out.last_mut() {
                Some((p, v)) if *p == c.path => v.push(c),
                _ => out.push((&c.path, vec![c])),
            }
        }
        out
    }
}

/// Runs the panel's commands.
pub fn run(cmd: Command, core: &mut EditorCore, ui: &mut UiState) {
    match cmd {
        Command::ShowTests => {
            ui.tests.read_at = None;
            ui.focus_tab(Tab::Tests);
        }
        Command::RunAllTests => run_selection(core, ui, TestSelection::default()),
        Command::RunScriptTests => match commands::active_script(ui) {
            Some(path) => run_selection(
                core,
                ui,
                TestSelection {
                    path: Some(path),
                    ..TestSelection::default()
                },
            ),
            None => ui.status("Open a script to run its tests"),
        },
        _ => {}
    }
}

/// Runs `selection` and shows the results in the panel.
pub fn run_selection(core: &mut EditorCore, ui: &mut UiState, selection: TestSelection) {
    ui.tests.cases = core.list_script_tests();
    ui.tests.read_at = None;
    let report = core.run_script_tests(&selection);
    let summary = report.summary();
    let ok = report.ok();
    let ran = report.results.len() + report.errors.len();
    ui.tests.absorb(report, &selection);
    ui.focus_tab(Tab::Tests);
    if ran == 0 {
        ui.status("No tests to run: write `test \"name\" { ... }` blocks in a script");
    } else if ok {
        ui.status(format!("Tests: {summary}"));
    } else {
        ui.status(format!("Tests failed: {summary}"));
    }
}

/// Scripts with tests that have unsaved edits (the runner reads the files).
pub fn unsaved_test_scripts(ui: &UiState) -> Vec<String> {
    let mut paths: Vec<String> = ui
        .tests
        .cases
        .iter()
        .map(|c| c.path.clone())
        .filter(|p| {
            ui.scripts
                .get(p)
                .is_some_and(super::state::ScriptDoc::dirty)
        })
        .collect();
    paths.dedup();
    paths
}

/// The status mark of a test row: icon and colour.
fn mark(status: Option<bool>) -> (&'static str, egui::Color32) {
    match status {
        Some(true) => (icons::CHECK_CIRCLE, PALETTE.success),
        Some(false) => (icons::X_CIRCLE, PALETTE.error),
        None => (icons::CIRCLE, PALETTE.text_dim),
    }
}

/// Draws the panel.
pub fn show(u: &mut Ui, core: &mut EditorCore, ui: &mut UiState) {
    let now = u.ctx().input(|i| i.time);
    if ui.tests.read_at.is_none_or(|t| now - t > REFRESH_SECONDS) {
        ui.tests.cases = core.list_script_tests();
        ui.tests.read_at = Some(now);
    }
    u.ctx()
        .request_repaint_after(std::time::Duration::from_secs_f64(REFRESH_SECONDS));
    let mut action: Option<TestSelection> = None;
    let mut open: Option<(String, u32, u32)> = None;
    let mut select: Option<(String, String)> = None;
    u.horizontal_wrapped(|u| {
        if u.button(format!("{}  Run All", icons::PLAY))
            .on_hover_text("Run every test of the project (each in a fresh, empty game)")
            .clicked()
        {
            action = Some(TestSelection::default());
        }
        if let Some(path) =
            commands::active_script(ui).filter(|p| ui.tests.cases.iter().any(|c| &c.path == p))
        {
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            if u.button(format!("{}  Run {name}", icons::PLAY))
                .on_hover_text("Run the tests of the script open in the editor")
                .clicked()
            {
                action = Some(TestSelection {
                    path: Some(path),
                    ..TestSelection::default()
                });
            }
        }
        if u.button(icons::ARROW_CLOCKWISE)
            .on_hover_text("Read the list of tests again")
            .clicked()
        {
            ui.tests.read_at = None;
        }
        u.add(
            egui::TextEdit::singleline(&mut ui.tests.filter)
                .hint_text("Filter tests")
                .desired_width(140.0),
        );
        if let Some(s) = &ui.tests.summary {
            let failed =
                ui.tests.results.values().any(|r| !r.passed) || !ui.tests.broken.is_empty();
            let color = if failed {
                PALETTE.error
            } else {
                PALETTE.success
            };
            u.label(RichText::new(s).color(color));
        }
    });
    let unsaved = unsaved_test_scripts(ui);
    if !unsaved.is_empty() {
        u.label(
            RichText::new(format!(
                "{}  Unsaved edits are not tested (save first): {}",
                icons::WARNING,
                unsaved.join(", ")
            ))
            .small()
            .color(PALETTE.warning),
        );
    }
    u.separator();
    if ui.tests.cases.is_empty() {
        u.label(
            RichText::new(
                "No tests yet. Write a test next to the code it checks, in any game script:\n\n\
                 test \"jumping lifts the player\" {\n    jump()\n    assert_eq(velocity.y, JUMP_SPEED)\n}\n\n\
                 assert_eq / assert_ne compare two values, assert(condition, \"why\") checks one.",
            )
            .color(PALETTE.text_dim),
        );
        return;
    }
    let detail_height = if ui.tests.selected.is_some() {
        (u.available_height() * 0.4).clamp(80.0, 260.0)
    } else {
        0.0
    };
    egui::ScrollArea::vertical()
        .id_salt("tests_list")
        .max_height((u.available_height() - detail_height).max(60.0))
        .auto_shrink([false, false])
        .show(u, |u| {
            for (path, cases) in ui.tests.groups() {
                let passed = cases
                    .iter()
                    .filter(|c| ui.tests.status(c) == Some(true))
                    .count();
                u.horizontal(|u| {
                    if u.small_button(icons::PLAY)
                        .on_hover_text("Run this file's tests")
                        .clicked()
                    {
                        action = Some(TestSelection {
                            path: Some(path.to_string()),
                            ..TestSelection::default()
                        });
                    }
                    u.label(RichText::new(path).strong());
                    u.label(
                        RichText::new(format!("{passed}/{}", cases.len()))
                            .small()
                            .color(PALETTE.text_dim),
                    );
                });
                if let Some(msg) = ui.tests.broken.get(path) {
                    let first = msg.lines().next().unwrap_or_default();
                    if u.selectable_label(
                        false,
                        RichText::new(format!("    {}  does not compile: {first}", icons::WARNING))
                            .color(PALETTE.error),
                    )
                    .on_hover_text(msg.as_str())
                    .clicked()
                    {
                        let line = first
                            .split(':')
                            .nth(1)
                            .and_then(|l| l.parse().ok())
                            .unwrap_or(1);
                        open = Some((path.to_string(), line, 1));
                    }
                }
                for c in cases {
                    let key = (c.path.clone(), c.name.clone());
                    let (icon, color) = mark(ui.tests.status(c));
                    let selected = ui.tests.selected.as_ref() == Some(&key);
                    u.horizontal(|u| {
                        u.add_space(12.0);
                        if u.small_button(icons::PLAY)
                            .on_hover_text("Run this test")
                            .clicked()
                        {
                            action = Some(TestSelection {
                                path: Some(c.path.clone()),
                                name: Some(c.name.clone()),
                                filter: None,
                            });
                        }
                        u.label(RichText::new(icon).color(color));
                        let millis = ui
                            .tests
                            .results
                            .get(&key)
                            .map(|r| format!("   {:.1} ms", r.millis))
                            .unwrap_or_default();
                        let r = u
                            .selectable_label(selected, format!("{}{millis}", c.name))
                            .on_hover_text(format!(
                                "{}:{} — click to show the result, double-click to open the test",
                                c.path, c.line
                            ));
                        if r.clicked() {
                            select = Some(key.clone());
                        }
                        if r.double_clicked() {
                            open = Some((c.path.clone(), c.line, 1));
                        }
                    });
                }
            }
        });
    if select.is_some() {
        ui.tests.selected = select;
    }
    if let Some(key) = ui.tests.selected.clone() {
        u.separator();
        egui::ScrollArea::vertical()
            .id_salt("tests_detail")
            .auto_shrink([false, false])
            .show(u, |u| {
                details(u, ui, &key, &mut open);
            });
    }
    if let Some(sel) = action {
        run_selection(core, ui, sel);
    }
    if let Some((path, line, col)) = open {
        script_editor::open_at(core, ui, &path, Some((line as usize, col as usize)));
    }
}

/// The selected test's result: message, call stack (clickable) and
/// output.
fn details(
    u: &mut Ui,
    ui: &UiState,
    key: &(String, String),
    open: &mut Option<(String, u32, u32)>,
) {
    let Some(case) = ui
        .tests
        .cases
        .iter()
        .find(|c| c.path == key.0 && c.name == key.1)
    else {
        return;
    };
    let (icon, color) = mark(ui.tests.status(case));
    if u.selectable_label(
        false,
        RichText::new(format!(
            "{icon}  {}   {}:{}",
            case.name, case.path, case.line
        ))
        .strong()
        .color(color),
    )
    .on_hover_text("Open the test")
    .clicked()
    {
        *open = Some((case.path.clone(), case.line, 1));
    }
    let Some(r) = ui.tests.results.get(key) else {
        u.label(RichText::new("Not run yet.").color(PALETTE.text_dim));
        return;
    };
    if r.passed {
        u.label(RichText::new(format!("Passed in {:.1} ms.", r.millis)).color(PALETTE.success));
    }
    if let Some(m) = &r.message {
        u.add(egui::Label::new(RichText::new(m).monospace().color(PALETTE.error)).wrap());
    }
    for f in &r.trace {
        let text =
            RichText::new(format!("  at {}   {}:{}", f.function, f.path, f.line)).monospace();
        if u.selectable_label(false, text)
            .on_hover_text("Open this line")
            .clicked()
        {
            *open = Some((f.path.clone(), f.line, f.col));
        }
    }
    if !r.output.is_empty() {
        u.label(RichText::new("Output").small().color(PALETTE.text_dim));
        for line in &r.output {
            u.label(RichText::new(line).monospace());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::harness::Harness;

    fn case(path: &str, name: &str, line: u32) -> TestCase {
        TestCase {
            path: path.into(),
            name: name.into(),
            line,
        }
    }

    #[test]
    fn results_replace_those_of_the_tests_that_ran_and_failures_are_selected() {
        let mut t = TestsUi {
            cases: vec![
                case("scripts/a.spk", "one", 3),
                case("scripts/a.spk", "two", 7),
                case("scripts/b.spk", "Jump", 2),
            ],
            ..TestsUi::default()
        };
        assert_eq!(
            t.groups()
                .iter()
                .map(|(p, c)| (*p, c.len()))
                .collect::<Vec<_>>(),
            [("scripts/a.spk", 2), ("scripts/b.spk", 1)]
        );
        t.filter = "jump".into();
        assert_eq!(t.groups().len(), 1);
        t.filter.clear();
        let result = |c: &TestCase, passed| TestResult {
            case: c.clone(),
            passed,
            message: (!passed).then(|| "assertion failed".to_string()),
            trace: Vec::new(),
            output: Vec::new(),
            millis: 0.5,
        };
        let report = TestReport {
            results: vec![result(&t.cases[0], true), result(&t.cases[1], false)],
            passed: 1,
            failed: 1,
            ..TestReport::default()
        };
        t.absorb(report, &TestSelection::default());
        assert_eq!(t.status(&t.cases[0].clone()), Some(true));
        assert_eq!(t.status(&t.cases[1].clone()), Some(false));
        assert_eq!(t.status(&t.cases[2].clone()), None);
        assert_eq!(
            t.selected,
            Some(("scripts/a.spk".to_string(), "two".to_string()))
        );
        assert_eq!(t.summary.as_deref(), Some("1 passed, 1 failed"));
        // Running one test again keeps the others' results.
        let again = TestReport {
            results: vec![result(&t.cases[1], true)],
            passed: 1,
            ..TestReport::default()
        };
        let one = TestSelection {
            path: Some("scripts/a.spk".into()),
            name: Some("two".into()),
            filter: None,
        };
        t.absorb(again, &one);
        assert_eq!(t.status(&t.cases[0].clone()), Some(true));
        assert_eq!(t.status(&t.cases[1].clone()), Some(true));
    }

    #[test]
    fn the_runner_is_in_menus_and_runs_the_projects_tests() {
        let mut h = Harness::new();
        std::fs::create_dir_all(h.core.project_dir.join("scripts")).unwrap();
        std::fs::write(
            h.core.project_dir.join("scripts/sum.spk"),
            "fn sum(a: int, b: int) -> int { return a + b }\ntest \"sums\" {\n    assert_eq(sum(2, 2), 4)\n}\ntest \"wrong\" {\n    assert_eq(sum(2, 2), 5)\n}\n",
        )
        .unwrap();
        for c in [
            Command::ShowTests,
            Command::RunAllTests,
            Command::RunScriptTests,
        ] {
            assert!(!c.label().is_empty());
        }
        assert!(
            Command::ShowTests
                .keywords()
                .iter()
                .any(|k| k.contains("unit test"))
        );
        let ctx = h.ctx.clone();
        commands::run(Command::RunAllTests, &ctx, &mut h.core, &mut h.ui);
        assert_eq!(h.ui.tests.cases.len(), 2);
        assert_eq!(h.ui.tests.summary.as_deref(), Some("1 passed, 1 failed"));
        assert_eq!(
            h.ui.tests.selected,
            Some(("scripts/sum.spk".to_string(), "wrong".to_string()))
        );
        h.idle();
        h.idle();
        assert!(h.ui.has_tab(&Tab::Tests));
        assert_eq!(h.ui.tests.cases.len(), 2, "the panel lists them");
    }
}
