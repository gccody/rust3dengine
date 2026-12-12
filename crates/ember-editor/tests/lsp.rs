//! The Spark language server driven like an editor drives it: the real
//! `ember-editor lsp` process, JSON-RPC over its stdin/stdout.

use std::io::{BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use ember_editor::lsp::text::path_to_uri;
use ember_editor::lsp::{Incoming, read_message, write_message};
use serde_json::{Value, json};

const UTIL: &str = "// Doubles a number.\nfn twice(x: int) -> int {\n    return x * 2\n}\n";
const MAIN: &str =
    "import \"scripts/util.spk\"\n\nfn on_start() {\n    let a = util.twice(2)\n    print(a)\n}\n";
const OTHER: &str =
    "import \"scripts/util.spk\"\n\nfn on_update(dt: float) {\n    print(util.twice(1))\n}\n";

/// Long enough for a debug build on a busy machine; only reached when
/// something is broken.
const TIMEOUT: Duration = Duration::from_secs(60);

struct Client {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<Value>,
    next: i64,
    /// Notifications received while waiting for responses.
    notes: Vec<Value>,
    dir: tempfile::TempDir,
}

impl Client {
    fn start() -> Self {
        Self::start_with(&[
            ("scripts/util.spk", UTIL),
            ("scripts/main.spk", MAIN),
            ("scripts/other.spk", OTHER),
        ])
    }

    fn start_with(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        ember_runtime::core::project::create_project(dir.path(), "Lsp Test").unwrap();
        for (p, t) in files {
            let path = dir.path().join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, t).unwrap();
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_ember-editor"))
            .args(["lsp", "--stdio"])
            .env("RUST_LOG", "warn")
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path().join(".config"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            while let Ok(Some(Incoming::Message(m))) = read_message(&mut r) {
                if tx.send(m).is_err() {
                    break;
                }
            }
        });
        let mut c = Self {
            child,
            stdin,
            rx,
            next: 1,
            notes: Vec::new(),
            dir,
        };
        let init = c.request(
            "initialize",
            json!({
                "processId": null,
                "rootUri": path_to_uri(c.dir.path()),
                "capabilities": {"textDocument": {"completion": {"completionItem": {"snippetSupport": true}}}},
            }),
        );
        assert_eq!(init["capabilities"]["positionEncoding"], "utf-16");
        assert_eq!(
            init["capabilities"]["renameProvider"]["prepareProvider"],
            true
        );
        c.notify("initialized", json!({}));
        c
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn uri(&self, rel: &str) -> String {
        path_to_uri(&self.path(rel))
    }

    fn send(&mut self, v: &Value) {
        write_message(&mut self.stdin, v).unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    /// The whole response (`result` or `error`).
    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let m = self.rx.recv_timeout(TIMEOUT).expect("no response");
            if m["id"] == id && m.get("method").is_none() {
                return m;
            }
            self.notes.push(m);
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let r = self.call(method, params);
        assert!(r.get("error").is_none(), "{method}: {r}");
        r["result"].clone()
    }

    fn open(&mut self, rel: &str, text: &str) {
        let uri = self.uri(rel);
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": "spark", "version": 1, "text": text}}),
        );
    }

    /// Waits for diagnostics of `rel` that satisfy `ok`.
    fn diagnostics(&mut self, rel: &str, ok: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let uri = self.uri(rel);
        let matches = |m: &Value| {
            m["method"] == "textDocument/publishDiagnostics" && m["params"]["uri"] == uri.as_str()
        };
        let mut last = None;
        for m in std::mem::take(&mut self.notes) {
            if matches(&m) {
                last = Some(m["params"]["diagnostics"].as_array().unwrap().clone());
            }
        }
        if let Some(d) = last
            && ok(&d)
        {
            return d;
        }
        loop {
            let m = self
                .rx
                .recv_timeout(TIMEOUT)
                .unwrap_or_else(|_| panic!("no matching diagnostics for {rel}"));
            if matches(&m) {
                let d = m["params"]["diagnostics"].as_array().unwrap().clone();
                if ok(&d) {
                    return d;
                }
            }
        }
    }

    fn pos(&self, text: &str, needle: &str, nth: usize, delta: usize) -> Value {
        let at = text.match_indices(needle).nth(nth).unwrap().0 + delta;
        let before = &text[..at];
        let line = before.matches('\n').count();
        let col = before.len() - before.rfind('\n').map_or(0, |i| i + 1);
        json!({"line": line, "character": col})
    }

    fn at(&self, rel: &str, text: &str, needle: &str, nth: usize, delta: usize) -> Value {
        json!({"textDocument": {"uri": self.uri(rel)}, "position": self.pos(text, needle, nth, delta)})
    }

    fn finish(mut self) {
        self.request("shutdown", Value::Null);
        self.notify("exit", Value::Null);
        let status = self.child.wait().unwrap();
        assert!(status.success(), "{status}");
    }
}

