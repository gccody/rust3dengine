//! The Spark language server: Ember's script checking and code navigation
//! in any editor that speaks the Language Server Protocol (VS Code, Neovim,
//! Helix, Zed, JetBrains IDEs, Sublime Text, Emacs).
//!
//! Programmers keep their own code editor, and a script opened there used
//! to be plain text: the diagnostics, completion and navigation existed
//! only inside Ember. This server gives other editors the same answers by
//! running the same code: every request goes through an [`EditorCore`]
//! opened on the script's project (found by walking up to
//! `ember.project.ron`, like the editor), whose type checker knows the
//! engine API, the project's scripts and their `import`s. The documents the
//! client has open stand in for their files (as the editor's unsaved tabs
//! do), so checking a script sees the unsaved edits of the modules it
//! imports.
//!
//! What it offers: diagnostics as you type (with the editor's quick fixes
//! as code actions), completion (keywords, the file's names, members of
//! the receiver's static type, the engine API with signatures and
//! documentation), hover, go to definition (into imported modules), find
//! references, document highlights, rename across the project (refused
//! when the result would not compile), the outline and workspace symbols,
//! signature help and formatting ([`spark::format`]).
//!
//! The server reads JSON-RPC messages from stdin on a thread and handles
//! them one at a time on the caller's thread (the checker is not thread
//! safe). Messages that arrived while one was handled are taken as a
//! batch: a `$/cancelRequest` in the batch cancels its request before it
//! runs, and diagnostics are published once per batch, so fast typing
//! does not queue a check per keystroke. A file watcher per project wakes
//! the loop when scripts change on disk, so diagnostics follow edits made
//! elsewhere (the Ember editor, git). Nothing is ever written to stdout
//! except protocol messages; logs go to stderr.
//!
//! Start it with `ember-editor lsp`; `docs/editor-setup.md` explains each
//! editor's configuration, `editors/vscode/` is the VS Code extension.

pub mod outline;
pub mod text;
pub mod vsix;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;

use ember_runtime::core::assets::normalize_path;
use ember_runtime::core::project::PROJECT_FILE;
use ember_runtime::scripts::{ScriptDiagnostic, ScriptSeverity};
use serde_json::{Value, json};

use crate::core::EditorCore;
use crate::gui::{code_nav, completion, script_diagnostics};
use text::{Encoding, LineIndex, Position, path_to_uri, uri_to_path};

/// Largest message body accepted from the client.
pub const MAX_MESSAGE: usize = 64 << 20;
/// Most symbols a workspace symbol search returns.
const MAX_WORKSPACE_SYMBOLS: usize = 500;

/// Why the server stopped.
#[derive(Debug, thiserror::Error)]
pub enum LspError {
    /// Reading or writing the stream failed.
    #[error("language server I/O: {0}")]
    Io(#[from] std::io::Error),
    /// The client sent something that is not a protocol message.
    #[error("language server protocol: {0}")]
    Protocol(String),
}

/// One message read from the client.
#[derive(Debug)]
pub enum Incoming {
    /// A JSON value.
    Message(Value),
    /// A body that is not JSON (answered with a parse error).
    Malformed(String),
}

/// Reads one `Content-Length`-framed message; `None` at the end of the
/// stream.
///
/// # Errors
/// A read failure, a missing or oversized `Content-Length`.
pub fn read_message(r: &mut impl BufRead) -> Result<Option<Incoming>, LspError> {
    let mut len: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = r.by_ref().take(4096).read_line(&mut line)?;
        if n == 0 {
            return if len.is_none() {
                Ok(None)
            } else {
                Err(LspError::Protocol("stream ended inside a header".into()))
            };
        }
        let l = line.trim_end_matches(['\r', '\n']);
        if l.is_empty() {
            if len.is_some() {
                break;
            }
            continue;
        }
        if let Some((k, v)) = l.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            let n: usize = v
                .trim()
                .parse()
                .map_err(|_| LspError::Protocol(format!("bad Content-Length `{}`", v.trim())))?;
            len = Some(n);
        }
    }
    let len = len.unwrap_or(0);
    if len > MAX_MESSAGE {
        return Err(LspError::Protocol(format!(
            "message of {len} bytes is over the limit ({MAX_MESSAGE})"
        )));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok(Some(match serde_json::from_slice(&body) {
        Ok(v) => Incoming::Message(v),
        Err(e) => Incoming::Malformed(e.to_string()),
    }))
}

