//! JSON-RPC methods of the Spark test runner (`test.*`): list the
//! project's `test "name" { ... }` blocks and run all of them, one file's
//! or one (see [`ember_runtime::testing`]). The Test Runner panel and
//! `ember-editor test` make the same calls.

use ember_runtime::testing::TestSelection;
use serde_json::{Value, json};

use super::methods::{MethodDoc, param};
use super::server::RpcError;
use crate::core::EditorCore;

/// The test methods, in documentation order.
pub const METHODS: &[MethodDoc] = &[
    MethodDoc {
        name: "test.list",
        params: "",
        doc: "The tests of the project's game scripts (`test \"name\" { }` blocks, outside editor/ and addons/): {tests: [{path, name, line}]}, by path then line.",
    },
    MethodDoc {
        name: "test.run",
        params: "path?: string, name?: string, filter?: string",
        doc: "Run tests: all of them, one file's (`path`), one (`path` and `name`) or those whose name or path contains `filter`. Each runs in a fresh empty game of its own against the files on disk. Returns {ok, summary, passed, failed, results: [{path, name, line, passed, message, trace: [{path, line, col, function}], output, millis}], errors: [{path, message, line}]} (errors: files whose tests did not compile).",
    },
];

fn opt_str(p: &Value, name: &str) -> Result<Option<String>, RpcError> {
    match param(p, name) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .map(|s| Some(s.to_string()))
            .ok_or_else(|| RpcError::invalid_params(format!("`{name}` must be a string"))),
    }
}

/// Handles a `test.*` method, or returns `None` for other methods.
pub fn dispatch(core: &mut EditorCore, method: &str, p: &Value) -> Option<Result<Value, RpcError>> {
    let result = match method {
        "test.list" => Ok(json!({"tests": core.list_script_tests()})),
        "test.run" => (|| {
            let selection = TestSelection {
                path: opt_str(p, "path")?,
                name: opt_str(p, "name")?,
                filter: opt_str(p, "filter")?,
            };
            if selection.name.is_some() && selection.path.is_none() {
                return Err(RpcError::invalid_params(
                    "`name` needs `path` (or use `filter` to match names in every file)",
                ));
            }
            let report = core.run_script_tests(&selection);
            let mut out = serde_json::to_value(&report)
                .map_err(|e| RpcError::app(format!("cannot encode the report: {e}")))?;
            if let Value::Object(map) = &mut out {
                map.insert("ok".into(), json!(report.ok()));
                map.insert("summary".into(), json!(report.summary()));
            }
            Ok(out)
        })(),
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rpc(core: &mut EditorCore, method: &str, params: Value) -> Result<Value, RpcError> {
        dispatch(core, method, &params).expect("test method")
    }

    #[test]
    fn tests_are_listed_and_run_with_failures_located() {
        let dir = tempfile::tempdir().unwrap();
        let scripts = dir.path().join("scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(
            scripts.join("score.spk"),
            "\
export var score: int = 0
fn add(n: int) {
    score += n
}
test \"adding counts up\" {
    add(2)
    add(3)
    assert_eq(score, 5)
}
test \"a wrong expectation\" {
    add(1)
    assert_eq(score, 2, \"one coin\")
}
",
        )
        .unwrap();
        std::fs::write(scripts.join("plain.spk"), "fn f() { }\n").unwrap();
        let mut core = EditorCore::open(dir.path(), true).unwrap();
        core.set_audio_enabled(false);
        let list = rpc(&mut core, "test.list", json!({})).unwrap();
        assert_eq!(
            list["tests"],
            json!([
                {"path": "scripts/score.spk", "name": "adding counts up", "line": 5},
                {"path": "scripts/score.spk", "name": "a wrong expectation", "line": 10},
            ])
        );
        let all = rpc(&mut core, "test.run", json!({})).unwrap();
        assert_eq!(
            (all["passed"].clone(), all["failed"].clone()),
            (json!(1), json!(1))
        );
        assert_eq!(all["ok"], false);
        assert_eq!(all["summary"], "1 passed, 1 failed");
        let failed = &all["results"][1];
        assert_eq!(failed["passed"], false);
        assert_eq!(
            failed["message"],
            "assert_eq failed: the values differ: one coin\n  left:  1\n  right: 2"
        );
        assert_eq!(failed["trace"][0]["line"], 12);
        assert_eq!(failed["trace"][0]["path"], "scripts/score.spk");
        // Each test starts from fresh variables: the first test's adds are
        // gone in the second (score 1, not 6).
        let one = rpc(
            &mut core,
            "test.run",
            json!({"path": "scripts/score.spk", "name": "adding counts up"}),
        )
        .unwrap();
        assert_eq!(one["results"].as_array().unwrap().len(), 1);
        assert_eq!(one["ok"], true);
        let filtered = rpc(&mut core, "test.run", json!({"filter": "WRONG"})).unwrap();
        assert_eq!(filtered["results"][0]["name"], "a wrong expectation");
        assert!(rpc(&mut core, "test.run", json!({"name": "x"})).is_err());
        assert!(rpc(&mut core, "test.run", json!({"path": 3})).is_err());
        assert!(
            core.log
                .entries()
                .any(|e| e.message.contains("tests: 1 passed, 1 failed"))
        );
    }
}