fn apply(text: &str, edits: &[Value]) -> String {
    // Apply from the end so earlier ranges stay valid (ASCII test text).
    let offset = |p: &Value| {
        let line = p["line"].as_u64().unwrap() as usize;
        let col = p["character"].as_u64().unwrap() as usize;
        text.split_inclusive('\n')
            .take(line)
            .map(str::len)
            .sum::<usize>()
            + col
    };
    let mut e: Vec<(usize, usize, String)> = edits
        .iter()
        .map(|e| {
            (
                offset(&e["range"]["start"]),
                offset(&e["range"]["end"]),
                e["newText"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    e.sort_by_key(|x| std::cmp::Reverse(x.0));
    let mut out = text.to_string();
    for (a, b, t) in e {
        out.replace_range(a..b, &t);
    }
    out
}

#[test]
fn diagnostics_follow_typing_and_quick_fixes_repair_them() {
    let mut c = Client::start();
    let broken = MAIN.replace("util.twice(2)", "util.twise(2)");
    c.open("scripts/main.spk", &broken);
    let d = c.diagnostics("scripts/main.spk", |d| !d.is_empty());
    let err = d.iter().find(|d| d["severity"] == 1).expect("an error");
    assert!(err["message"].as_str().unwrap().contains("twise"), "{err}");
    assert_eq!(err["range"]["start"]["line"], 3);

    let actions = c.request(
        "textDocument/codeAction",
        json!({"textDocument": {"uri": c.uri("scripts/main.spk")}, "range": err["range"], "context": {"diagnostics": [err]}}),
    );
    let fix = actions
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["title"] == "Change to `twice`")
        .unwrap_or_else(|| panic!("{actions}"));
    assert_eq!(fix["kind"], "quickfix");
    let edits = fix["edit"]["changes"][c.uri("scripts/main.spk")]
        .as_array()
        .unwrap()
        .clone();
    let fixed = apply(&broken, &edits);
    assert_eq!(fixed, MAIN);

    // Typing the fix (an incremental change) clears the error.
    let edit = &edits[0];
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": c.uri("scripts/main.spk"), "version": 2},
               "contentChanges": [{"range": edit["range"], "text": edit["newText"]}]}),
    );
    c.diagnostics("scripts/main.spk", |d| d.iter().all(|d| d["severity"] != 1));

    // An unused variable is faded, with a "remove" fix.
    let unused = MAIN.replace("    print(a)\n", "    let b = 3\n    print(a)\n");
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": c.uri("scripts/main.spk"), "version": 3},
               "contentChanges": [{"text": unused}]}),
    );
    let d = c.diagnostics("scripts/main.spk", |d| !d.is_empty());
    let w = &d[0];
    assert_eq!(w["severity"], 2);
    assert_eq!(w["tags"], json!([1]));
    let actions = c.request(
        "textDocument/codeAction",
        json!({"textDocument": {"uri": c.uri("scripts/main.spk")}, "range": w["range"], "context": {"diagnostics": [w]}}),
    );
    let remove = actions
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["title"] == "Remove the unused statement")
        .unwrap_or_else(|| panic!("{actions}"));
    let edits = remove["edit"]["changes"][c.uri("scripts/main.spk")]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(apply(&unused, &edits), MAIN);
    c.finish();
}