/// Writes one framed message.
///
/// # Errors
/// A write failure.
pub fn write_message(w: &mut impl Write, msg: &Value) -> Result<(), LspError> {
    let body = msg.to_string();
    write!(w, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    w.flush()?;
    Ok(())
}

/// Something for the server loop to handle.
#[derive(Debug)]
enum Event {
    Message(Incoming),
    /// Files of the project at this root changed on disk.
    Disk(PathBuf),
    /// The client closed the stream (or it failed).
    End,
}

/// A protocol error answer.
#[derive(Debug)]
struct ResponseError {
    code: i64,
    message: String,
}

const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const PARSE_ERROR: i64 = -32700;
const SERVER_NOT_INITIALIZED: i64 = -32002;
const REQUEST_CANCELLED: i64 = -32800;
const REQUEST_FAILED: i64 = -32803;

fn failed(message: impl Into<String>) -> ResponseError {
    ResponseError {
        code: REQUEST_FAILED,
        message: message.into(),
    }
}

fn bad_params(message: impl Into<String>) -> ResponseError {
    ResponseError {
        code: INVALID_PARAMS,
        message: message.into(),
    }
}

type Answer = Result<Value, ResponseError>;

/// An open document.
#[derive(Debug)]
struct Doc {
    text: String,
    version: i64,
    /// The project folder.
    root: PathBuf,
    /// Project-relative path.
    rel: String,
    /// Diagnostics of `checked_version` (code actions use them).
    diags: Vec<ScriptDiagnostic>,
    checked_version: Option<i64>,
    /// Signature help's fallback index (see `code_nav::signature_at`).
    last_index: Option<Rc<spark::SymbolIndex>>,
}

/// The server state.
struct Server<W: Write> {
    out: W,
    events: mpsc::Sender<Event>,
    encoding: Encoding,
    snippets: bool,
    initialized: bool,
    shutdown: bool,
    projects: BTreeMap<PathBuf, EditorCore>,
    /// Projects that failed to open, with the reason (reported once).
    broken: HashMap<PathBuf, String>,
    docs: BTreeMap<String, Doc>,
    /// Documents whose diagnostics must be published.
    stale: BTreeSet<String>,
    cancelled: HashSet<String>,
}

/// Runs the server on stdin/stdout until the client exits. Returns the
/// process exit code (0 after `shutdown` + `exit`, 1 otherwise).
///
/// # Errors
/// Writing to stdout failed.
pub fn run_stdio() -> Result<i32, LspError> {
    serve(std::io::stdin(), std::io::stdout())
}

/// Runs the server reading from `input` (on a thread) and writing to
/// `output` until the client exits or the input ends. Returns the exit
/// code the process should end with.
///
/// # Errors
/// Writing to `output` failed.
pub fn serve(input: impl Read + Send + 'static, output: impl Write) -> Result<i32, LspError> {
    let (tx, rx) = mpsc::channel();
    let reader_tx = tx.clone();
    std::thread::Builder::new()
        .name("lsp-reader".into())
        .spawn(move || {
            let mut r = BufReader::new(input);
            loop {
                match read_message(&mut r) {
                    Ok(Some(m)) => {
                        if reader_tx.send(Event::Message(m)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        log::error!("{e}");
                        break;
                    }
                }
            }
            let _ = reader_tx.send(Event::End);
        })?;
    let mut server = Server {
        out: output,
        events: tx,
        encoding: Encoding::Utf16,
        snippets: false,
        initialized: false,
        shutdown: false,
        projects: BTreeMap::new(),
        broken: HashMap::new(),
        docs: BTreeMap::new(),
        stale: BTreeSet::new(),
        cancelled: HashSet::new(),
    };
    loop {
        let Ok(first) = rx.recv() else {
            return Ok(1);
        };
        let mut batch: VecDeque<Event> = VecDeque::from([first]);
        while let Ok(e) = rx.try_recv() {
            batch.push_back(e);
        }
        for e in &batch {
            if let Event::Message(Incoming::Message(m)) = e
                && m.get("method").and_then(Value::as_str) == Some("$/cancelRequest")
                && let Some(id) = m.pointer("/params/id")
            {
                server.cancelled.insert(id.to_string());
            }
        }
        for e in batch {
            if let Some(code) = server.handle(e)? {
                return Ok(code);
            }
        }
        server.cancelled.clear();
        server.publish_stale()?;
    }
}

/// The file in the editor's configuration folder (`gui::config_dir`) that
/// names the language server: `{"command": "<ember-editor>", "args":
/// ["lsp"]}`. The Ember editor writes it when it starts, so code editor
/// extensions find the server of the installed editor without any setup.
pub const SERVER_REGISTRATION: &str = "language-server.json";

/// Writes [`SERVER_REGISTRATION`] into `config_dir` naming `exe` (unless it
/// already says so). Returns whether the file was written.
///
/// # Errors
/// Creating the folder or writing the file failed.
pub fn register_server(config_dir: &Path, exe: &Path) -> std::io::Result<bool> {
    let path = config_dir.join(SERVER_REGISTRATION);
    let body = serde_json::to_string_pretty(&json!({
        "command": exe.to_string_lossy(),
        "args": ["lsp"],
        "version": env!("CARGO_PKG_VERSION"),
    }))
    .map_err(std::io::Error::other)?;
    if std::fs::read_to_string(&path).is_ok_and(|old| old == body) {
        return Ok(false);
    }
    std::fs::create_dir_all(config_dir)?;
    ember_runtime::core::fsutil::atomic_write(&path, body.as_bytes())?;
    Ok(true)
}

/// The project folder of a script: the nearest folder above it with an
/// `ember.project.ron`, else the script's own folder.
pub fn project_root(script: &Path) -> Option<PathBuf> {
    let parent = script.parent()?;
    Some(
        parent
            .ancestors()
            .find(|d| d.join(PROJECT_FILE).is_file())
            .unwrap_or(parent)
            .to_path_buf(),
    )
}

/// `path` relative to `root` with `/` separators, if inside it.
fn relative(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    normalize_path(&parts.join("/")).ok()
}

fn severity(d: &ScriptDiagnostic) -> u32 {
    match d.severity {
        ScriptSeverity::Error => 1,
        ScriptSeverity::Warning => 2,
    }
}

/// LSP `CompletionItemKind` numbers.
mod item_kind {
    pub const METHOD: u32 = 2;
    pub const FUNCTION: u32 = 3;
    pub const FIELD: u32 = 5;
    pub const VARIABLE: u32 = 6;
    pub const CLASS: u32 = 7;
    pub const MODULE: u32 = 9;
    pub const PROPERTY: u32 = 10;
    pub const KEYWORD: u32 = 14;
    pub const SNIPPET: u32 = 15;
    pub const ENUM_MEMBER: u32 = 20;
    pub const CONSTANT: u32 = 21;
    pub const STRUCT: u32 = 22;
    pub const EVENT: u32 = 23;
}

impl<W: Write> Server<W> {
    fn send(&mut self, msg: &Value) -> Result<(), LspError> {
        write_message(&mut self.out, msg)
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), LspError> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    fn show_message(&mut self, kind: u32, message: &str) -> Result<(), LspError> {
        self.notify(
            "window/showMessage",
            json!({"type": kind, "message": message}),
        )
    }

    /// Handles one event; `Some(code)` when the server must exit.
    fn handle(&mut self, e: Event) -> Result<Option<i32>, LspError> {
        match e {
            Event::End => Ok(Some(i32::from(!self.shutdown))),
            Event::Disk(root) => {
                self.disk_changed(&root);
                Ok(None)
            }
            Event::Message(Incoming::Malformed(why)) => {
                self.send(&json!({"jsonrpc": "2.0", "id": null,
                    "error": {"code": PARSE_ERROR, "message": why}}))?;
                Ok(None)
            }
            Event::Message(Incoming::Message(m)) => self.message(m),
        }
    }

    fn message(&mut self, m: Value) -> Result<Option<i32>, LspError> {
        let method = m.get("method").and_then(Value::as_str).map(str::to_string);
        let id = m.get("id").cloned();
        let params = m.get("params").cloned().unwrap_or(Value::Null);
        let Some(method) = method else {
            // A response to something we never send, or garbage.
            if let Some(id) = id
                && m.get("result").is_none()
                && m.get("error").is_none()
            {
                self.send(&json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": INVALID_REQUEST, "message": "no method"}}))?;
            }
            return Ok(None);
        };
        let Some(id) = id else {
            return self.notification(&method, &params);
        };
        let answer = if self.cancelled.contains(&id.to_string()) {
            Err(ResponseError {
                code: REQUEST_CANCELLED,
                message: "cancelled".into(),
            })
        } else if method != "initialize" && !self.initialized {
            Err(ResponseError {
                code: SERVER_NOT_INITIALIZED,
                message: "the server is not initialized".into(),
            })
        } else if self.shutdown && method != "shutdown" {
            Err(ResponseError {
                code: INVALID_REQUEST,
                message: "the server is shutting down".into(),
            })
        } else {
            let run = std::panic::AssertUnwindSafe(|| self.request(&method, &params));
            match std::panic::catch_unwind(run) {
                Ok(a) => a,
                Err(_) => Err(ResponseError {
                    code: INTERNAL_ERROR,
                    message: format!("internal error while answering {method}"),
                }),
            }
        };
        let msg = match answer {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(e) => json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": e.code, "message": e.message}}),
        };
        self.send(&msg)?;
        Ok(None)
    }

    fn notification(&mut self, method: &str, p: &Value) -> Result<Option<i32>, LspError> {
        match method {
            "exit" => return Ok(Some(i32::from(!self.shutdown))),
            "textDocument/didOpen" => {
                let td = &p["textDocument"];
                if let (Some(uri), Some(text)) = (td["uri"].as_str(), td["text"].as_str()) {
                    self.open(uri, text.to_string(), td["version"].as_i64().unwrap_or(0))?;
                }
            }
            "textDocument/didChange" => {
                let uri = p["textDocument"]["uri"].as_str().unwrap_or_default();
                let version = p["textDocument"]["version"].as_i64();
                let encoding = self.encoding;
                if let Some(doc) = self.docs.get_mut(uri) {
                    for c in p["contentChanges"].as_array().into_iter().flatten() {
                        let Some(new) = c["text"].as_str() else {
                            continue;
                        };
                        match c.get("range") {
                            Some(r) if !r.is_null() => {
                                let ix = LineIndex::new(&doc.text, encoding);
                                if let Some((a, b)) = ix.byte_range(r) {
                                    doc.text.replace_range(a..b, new);
                                }
                            }
                            _ => doc.text = new.to_string(),
                        }
                    }
                    if let Some(v) = version {
                        doc.version = v;
                    }
                    let root = doc.root.clone();
                    // Scripts importing this one see the edit too.
                    self.stale_project(&root);
                }
            }
            "textDocument/didSave" => {
                if let Some(doc) = p["textDocument"]["uri"]
                    .as_str()
                    .and_then(|u| self.docs.get(u))
                {
                    let root = doc.root.clone();
                    if let Some(core) = self.projects.get(&root) {
                        core.scripts_changed_on_disk();
                    }
                    self.stale_project(&root);
                }
            }
            "textDocument/didClose" => {
                if let Some(uri) = p["textDocument"]["uri"].as_str() {
                    if let Some(doc) = self.docs.remove(uri) {
                        self.stale_project(&doc.root);
                    }
                    self.stale.remove(uri);
                    self.notify(
                        "textDocument/publishDiagnostics",
                        json!({"uri": uri, "diagnostics": []}),
                    )?;
                }
            }
            "workspace/didChangeWatchedFiles" => {
                let roots: BTreeSet<PathBuf> = p["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["uri"].as_str().and_then(uri_to_path))
                    .filter_map(|p| project_root(&p))
                    .collect();
                for root in roots {
                    if let Some(core) = self.projects.get(&root) {
                        core.scripts_changed_on_disk();
                        core.watch_project_names();
                    }
                    self.stale_project(&root);
                }
            }
            _ => {}
        }
        Ok(None)
    }

    /// Marks every open document of a project for checking.
    fn stale_project(&mut self, root: &Path) {
        for (uri, doc) in &self.docs {
            if doc.root == root {
                self.stale.insert(uri.clone());
            }
        }
    }

    fn disk_changed(&mut self, root: &Path) {
        let Some(core) = self.projects.get(root) else {
            return;
        };
        if core.take_disk_changes().is_some() {
            core.scripts_changed_on_disk();
            core.watch_project_names();
            self.stale_project(root);
        }
    }

    /// The project at `root`, opened on first use.
    fn core(&mut self, root: &Path) -> Option<&mut EditorCore> {
        if !self.projects.contains_key(root) {
            if self.broken.contains_key(root) {
                return None;
            }
            match EditorCore::open_for_tools(root) {
                Ok(mut core) => {
                    let tx = self.events.clone();
                    let r = root.to_path_buf();
                    if let Err(e) = core.watch_disk(move || {
                        let _ = tx.send(Event::Disk(r.clone()));
                    }) {
                        log::warn!("not watching {}: {e}", root.display());
                    }
                    log::info!("opened project {}", root.display());
                    self.projects.insert(root.to_path_buf(), core);
                }
                Err(e) => {
                    let why = format!(
                        "Ember: the project in {} could not be opened: {e}",
                        root.display()
                    );
                    log::error!("{why}");
                    let _ = self.show_message(1, &why);
                    self.broken.insert(root.to_path_buf(), why);
                    return None;
                }
            }
        }
        self.projects.get_mut(root)
    }

    fn open(&mut self, uri: &str, text: String, version: i64) -> Result<(), LspError> {
        let Some(path) = uri_to_path(uri).filter(|p| p.is_absolute()) else {
            return Ok(());
        };
        let Some(root) = project_root(&path) else {
            return Ok(());
        };
        let Some(rel) = relative(&root, &path) else {
            return Ok(());
        };
        self.docs.insert(
            uri.to_string(),
            Doc {
                text,
                version,
                root: root.clone(),
                rel,
                diags: Vec::new(),
                checked_version: None,
                last_index: None,
            },
        );
        self.stale_project(&root);
        Ok(())
    }

    /// The open documents of a project as unsaved overrides.
    fn overrides(&self, root: &Path) -> HashMap<String, String> {
        self.docs
            .values()
            .filter(|d| d.root == root)
            .map(|d| (d.rel.clone(), d.text.clone()))
            .collect()
    }

    /// Checks a document (unless its diagnostics are current and `force`
    /// is not set).
    fn check(&mut self, uri: &str, force: bool) -> Option<()> {
        let (root, rel, text, version, current) = {
            let d = self.docs.get(uri)?;
            (
                d.root.clone(),
                d.rel.clone(),
                d.text.clone(),
                d.version,
                d.checked_version == Some(d.version),
            )
        };
        if current && !force {
            return Some(());
        }
        let overrides = self.overrides(&root);
        let core = self.core(&root)?;
        let diags = if text.len() > spark::MAX_SOURCE_LEN {
            Vec::new()
        } else {
            core.lint_script_with(&rel, &text, &overrides)
        };
        let d = self.docs.get_mut(uri)?;
        d.diags = diags;
        d.checked_version = Some(version);
        Some(())
    }

    fn publish_stale(&mut self) -> Result<(), LspError> {
        let stale: Vec<String> = std::mem::take(&mut self.stale).into_iter().collect();
        for uri in stale {
            let _ = self.check(&uri, true);
            let Some(doc) = self.docs.get(&uri) else {
                continue;
            };
            let mut diags: Vec<Value> = doc
                .diags
                .iter()
                .map(|d| diagnostic_json(&doc.text, &doc.rel, d, self.encoding))
                .collect();
            if doc.text.len() > spark::MAX_SOURCE_LEN {
                diags.push(json!({
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}},
                    "severity": 1, "source": "spark",
                    "message": format!("the script is too large to check (at most {} bytes)", spark::MAX_SOURCE_LEN),
                }));
            }
            let version = doc.version;
            self.notify(
                "textDocument/publishDiagnostics",
                json!({"uri": uri, "version": version, "diagnostics": diags}),
            )?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ requests

    fn request(&mut self, method: &str, p: &Value) -> Answer {
        match method {
            "initialize" => Ok(self.initialize(p)),
            "shutdown" => {
                self.shutdown = true;
                Ok(Value::Null)
            }
            "textDocument/completion" => self.completion(p),
            "textDocument/hover" => self.hover(p),
            "textDocument/definition" => self.definition(p),
            "textDocument/references" => self.references(p),
            "textDocument/documentHighlight" => self.highlights(p),
            "textDocument/prepareRename" => self.prepare_rename(p),
            "textDocument/rename" => self.rename(p),
            "textDocument/documentSymbol" => self.document_symbols(p),
            "workspace/symbol" => self.workspace_symbols(p),
            "textDocument/signatureHelp" => self.signature_help(p),
            "textDocument/codeAction" => self.code_actions(p),
            "textDocument/formatting" => self.formatting(p),
            _ => Err(ResponseError {
                code: METHOD_NOT_FOUND,
                message: format!("unknown method `{method}`"),
            }),
        }
    }

    fn initialize(&mut self, p: &Value) -> Value {
        self.initialized = true;
        let utf8 = p
            .pointer("/capabilities/general/positionEncodings")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|e| e == "utf-8"));
        self.encoding = if utf8 {
            Encoding::Utf8
        } else {
            Encoding::Utf16
        };
        self.snippets = p
            .pointer("/capabilities/textDocument/completion/completionItem/snippetSupport")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        json!({
            "capabilities": {
                "positionEncoding": if utf8 { "utf-8" } else { "utf-16" },
                "textDocumentSync": {"openClose": true, "change": 2, "save": {"includeText": false}},
                "completionProvider": {"triggerCharacters": ["."], "resolveProvider": false},
                "hoverProvider": true,
                "definitionProvider": true,
                "referencesProvider": true,
                "documentHighlightProvider": true,
                "documentSymbolProvider": true,
                "workspaceSymbolProvider": true,
                "renameProvider": {"prepareProvider": true},
                "signatureHelpProvider": {"triggerCharacters": ["(", ","], "retriggerCharacters": [","]},
                "codeActionProvider": {"codeActionKinds": ["quickfix"]},
                "documentFormattingProvider": true,
            },
            "serverInfo": {"name": "ember-spark", "version": env!("CARGO_PKG_VERSION")},
        })
    }

    /// The document and byte offset of a `TextDocumentPositionParams`.
    fn at(&self, p: &Value) -> Result<(String, usize), ResponseError> {
        let uri = p["textDocument"]["uri"]
            .as_str()
            .ok_or_else(|| bad_params("textDocument.uri missing"))?;
        let doc = self
            .docs
            .get(uri)
            .ok_or_else(|| failed(format!("{uri} is not open")))?;
        let pos = Position::from_json(&p["position"]).ok_or_else(|| bad_params("bad position"))?;
        let offset = LineIndex::new(&doc.text, self.encoding).offset(pos);
        Ok((uri.to_string(), offset))
    }

    /// Clones what a query needs: (root, rel, text, overrides).
    fn query(
        &self,
        uri: &str,
    ) -> Result<(PathBuf, String, String, HashMap<String, String>), ResponseError> {
        let doc = self
            .docs
            .get(uri)
            .ok_or_else(|| failed(format!("{uri} is not open")))?;
        Ok((
            doc.root.clone(),
            doc.rel.clone(),
            doc.text.clone(),
            self.overrides(&doc.root),
        ))
    }

    fn core_or_fail(&mut self, root: &Path) -> Result<&mut EditorCore, ResponseError> {
        let why = self.broken.get(root).cloned();
        self.core(root)
            .ok_or_else(|| failed(why.unwrap_or_else(|| "the project could not be opened".into())))
    }

    /// The text of a project script (its open document or its file), or
    /// of a scene or prefab file (references in signal connections).
    fn file_text(&self, root: &Path, rel: &str) -> Option<String> {
        use ember_runtime::core::assets::AssetSource;
        self.docs
            .values()
            .find(|d| d.root == root && d.rel == rel)
            .map(|d| d.text.clone())
            .or_else(|| {
                let core = self.projects.get(root)?;
                if rel.ends_with(".spk") {
                    core.read_script_bounded(rel).ok()
                } else {
                    core.assets.read_string(rel).ok()
                }
            })
    }

    fn location(
        &self,
        root: &Path,
        rel: &str,
        start: usize,
        end: usize,
        cache: &mut HashMap<String, String>,
    ) -> Option<Value> {
        if !cache.contains_key(rel) {
            cache.insert(rel.to_string(), self.file_text(root, rel)?);
        }
        let text = cache.get(rel)?;
        let ix = LineIndex::new(text, self.encoding);
        Some(json!({"uri": path_to_uri(&root.join(rel)), "range": ix.range(start, end)}))
    }

    fn completion(&mut self, p: &Value) -> Answer {
        let (uri, offset) = self.at(p)?;
        let (root, rel, text, overrides) = self.query(&uri)?;
        let snippets = self.snippets;
        let encoding = self.encoding;
        let core = self.core_or_fail(&root)?;
        let (start, qualifier, partial) = completion::word_at(&text, offset);
        let ix = LineIndex::new(&text, encoding);
        let range = ix.range(start, offset);
        let edit = |insert: &str| json!({"range": range, "newText": insert});
        if let Some(q) = &qualifier
            && !q.chars().next().is_some_and(|c| c.is_ascii_digit())
            && let Ok(Some(list)) = core.script_members_at(&rel, &text, start, &overrides)
        {
            let items: Vec<Value> = list
                .members
                .iter()
                .map(|m| {
                    use spark::MemberKind as K;
                    let kind = match m.kind {
                        K::Field => item_kind::FIELD,
                        K::Property => item_kind::PROPERTY,
                        K::Method => item_kind::METHOD,
                        K::Variant => item_kind::ENUM_MEMBER,
                        K::Function => item_kind::FUNCTION,
                        K::Constant => item_kind::CONSTANT,
                        K::Type => item_kind::STRUCT,
                        K::Signal => item_kind::EVENT,
                    };
                    let (insert, snippet) = call_insert(&m.name, &m.detail, m.kind.is_callable(), snippets);
                    let doc = completion::catalog_doc(&list.receiver_name, &m.name);
                    let mut item = json!({
                        "label": m.name,
                        "kind": kind,
                        "detail": if m.detail.is_empty() { m.kind.name().to_string() } else { m.detail.clone() },
                        "textEdit": edit(&insert),
                        "insertTextFormat": if snippet { 2 } else { 1 },
                    });
                    if !doc.is_empty() {
                        item["documentation"] = json!({"kind": "markdown", "value": doc});
                    }
                    item
                })
                .collect();
            return Ok(json!({"isIncomplete": false, "items": items}));
        }
        let forced = p.pointer("/context/triggerKind").and_then(Value::as_u64) != Some(2)
            || !partial.is_empty();
        let items: Vec<Value> = completion::complete(&text, offset, forced)
            .into_iter()
            .enumerate()
            .map(|(i, it)| {
                let callable = it.insert.ends_with('(');
                let hook = it.insert.starts_with("fn ");
                let kind = match it.detail.as_str() {
                    "keyword" => item_kind::KEYWORD,
                    "type" => item_kind::CLASS,
                    "module" => item_kind::MODULE,
                    "local" => item_kind::VARIABLE,
                    "property" => item_kind::PROPERTY,
                    _ if hook => item_kind::SNIPPET,
                    _ if callable && qualifier.is_some() && it.detail != "built-in" => {
                        item_kind::METHOD
                    }
                    _ if callable => item_kind::FUNCTION,
                    _ => item_kind::VARIABLE,
                };
                let (insert, snippet) = if hook {
                    let head = it.insert.trim_end_matches('{').trim_end();
                    if snippets {
                        (format!("{head} {{\n\t$0\n}}"), true)
                    } else {
                        (format!("{head} {{\n}}"), false)
                    }
                } else if callable {
                    call_insert(&it.label, &it.detail, true, snippets)
                } else if it.insert.ends_with('.') {
                    (it.label.clone(), false)
                } else {
                    (it.insert.clone(), false)
                };
                let mut item = json!({
                    "label": it.label,
                    "kind": kind,
                    "detail": it.detail,
                    "sortText": format!("{i:04}"),
                    "filterText": it.label,
                    "textEdit": edit(&insert),
                    "insertTextFormat": if snippet { 2 } else { 1 },
                });
                if !it.doc.is_empty() {
                    item["documentation"] = json!({"kind": "markdown", "value": it.doc});
                }
                item
            })
            .collect();
        Ok(json!({"isIncomplete": true, "items": items}))
    }

    fn hover(&mut self, p: &Value) -> Answer {
        let (uri, offset) = self.at(p)?;
        let (root, rel, text, overrides) = self.query(&uri)?;
        let encoding = self.encoding;
        let core = self.core_or_fail(&root)?;
        let Some(hit) = core
            .script_symbol_at(&rel, &text, offset, &overrides)
            .map_err(|e| bad_params(e.to_string()))?
        else {
            return Ok(Value::Null);
        };
        let info = code_nav::hover_of(&hit.info, &rel);
        let mut md = format!("```spark\n{}\n```\n", info.detail);
        let mut sub = info.kind.clone();
        if let Some(loc) = &info.location {
            sub.push_str(&format!(" · `{loc}`"));
        }
        md.push_str(&format!("*{sub}*"));
        if let Some(doc) = &info.doc {
            md.push_str(&format!("\n\n---\n\n{doc}"));
        }
        let ix = LineIndex::new(&text, encoding);
        Ok(json!({
            "contents": {"kind": "markdown", "value": md},
            "range": ix.range(hit.at.start, hit.at.end),
        }))
    }

    fn definition(&mut self, p: &Value) -> Answer {
        let (uri, offset) = self.at(p)?;
        let (root, rel, text, overrides) = self.query(&uri)?;
        let core = self.core_or_fail(&root)?;
        let Some(hit) = core
            .script_symbol_at(&rel, &text, offset, &overrides)
            .map_err(|e| bad_params(e.to_string()))?
        else {
            return Ok(Value::Null);
        };
        let Some(def) = hit.info.definition else {
            return Ok(Value::Null);
        };
        let mut cache = HashMap::from([(rel, text)]);
        Ok(self
            .location(&root, &def.path, def.start, def.end, &mut cache)
            .unwrap_or(Value::Null))
    }

    fn references(&mut self, p: &Value) -> Answer {
        let (uri, offset) = self.at(p)?;
        let (root, rel, text, overrides) = self.query(&uri)?;
        let with_decl = p
            .pointer("/context/includeDeclaration")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let core = self.core_or_fail(&root)?;
        let Some((_, refs)) = core
            .script_references(&rel, &text, offset, &overrides)
            .map_err(|e| bad_params(e.to_string()))?
        else {
            return Ok(Value::Null);
        };
        let mut cache = HashMap::from([(rel, text)]);
        let locs: Vec<Value> = refs
            .iter()
            .filter(|r| with_decl || !r.declaration)
            .filter_map(|r| {
                let l = &r.location;
                self.location(&root, &l.path, l.start, l.end, &mut cache)
            })
            .collect();
        Ok(Value::Array(locs))
    }

    fn highlights(&mut self, p: &Value) -> Answer {
        let (uri, offset) = self.at(p)?;
        let (root, rel, text, overrides) = self.query(&uri)?;
        let encoding = self.encoding;
        let core = self.core_or_fail(&root)?;
        let index = core.script_symbols(&rel, &text, &overrides);
        let Some(occ) = index.at(offset) else {
            return Ok(Value::Null);
        };
        let ix = LineIndex::new(&text, encoding);
        let out: Vec<Value> = index
            .references(&occ.key)
            .map(|o| {
                json!({
                    "range": ix.range(o.span.start as usize, o.span.end as usize),
                    "kind": if o.declaration { 3 } else { 2 },
                })
            })
            .collect();
        Ok(Value::Array(out))
    }

    fn prepare_rename(&mut self, p: &Value) -> Answer {
        let (uri, offset) = self.at(p)?;
        let (root, rel, text, overrides) = self.query(&uri)?;
        let encoding = self.encoding;
        let core = self.core_or_fail(&root)?;
        let Some(hit) = core
            .script_symbol_at(&rel, &text, offset, &overrides)
            .map_err(|e| bad_params(e.to_string()))?
        else {
            return Err(failed("there is no symbol to rename here"));
        };
        let kind = hit.info.key.kind;
        if !kind.renamable() {
            return Err(failed(if kind == spark::SymbolKind::Module {
                format!(
                    "`{}` names a module: rename its file instead",
                    hit.info.name
                )
            } else {
                format!(
                    "`{}` is part of the engine API ({}) and cannot be renamed",
                    hit.info.name,
                    kind.name()
                )
            }));
        }
        let ix = LineIndex::new(&text, encoding);
        Ok(json!({"range": ix.range(hit.at.start, hit.at.end), "placeholder": hit.info.name}))
    }

    fn rename(&mut self, p: &Value) -> Answer {
        let (uri, offset) = self.at(p)?;
        let new_name = p["newName"]
            .as_str()
            .ok_or_else(|| bad_params("newName missing"))?
            .to_string();
        let (root, rel, text, overrides) = self.query(&uri)?;
        let encoding = self.encoding;
        let core = self.core_or_fail(&root)?;
        let plan = core
            .plan_rename(&rel, &text, offset, &new_name, &overrides)
            .map_err(|e| failed(e.to_string()))?;
        if !plan.errors.is_empty() {
            // Clients show the start of the message in a notification:
            // the reason comes first.
            let first = &plan.errors[0];
            let more = match plan.errors.len() {
                1 => String::new(),
                n => format!(" (and {} more: {})", n - 1, plan.errors[1..].join("; ")),
            };
            return Err(failed(format!(
                "Cannot rename `{}` to `{new_name}`: {first}{more}",
                plan.symbol.name,
            )));
        }
        let mut changes = serde_json::Map::new();
        for f in &plan.files {
            let ix = LineIndex::new(&f.before, encoding);
            let edits: Vec<Value> = f
                .edits
                .iter()
                .map(|(a, b, t)| json!({"range": ix.range(*a, *b), "newText": t}))
                .collect();
            changes.insert(path_to_uri(&root.join(&f.path)), Value::Array(edits));
        }
        // Scenes and prefabs whose signal connections or field values name
        // the symbol: the whole file is replaced by its renamed version.
        for d in &plan.documents {
            let ix = LineIndex::new(&d.before, encoding);
            changes.insert(
                path_to_uri(&root.join(&d.path)),
                json!([{"range": ix.range(0, d.before.len()), "newText": d.after}]),
            );
        }
        for s in &plan.skipped {
            log::warn!("rename: not updated: {s}");
        }
        Ok(json!({"changes": changes}))
    }

    fn document_symbols(&mut self, p: &Value) -> Answer {
        let uri = p["textDocument"]["uri"]
            .as_str()
            .ok_or_else(|| bad_params("textDocument.uri missing"))?;
        let doc = self
            .docs
            .get(uri)
            .ok_or_else(|| failed(format!("{uri} is not open")))?;
        let ix = LineIndex::new(&doc.text, self.encoding);
        fn conv(s: &outline::OutlineSymbol, ix: &LineIndex<'_>) -> Value {
            json!({
                "name": s.name,
                "detail": s.detail,
                "kind": s.kind,
                "range": ix.range(s.range.0, s.range.1),
                "selectionRange": ix.range(s.selection.0, s.selection.1),
                "children": s.children.iter().map(|c| conv(c, ix)).collect::<Vec<_>>(),
            })
        }
        Ok(Value::Array(
            outline::outline(&doc.text)
                .iter()
                .map(|s| conv(s, &ix))
                .collect(),
        ))
    }

    fn workspace_symbols(&mut self, p: &Value) -> Answer {
        let query = p["query"].as_str().unwrap_or_default().to_lowercase();
        let matches = |name: &str| {
            let mut it = name.chars().flat_map(char::to_lowercase);
            query.chars().all(|q| it.any(|c| c == q))
        };
        // Projects of the open documents (and any opened before).
        let roots: BTreeSet<PathBuf> = self.docs.values().map(|d| d.root.clone()).collect();
        for r in &roots {
            let _ = self.core(r);
        }
        let mut out = Vec::new();
        'outer: for (root, core) in &self.projects {
            for rel in core.script_paths() {
                let Some(text) = self.file_text(root, &rel) else {
                    continue;
                };
                let ix = LineIndex::new(&text, self.encoding);
                let uri = path_to_uri(&root.join(&rel));
                for s in outline::outline(&text) {
                    let members = s.children.iter().map(|c| (c, Some(s.name.clone())));
                    for (sym, container) in std::iter::once((&s, None)).chain(members) {
                        if !matches(&sym.name) {
                            continue;
                        }
                        let mut v = json!({
                            "name": sym.name,
                            "kind": sym.kind,
                            "location": {"uri": uri, "range": ix.range(sym.selection.0, sym.selection.1)},
                        });
                        if let Some(c) = container {
                            v["containerName"] = json!(c);
                        } else {
                            v["containerName"] = json!(rel);
                        }
                        out.push(v);
                        if out.len() >= MAX_WORKSPACE_SYMBOLS {
                            break 'outer;
                        }
                    }
                }
            }
        }
        Ok(Value::Array(out))
    }

    fn signature_help(&mut self, p: &Value) -> Answer {
        let (uri, offset) = self.at(p)?;
        let (root, rel, text, overrides) = self.query(&uri)?;
        let mut last = self.docs.get_mut(&uri).and_then(|d| d.last_index.take());
        let core = self.core_or_fail(&root)?;
        let sig = code_nav::signature_at(core, &text, &rel, &overrides, offset, &mut last);
        if let Some(d) = self.docs.get_mut(&uri) {
            d.last_index = last;
        }
        let Some(sig) = sig else {
            return Ok(Value::Null);
        };
        let units = |b: usize| -> u32 {
            let s = &sig.label[..b.min(sig.label.len())];
            match self.encoding {
                Encoding::Utf16 => s.encode_utf16().count() as u32,
                Encoding::Utf8 => s.len() as u32,
            }
        };
        let params: Vec<Value> = sig
            .params
            .iter()
            .map(|&(a, b)| json!({"label": [units(a), units(b)]}))
            .collect();
        let mut info = json!({"label": sig.label, "parameters": params});
        if !sig.doc.is_empty() {
            info["documentation"] = json!({"kind": "markdown", "value": sig.doc});
        }
        Ok(json!({
            "signatures": [info],
            "activeSignature": 0,
            "activeParameter": sig.active,
        }))
    }

    fn code_actions(&mut self, p: &Value) -> Answer {
        let uri = p["textDocument"]["uri"]
            .as_str()
            .ok_or_else(|| bad_params("textDocument.uri missing"))?
            .to_string();
        let force = self.stale.contains(&uri);
        let _ = self.check(&uri, force);
        let doc = self
            .docs
            .get(&uri)
            .ok_or_else(|| failed(format!("{uri} is not open")))?;
        let ix = LineIndex::new(&doc.text, self.encoding);
        let (a, b) = ix
            .byte_range(&p["range"])
            .ok_or_else(|| bad_params("bad range"))?;
        // Lines of the requested range (1-based, inclusive).
        let first = ix.position(a).line as usize + 1;
        let last = ix.position(b).line as usize + 1;
        let mut out = Vec::new();
        for d in &doc.diags {
            let line = d.line as usize;
            let end_line = d.removal.as_ref().map_or(line, |r| r.end_line as usize);
            if end_line < first || line > last || d.path != doc.rel {
                continue;
            }
            let lsp_diag = diagnostic_json(&doc.text, &doc.rel, d, self.encoding);
            let mut action = |title: String, new_text: String, preferred: bool| {
                let (s, e, t) = text::minimal_edit(&doc.text, &new_text);
                out.push(json!({
                    "title": title,
                    "kind": "quickfix",
                    "isPreferred": preferred,
                    "diagnostics": [lsp_diag.clone()],
                    "edit": {"changes": {uri.clone(): [{"range": ix.range(s, e), "newText": t}]}},
                }));
            };
            if let (Some(s), Some((new_text, _))) =
                (&d.suggestion, script_diagnostics::apply_fix(&doc.text, d))
            {
                action(format!("Change to `{s}`"), new_text, true);
            }
            if let Some((new_text, _)) = script_diagnostics::apply_removal(&doc.text, d) {
                action(
                    "Remove the unused statement".to_string(),
                    new_text,
                    d.suggestion.is_none(),
                );
            }
        }
        Ok(Value::Array(out))
    }

    fn formatting(&mut self, p: &Value) -> Answer {
        let uri = p["textDocument"]["uri"]
            .as_str()
            .ok_or_else(|| bad_params("textDocument.uri missing"))?;
        let doc = self
            .docs
            .get(uri)
            .ok_or_else(|| failed(format!("{uri} is not open")))?;
        let Some(formatted) = spark::format::format_source(&doc.text) else {
            // Broken code is left alone (fix the errors first).
            return Ok(Value::Array(Vec::new()));
        };
        if formatted == doc.text {
            return Ok(Value::Array(Vec::new()));
        }
        let (a, b, t) = text::minimal_edit(&doc.text, &formatted);
        let ix = LineIndex::new(&doc.text, self.encoding);
        Ok(json!([{"range": ix.range(a, b), "newText": t}]))
    }
}

/// What a completion inserts for a callable `name` whose signature is
/// `detail`: `name($1)$0` as a snippet (`name()$0` without parameters),
/// or just the name for clients without snippets. Returns the text and
/// whether it is a snippet.
fn call_insert(name: &str, detail: &str, callable: bool, snippets: bool) -> (String, bool) {
    if !callable || !snippets {
        return (name.to_string(), false);
    }
    let no_params = detail.starts_with("()") || detail.contains("fn()");
    if no_params {
        (format!("{name}()$0"), true)
    } else {
        (format!("{name}($1)$0"), true)
    }
}

/// A diagnostic as protocol JSON. Diagnostics of another file (an error in
/// an imported module) are shown on the line importing it.
fn diagnostic_json(text: &str, rel: &str, d: &ScriptDiagnostic, encoding: Encoding) -> Value {
    let ix = LineIndex::new(text, encoding);
    let mut message = d.message.clone();
    for h in &d.help {
        message.push_str(&format!("\nhelp: {h}"));
    }
    let range = if d.path == rel {
        match script_diagnostics::char_range(text, d) {
            Some((a, b)) => ix.range(text::char_to_byte(text, a), text::char_to_byte(text, b)),
            None => {
                let s = ix.line_start(d.line as usize);
                ix.range(s, s)
            }
        }
    } else {
        message = format!("{}:{}: {message}", d.path, d.line);
        let at = text
            .find(&format!("\"{}\"", d.path))
            .or_else(|| text.find("import"))
            .unwrap_or(0);
        let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        ix.range(at, end)
    };
    let mut v = json!({
        "range": range,
        "severity": severity(d),
        "source": "spark",
        "message": message,
    });
    if d.unnecessary {
        v["tags"] = json!([1]);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_round_trips_and_rejects_bad_headers() {
        let mut buf = Vec::new();
        write_message(&mut buf, &json!({"a": "é"})).unwrap();
        write_message(&mut buf, &json!([1])).unwrap();
        buf.extend_from_slice(b"Content-Length: 3\r\n\r\n{x}");
        let mut r = std::io::Cursor::new(buf);
        assert!(
            matches!(read_message(&mut r).unwrap(), Some(Incoming::Message(v)) if v["a"] == "é")
        );
        assert!(matches!(
            read_message(&mut r).unwrap(),
            Some(Incoming::Message(_))
        ));
        assert!(matches!(
            read_message(&mut r).unwrap(),
            Some(Incoming::Malformed(_))
        ));
        assert!(read_message(&mut r).unwrap().is_none());
        let mut big = std::io::Cursor::new(format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE + 1));
        assert!(read_message(&mut big).is_err());
        let mut bad = std::io::Cursor::new("Content-Length: x\r\n\r\n");
        assert!(read_message(&mut bad).is_err());
    }

    #[test]
    fn call_inserts() {
        assert_eq!(
            call_insert("f", "(x: int)", true, true),
            ("f($1)$0".into(), true)
        );
        assert_eq!(
            call_insert("f", "() -> int", true, true),
            ("f()$0".into(), true)
        );
        assert_eq!(
            call_insert("f", "(x: int)", true, false),
            ("f".into(), false)
        );
        assert_eq!(
            call_insert("x", ": float", false, true),
            ("x".into(), false)
        );
    }

    #[test]
    fn the_project_root_is_the_nearest_manifest() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("game/scripts/ai")).unwrap();
        std::fs::write(dir.path().join("game").join(PROJECT_FILE), "()").unwrap();
        let script = dir.path().join("game/scripts/ai/enemy.spk");
        let root = project_root(&script).unwrap();
        assert_eq!(root, dir.path().join("game"));
        assert_eq!(relative(&root, &script).unwrap(), "scripts/ai/enemy.spk");
        let loose = dir.path().join("loose/x.spk");
        assert_eq!(project_root(&loose).unwrap(), dir.path().join("loose"));
    }

    #[test]
    fn the_editor_registers_its_server_once() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("ember");
        let exe = dir.path().join("bin/ember-editor");
        assert!(register_server(&cfg, &exe).unwrap());
        assert!(!register_server(&cfg, &exe).unwrap());
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(cfg.join(SERVER_REGISTRATION)).unwrap())
                .unwrap();
        assert_eq!(v["command"], exe.to_string_lossy().as_ref());
        assert_eq!(v["args"], json!(["lsp"]));
        assert!(register_server(&cfg, &dir.path().join("other")).unwrap());
    }

    #[test]
    fn the_vscode_extension_matches_the_language() {
        let ext = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../editors/vscode");
        let read = |f: &str| -> Value {
            serde_json::from_str(&std::fs::read_to_string(ext.join(f)).unwrap()).unwrap()
        };
        let pkg = read("package.json");
        assert_eq!(pkg["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(
            pkg["contributes"]["languages"][0]["extensions"],
            json!([".spk"])
        );
        read("language-configuration.json");
        let grammar = read("syntaxes/spark.tmLanguage.json");
        let patterns = grammar["repository"]["expression"]["patterns"]
            .as_array()
            .unwrap();
        let rule = |name: &str| -> String {
            patterns
                .iter()
                .find(|p| p["name"] == name)
                .and_then(|p| p["match"].as_str())
                .unwrap_or_else(|| panic!("{name}"))
                .to_string()
        };
        // Every module completion knows is highlighted as one.
        let modules = rule("support.class.module.spark");
        let names = completion::module_names();
        let missing: Vec<&String> = names
            .iter()
            .filter(|m| {
                !modules.contains(&format!("|{m}|")) && !modules.contains(&format!("({m}|"))
            })
            .collect();
        assert!(
            missing.is_empty(),
            "modules missing from the grammar: {missing:?}"
        );
        let control = rule("keyword.control.spark");
        for k in [
            "if", "else", "while", "for", "in", "match", "return", "break", "continue",
        ] {
            assert!(control.contains(k), "{k}");
        }
        // Contextual item keywords are declarations with their own rules.
        let declarations = grammar["repository"]["declarations"]["patterns"].to_string();
        for k in ["(pub)", "(signal)", "(interface)", "(implements)", "(test)"] {
            assert!(declarations.contains(k), "{k}");
        }
        // Generics: type parameters in declarations, type arguments in code.
        assert!(declarations.contains("entity.name.type.parameter.spark"));
        assert!(
            patterns
                .iter()
                .any(|p| p["name"] == "meta.type.arguments.spark")
        );
    }

    #[test]
    fn the_keyword_list_is_the_lexers() {
        for k in completion::KEYWORDS {
            assert!(spark::lexer::TokenKind::keyword(k).is_some(), "{k}");
        }
        let src = "fn let var const export if else while for in match return break continue \
                   true false and or not self struct enum import";
        for w in src.split_whitespace() {
            assert!(completion::KEYWORDS.contains(&w), "{w}");
        }
    }
}
