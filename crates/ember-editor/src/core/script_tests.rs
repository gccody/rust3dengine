//! Running the project's Spark tests (`test "name" { ... }` blocks, see
//! [`ember_runtime::testing`]) from the editor: the Test Runner panel,
//! `ember-editor test` and the `test.*` RPC methods share these calls.
//!
//! Tests run against the files on disk (what a game would load), each in
//! a fresh, empty game of its own, so they never touch the open scene or a
//! running play session.

use std::sync::Arc;

use ember_runtime::core::assets::AssetSource;
use ember_runtime::testing::{self, TestCase, TestReport, TestSelection};

use super::EditorCore;

impl EditorCore {
    /// Every test of the project's game scripts, by path then line.
    #[must_use]
    pub fn list_script_tests(&self) -> Vec<TestCase> {
        testing::discover(self.assets.as_ref())
    }

    /// Runs the selected tests and returns their results (the console
    /// gets a summary line).
    pub fn run_script_tests(&mut self, selection: &TestSelection) -> TestReport {
        let assets: Arc<dyn AssetSource> = self.assets.clone();
        let report = testing::run_tests(assets, &self.manifest.simulation, selection);
        let summary = format!("tests: {}", report.summary());
        if report.ok() {
            self.log.info("tests", summary);
        } else {
            self.log.warn("tests", summary);
        }
        report
    }
}