#[test]
fn completion_hover_and_signature_help_know_the_engine_and_the_project() {
    let mut c = Client::start();
    let text = "import \"scripts/util.spk\"\n\nfn on_update(dt: float) {\n    util.\n    self.\n    world.\n    pri\n    util.twice(\n    audio.play(\"a.wav\")\n}\n";
    c.open("scripts/main.spk", text);
    // Completes at the end of `needle` (its last line break excluded).
    let items = |c: &mut Client, needle: &str| -> Vec<Value> {
        let p = c.at("scripts/main.spk", text, needle, 0, needle.trim_end().len());
        let r = c.request("textDocument/completion", p);
        r["items"].as_array().unwrap().clone()
    };
    let util = items(&mut c, "util.\n");
    let twice = util.iter().find(|i| i["label"] == "twice").expect("twice");
    assert_eq!(twice["kind"], 3);
    assert_eq!(twice["textEdit"]["newText"], "twice($1)$0");
    assert_eq!(twice["insertTextFormat"], 2);

    let own = items(&mut c, "self.\n");
    let pos = own
        .iter()
        .find(|i| i["label"] == "position")
        .expect("position");
    assert_eq!(pos["kind"], 10);
    assert!(
        own.iter()
            .any(|i| i["label"] == "look_at" && i["kind"] == 2),
        "{own:?}"
    );
    let world = items(&mut c, "world.\n");
    let find = world.iter().find(|i| i["label"] == "find").expect("find");
    assert!(
        find["documentation"]["value"]
            .as_str()
            .is_some_and(|d| !d.is_empty()),
        "{find}"
    );

    let words = items(&mut c, "pri\n");
    assert!(words.iter().any(|i| i["label"] == "print"), "{words:?}");

    // Hover: a script function with its doc comment, an engine function
    // with the API reference's description.
    let text = "import \"scripts/util.spk\"\n\nfn on_update(dt: float) {\n    audio.play(\"a.wav\")\n    print(util.twice(3))\n}\n";
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": c.uri("scripts/main.spk"), "version": 2},
               "contentChanges": [{"text": text}]}),
    );
    let h = c.request(
        "textDocument/hover",
        c.at("scripts/main.spk", text, "twice", 0, 1),
    );
    let v = h["contents"]["value"].as_str().unwrap();
    assert!(v.contains("fn twice(x: int) -> int"), "{v}");
    assert!(v.contains("Doubles a number."), "{v}");
    assert!(v.contains("scripts/util.spk"), "{v}");
    let h = c.request(
        "textDocument/hover",
        c.at("scripts/main.spk", text, "play", 0, 1),
    );
    let v = h["contents"]["value"].as_str().unwrap();
    assert!(v.contains("audio.play"), "{v}");
    assert!(v.contains("engine function"), "{v}");

    let sig = c.request(
        "textDocument/signatureHelp",
        c.at("scripts/main.spk", text, "twice(", 0, 6),
    );
    assert_eq!(sig["signatures"][0]["label"], "twice(x: int) -> int");
    assert_eq!(
        sig["signatures"][0]["parameters"][0]["label"],
        json!([6, 12])
    );
    assert_eq!(sig["activeParameter"], 0);

    let none = c.request(
        "textDocument/hover",
        c.at("scripts/main.spk", text, "fn", 0, 0),
    );
    assert!(none.is_null());
    c.finish();
}

