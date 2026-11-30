//! `ember-ctl`: command-line client for a running Ember editor.
//!
//! ```text
//! ember-ctl [--project <dir>] <method> [params-json]
//! ember-ctl entity.list
//! ember-ctl entity.create '{"name": "Ball", "components": {"mesh_renderer": {"mesh": {"Primitive": "Sphere"}}}}'
//! ember-ctl play.step '{"frames": 60}'
//! ember-ctl script.write '{"path": "scripts/player.spk"}' --file source=player.spk
//! ember-ctl methods            # list every method
//! ```
//!
//! The port and token are read from `<project>/.ember/editor.json`, written
//! by the editor when it starts (`--project` defaults to the current
//! directory). Results are printed as pretty JSON on stdout; errors go to
//! stderr with exit code 1 (2 for usage errors).

// A command-line client's job is to print results to stdout.
#![allow(clippy::print_stdout)]

use std::path::PathBuf;
use std::process::ExitCode;

use ember_editor::host::session_file;
use ember_editor::rpc::{RpcClient, SessionInfo};
use serde_json::Value;

const USAGE: &str = "usage: ember-ctl [--project <dir>] [--port <port> --token <token>] <method> [params-json] [--file <param>=<path>]...\n       ember-ctl methods\n\n--file loads a file's text into a string parameter (e.g. --file source=player.spk).";

fn run() -> Result<Value, (u8, String)> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut project = PathBuf::from(".");
    let mut port: Option<u16> = None;
    let mut token: Option<String> = None;
    let mut positional = Vec::new();
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    while !args.is_empty() {
        let a = args.remove(0);
        match a.as_str() {
            "--project" | "-p" => {
                project = PathBuf::from(args.first().cloned().ok_or((2, USAGE.to_string()))?);
                args.remove(0);
            }
            "--port" => {
                let v = args.first().cloned().ok_or((2, USAGE.to_string()))?;
                args.remove(0);
                port = Some(v.parse().map_err(|_| (2, format!("invalid port `{v}`")))?);
            }
            "--token" => {
                token = Some(args.first().cloned().ok_or((2, USAGE.to_string()))?);
                args.remove(0);
            }
            "--file" | "-f" => {
                let v = args.first().cloned().ok_or((2, USAGE.to_string()))?;
                args.remove(0);
                let (key, path) = v
                    .split_once('=')
                    .ok_or((2, format!("--file expects <param>=<path>, got `{v}`")))?;
                files.push((key.to_string(), PathBuf::from(path)));
            }
            "--help" | "-h" => return Err((0, USAGE.to_string())),
            _ => positional.push(a),
        }
    }
    let Some(method) = positional.first().cloned() else {
        return Err((2, USAGE.to_string()));
    };
    let method = if method == "methods" {
        "rpc.methods".to_string()
    } else {
        method
    };
    let mut params: Value = match positional.get(1) {
        Some(text) => serde_json::from_str(text)
            .map_err(|e| (2, format!("params are not valid JSON: {e}")))?,
        None => Value::Object(Default::default()),
    };
    for (key, path) in files {
        let text =
            std::fs::read_to_string(&path).map_err(|e| (1, format!("{}: {e}", path.display())))?;
        match params.as_object_mut() {
            Some(obj) => {
                obj.insert(key, Value::String(text));
            }
            None => return Err((2, "--file requires object params".to_string())),
        }
    }

    let (port, token) = match port {
        Some(p) => (p, token.unwrap_or_default()),
        None => {
            let path = session_file(&project);
            let text = std::fs::read_to_string(&path).map_err(|e| {
                (
                    1,
                    format!(
                        "cannot read {} ({e}); is the editor running for this project?",
                        path.display()
                    ),
                )
            })?;
            let info: SessionInfo =
                serde_json::from_str(&text).map_err(|e| (1, format!("{}: {e}", path.display())))?;
            (info.port, token.unwrap_or(info.token))
        }
    };
    let mut client = RpcClient::connect(port)
        .map_err(|e| (1, format!("cannot connect to 127.0.0.1:{port}: {e}")))?;
    if !token.is_empty() {
        client
            .call("session.auth", serde_json::json!({"token": token}))
            .map_err(|e| (1, e.to_string()))?
            .map_err(|e| (1, format!("authentication failed: {e}")))?;
    }
    let result = client
        .call(&method, params)
        .map_err(|e| (1, e.to_string()))?;
    result.map_err(|e| {
        let mut msg = format!("error {}: {}", e.code, e.message);
        if let Some(data) = e.data {
            msg.push('\n');
            msg.push_str(&serde_json::to_string_pretty(&data).unwrap_or_default());
        }
        (1, msg)
    })
}

fn main() -> ExitCode {
    match run() {
        Ok(v) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string())
            );
            ExitCode::SUCCESS
        }
        Err((0, msg)) => {
            println!("{msg}");
            ExitCode::SUCCESS
        }
        Err((code, msg)) => {
            eprintln!("{msg}");
            ExitCode::from(code)
        }
    }
}