#[test]
fn navigation_and_rename_span_the_project() {
    let mut c = Client::start();
    c.open("scripts/main.spk", MAIN);
    // Definition: into the imported module.
    let def = c.request(
        "textDocument/definition",
        c.at("scripts/main.spk", MAIN, "twice", 0, 2),
    );
    assert_eq!(def["uri"], c.uri("scripts/util.spk"));
    assert_eq!(def["range"]["start"], json!({"line": 1, "character": 3}));

    // References: the declaration and the calls in both scripts.
    let refs = c.request(
        "textDocument/references",
        json!({"textDocument": {"uri": c.uri("scripts/main.spk")},
               "position": c.pos(MAIN, "twice", 0, 0),
               "context": {"includeDeclaration": true}}),
    );
    let mut files: Vec<String> = refs
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            r["uri"]
                .as_str()
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap()
                .to_string()
        })
        .collect();
    files.sort();
    assert_eq!(files, ["main.spk", "other.spk", "util.spk"]);

    let hl = c.request(
        "textDocument/documentHighlight",
        c.at("scripts/main.spk", MAIN, "a = ", 0, 0),
    );
    assert_eq!(hl.as_array().unwrap().len(), 2, "{hl}");

    // Engine names cannot be renamed.
    let r = c.call(
        "textDocument/prepareRename",
        c.at("scripts/main.spk", MAIN, "print", 0, 1),
    );
    assert!(
        r["error"]["message"]
            .as_str()
            .unwrap()
            .contains("engine API"),
        "{r}"
    );
    let prep = c.request(
        "textDocument/prepareRename",
        c.at("scripts/main.spk", MAIN, "twice", 0, 1),
    );
    assert_eq!(prep["placeholder"], "twice");

    // Rename across files: only the occurrences of the symbol change.
    let mut params = c.at("scripts/main.spk", MAIN, "twice", 0, 1);
    params["newName"] = json!("double");
    let edit = c.request("textDocument/rename", params);
    let changes = edit["changes"].as_object().unwrap();
    assert_eq!(changes.len(), 3);
    let util = apply(
        UTIL,
        changes[&c.uri("scripts/util.spk")].as_array().unwrap(),
    );
    assert!(util.contains("fn double(x: int)"));
    let main = apply(
        MAIN,
        changes[&c.uri("scripts/main.spk")].as_array().unwrap(),
    );
    assert!(main.contains("util.double(2)"));

    // A rename that would not compile is refused.
    let mut clash = c.at("scripts/main.spk", MAIN, "a = ", 0, 0);
    clash["newName"] = json!("fn");
    assert!(c.call("textDocument/rename", clash).get("error").is_some());

    let syms = c.request(
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": c.uri("scripts/main.spk")}}),
    );
    let names: Vec<&str> = syms
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["util", "on_start"]);
    let ws = c.request("workspace/symbol", json!({"query": "twi"}));
    assert!(
        ws.as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "twice" && s["location"]["uri"] == c.uri("scripts/util.spk")),
        "{ws}"
    );
    c.finish();
}

const HEALTH: &str = "signal died(by: entity)\npub fn take_hit(by: entity) {\n    died.emit(by)\n}\nfn broken() {\n    let x: int = \"not an int\"\n}\n";
const GRUNT: &str = "import \"scripts/health.spk\"\nfn on_start() {\n    let h = self.script(health)\n    h.take_hit(self)\n}\n";
const PLATE: &str = "signal pressed(by: entity)\n";
const GATE: &str = "#![enable(implicit_some)]\n(\n  version: 1,\n  root: 1,\n  entities: [\n    (id: 1, name: \"Gate\"),\n    (id: 2, name: \"Plate\", parent: 1, script: (path: \"scripts/plate.spk\", connections: [(signal: \"pressed\", target: 3, function: \"take_hit\")])),\n    (id: 3, name: \"Guard\", parent: 1, script: (path: \"scripts/health.spk\")),\n  ],\n)\n";

#[test]
fn references_and_rename_reach_script_handles_and_signal_connections() {
    let mut c = Client::start_with(&[
        ("scripts/health.spk", HEALTH),
        ("scripts/grunt.spk", GRUNT),
        ("scripts/plate.spk", PLATE),
        ("prefabs/gate.prefab.ron", GATE),
    ]);
    c.open("scripts/health.spk", HEALTH);
    let refs = c.request(
        "textDocument/references",
        json!({"textDocument": {"uri": c.uri("scripts/health.spk")},
               "position": c.pos(HEALTH, "take_hit", 0, 1),
               "context": {"includeDeclaration": false}}),
    );
    let mut files: Vec<String> = refs
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            r["uri"]
                .as_str()
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap()
                .to_string()
        })
        .collect();
    files.sort();
    assert_eq!(files, ["gate.prefab.ron", "grunt.spk"], "{refs}");
    let gate = refs
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["uri"] == c.uri("prefabs/gate.prefab.ron"))
        .unwrap();
    assert_eq!(gate["range"]["start"]["line"], 6, "{gate}");

    // Member completion on a handle lists its public members.
    c.open("scripts/grunt.spk", GRUNT);
    let items = c.request(
        "textDocument/completion",
        c.at("scripts/grunt.spk", GRUNT, "take_hit", 0, 0),
    );
    let labels: Vec<&str> = items["items"]
        .as_array()
        .or(items.as_array())
        .unwrap()
        .iter()
        .map(|i| i["label"].as_str().unwrap())
        .collect();
    assert!(
        labels.contains(&"take_hit") && labels.contains(&"died"),
        "{labels:?}"
    );

    // The file has an unrelated error: the rename still goes ahead, and
    // reaches the handle call and the prefab's connection.
    let mut params = c.at("scripts/health.spk", HEALTH, "take_hit", 0, 1);
    params["newName"] = json!("hurt");
    let edit = c.request("textDocument/rename", params);
    let changes = edit["changes"].as_object().unwrap();
    let grunt = apply(
        GRUNT,
        changes[&c.uri("scripts/grunt.spk")].as_array().unwrap(),
    );
    assert!(grunt.contains("h.hurt(self)"), "{grunt}");
    let gate = apply(
        GATE,
        changes[&c.uri("prefabs/gate.prefab.ron")]
            .as_array()
            .unwrap(),
    );
    assert!(gate.contains("function: \"hurt\""), "{gate}");
    assert!(!gate.contains("take_hit"), "{gate}");

    // A rename that introduces an error says why, first.
    let mut clash = c.at("scripts/health.spk", HEALTH, "take_hit", 0, 1);
    clash["newName"] = json!("broken");
    let r = c.call("textDocument/rename", clash);
    let msg = r["error"]["message"].as_str().unwrap();
    assert!(
        msg.starts_with("Cannot rename `take_hit` to `broken`: scripts/health.spk:"),
        "{msg}"
    );
    c.finish();
}

#[test]
fn unsaved_modules_and_disk_changes_are_seen() {
    let mut c = Client::start();
    let main = MAIN.replace("util.twice(2)", "util.thrice(2)");
    c.open("scripts/main.spk", &main);
    c.diagnostics("scripts/main.spk", |d| d.iter().any(|d| d["severity"] == 1));
    // The module, edited but not saved, gains the function.
    let util = format!("{UTIL}fn thrice(x: int) -> int {{\n    return x * 3\n}}\n");
    c.open("scripts/util.spk", &util);
    c.diagnostics("scripts/main.spk", |d| d.is_empty());
    // Closing it without saving brings the error back.
    c.notify(
        "textDocument/didClose",
        json!({"textDocument": {"uri": c.uri("scripts/util.spk")}}),
    );
    c.diagnostics("scripts/main.spk", |d| !d.is_empty());
    // Another program writes the module: the error goes away.
    std::fs::write(c.path("scripts/util.spk"), &util).unwrap();
    c.diagnostics("scripts/main.spk", |d| d.is_empty());
    c.finish();
}

#[test]
fn formatting_and_protocol_errors() {
    let mut c = Client::start();
    let messy = "fn on_start() {\n  if true {\nprint(\"x\")   \n }\n\n\n}\n";
    c.open("scripts/main.spk", messy);
    let edits = c.request(
        "textDocument/formatting",
        json!({"textDocument": {"uri": c.uri("scripts/main.spk")}, "options": {"tabSize": 4, "insertSpaces": true}}),
    );
    assert_eq!(
        apply(messy, edits.as_array().unwrap()),
        "fn on_start() {\n    if true {\n        print(\"x\")\n    }\n}\n"
    );
    let r = c.call("textDocument/notAThing", json!({}));
    assert_eq!(r["error"]["code"], -32601);
    // Malformed JSON gets a parse error, and the server keeps going.
    c.stdin
        .write_all(b"Content-Length: 5\r\n\r\n{nope")
        .unwrap();
    let hover = c.call(
        "textDocument/hover",
        json!({"textDocument": {"uri": c.uri("scripts/none.spk")}, "position": {"line": 0, "character": 0}}),
    );
    assert!(
        hover["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not open")
    );
    assert!(c.notes.iter().any(|m| m["error"]["code"] == -32700));
    c.finish();
}

#[test]
fn requests_before_initialize_are_refused_and_utf8_is_negotiated() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ember-editor"))
        .arg("lsp")
        .env("RUST_LOG", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |id: i64, method: &str, params: Value| -> Value {
        write_message(
            &mut stdin,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )
        .unwrap();
        match read_message(&mut out).unwrap() {
            Some(Incoming::Message(m)) => m,
            other => panic!("{other:?}"),
        }
    };
    let early = ask(1, "textDocument/hover", json!({}));
    assert_eq!(early["error"]["code"], -32002);
    let init = ask(
        2,
        "initialize",
        json!({"capabilities": {"general": {"positionEncodings": ["utf-8", "utf-16"]}}}),
    );
    assert_eq!(init["result"]["capabilities"]["positionEncoding"], "utf-8");
    drop(stdin);
    // The stream ended without `shutdown`: exit code 1.
    let status = child.wait().unwrap();
    assert!(!status.success());
}
