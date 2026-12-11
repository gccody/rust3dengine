// Ember Spark for VS Code: the Spark language (highlighting, brackets,
// comments) and a client for the Spark language server (`ember-editor lsp`).
//
// The client is written against VS Code's own API with no npm dependencies,
// so the extension builds into a .vsix without a network (see package.py).
// It speaks the Language Server Protocol over the server's stdin/stdout and
// maps each feature onto the matching VS Code provider.

'use strict';

const vscode = require('vscode');
const cp = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

const SELECTOR = [{ language: 'spark', scheme: 'file' }];

let output;
let client;
let restarts = [];

// ---------------------------------------------------------------- server discovery

/** The per-user configuration folder the Ember editor uses. */
function emberConfigDir() {
  const env = (k) => (process.env[k] && process.env[k].length ? process.env[k] : null);
  if (process.platform === 'win32') {
    const appdata = env('APPDATA');
    return appdata ? path.join(appdata, 'Ember') : null;
  }
  if (process.platform === 'darwin') {
    return path.join(os.homedir(), 'Library', 'Application Support', 'Ember');
  }
  const base = env('XDG_CONFIG_HOME') || path.join(os.homedir(), '.config');
  return path.join(base, 'ember');
}

function onPath(program) {
  const exts = process.platform === 'win32' ? ['.exe', '.cmd', ''] : [''];
  for (const dir of (process.env.PATH || '').split(path.delimiter)) {
    if (!dir) continue;
    for (const ext of exts) {
      const p = path.join(dir, program + ext);
      try {
        if (fs.statSync(p).isFile()) return p;
      } catch (_) {
        // not here
      }
    }
  }
  return null;
}

/**
 * The command that starts the server: the `ember.server.path` setting, else
 * the editor that registered itself in `language-server.json` (written by
 * the Ember editor at start), else `ember-editor` on PATH.
 */
function serverCommand() {
  const cfg = vscode.workspace.getConfiguration('ember');
  const args = cfg.get('server.args') || ['lsp'];
  const configured = (cfg.get('server.path') || '').trim();
  if (configured) return { command: configured, args, from: 'the ember.server.path setting' };
  const dir = emberConfigDir();
  if (dir) {
    try {
      const reg = JSON.parse(fs.readFileSync(path.join(dir, 'language-server.json'), 'utf8'));
      if (reg && typeof reg.command === 'string' && fs.existsSync(reg.command)) {
        return {
          command: reg.command,
          args: Array.isArray(reg.args) ? reg.args : args,
          from: 'the Ember editor installed at ' + reg.command,
        };
      }
    } catch (_) {
      // not registered
    }
  }
  const found = onPath('ember-editor');
  if (found) return { command: found, args, from: 'PATH' };
  return null;
}

// ---------------------------------------------------------------- JSON-RPC connection

class Connection {
  constructor(proc, trace) {
    this.proc = proc;
    this.trace = trace;
    this.nextId = 1;
    this.pending = new Map();
    this.handlers = new Map();
    this.buffer = Buffer.alloc(0);
    proc.stdout.on('data', (chunk) => this.receive(chunk));
  }

  receive(chunk) {
    this.buffer = Buffer.concat([this.buffer, chunk]);
    for (;;) {
      const headerEnd = this.buffer.indexOf('\r\n\r\n');
      if (headerEnd < 0) return;
      const header = this.buffer.slice(0, headerEnd).toString('ascii');
      const m = /Content-Length:\s*(\d+)/i.exec(header);
      if (!m) {
        this.buffer = this.buffer.slice(headerEnd + 4);
        continue;
      }
      const length = parseInt(m[1], 10);
      const start = headerEnd + 4;
      if (this.buffer.length < start + length) return;
      const body = this.buffer.slice(start, start + length).toString('utf8');
      this.buffer = this.buffer.slice(start + length);
      let msg;
      try {
        msg = JSON.parse(body);
      } catch (e) {
        output.appendLine('[client] bad message from the server: ' + e);
        continue;
      }
      if (this.trace) output.appendLine('<- ' + body);
      this.dispatch(msg);
    }
  }

  dispatch(msg) {
    if (msg.method !== undefined) {
      const h = this.handlers.get(msg.method);
      if (h) h(msg.params);
      if (msg.id !== undefined) {
        // A request from the server we do not implement.
        this.write({ jsonrpc: '2.0', id: msg.id, result: null });
      }
      return;
    }
    const p = this.pending.get(msg.id);
    if (!p) return;
    this.pending.delete(msg.id);
    if (msg.error) {
      const err = new Error(msg.error.message);
      err.code = msg.error.code;
      p.reject(err);
    } else {
      p.resolve(msg.result);
    }
  }

  write(msg) {
    const body = JSON.stringify(msg);
    if (this.trace) output.appendLine('-> ' + body);
    const bytes = Buffer.byteLength(body, 'utf8');
    try {
      this.proc.stdin.write('Content-Length: ' + bytes + '\r\n\r\n' + body);
    } catch (e) {
      output.appendLine('[client] write failed: ' + e);
    }
  }

  notify(method, params) {
    this.write({ jsonrpc: '2.0', method, params });
  }

  request(method, params, token) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      if (token) {
        token.onCancellationRequested(() => {
          if (this.pending.has(id)) this.notify('$/cancelRequest', { id });
        });
      }
      this.write({ jsonrpc: '2.0', id, method, params });
    });
  }

  onNotification(method, handler) {
    this.handlers.set(method, handler);
  }

  failAll(why) {
    for (const p of this.pending.values()) p.reject(new Error(why));
    this.pending.clear();
  }
}

// ---------------------------------------------------------------- conversions

const pos = (p) => new vscode.Position(p.line, p.character);
const range = (r) => new vscode.Range(pos(r.start), pos(r.end));
const lspPos = (p) => ({ line: p.line, character: p.character });
const lspRange = (r) => ({ start: lspPos(r.start), end: lspPos(r.end) });
const uri = (u) => vscode.Uri.parse(u);
const docId = (doc) => ({ uri: doc.uri.toString() });
const at = (doc, p) => ({ textDocument: docId(doc), position: lspPos(p) });

function markdown(c) {
  if (!c) return undefined;
  if (typeof c === 'string') return new vscode.MarkdownString(c);
  const md = new vscode.MarkdownString(c.value || '');
  if (c.kind !== 'markdown') return new vscode.MarkdownString().appendText(c.value || '');
  return md;
}

function location(l) {
  return new vscode.Location(uri(l.uri), range(l.range));
}

function workspaceEdit(e) {
  const we = new vscode.WorkspaceEdit();
  if (!e) return we;
  for (const [u, edits] of Object.entries(e.changes || {})) {
    for (const t of edits) we.replace(uri(u), range(t.range), t.newText);
  }
  for (const dc of e.documentChanges || []) {
    for (const t of dc.edits || []) we.replace(uri(dc.textDocument.uri), range(t.range), t.newText);
  }
  return we;
}

// The protocol's diagnostic behind each VS Code diagnostic (code actions
// send it back).
const lspDiagnostics = new WeakMap();

function diagnostic(d) {
  const sev = { 1: 0, 2: 1, 3: 2, 4: 3 }[d.severity] ?? 0;
  const v = new vscode.Diagnostic(range(d.range), d.message, sev);
  v.source = d.source || 'spark';
  if (d.code !== undefined) v.code = d.code;
  if (d.tags) {
    v.tags = d.tags
      .map((t) => (t === 1 ? vscode.DiagnosticTag.Unnecessary : t === 2 ? vscode.DiagnosticTag.Deprecated : null))
      .filter((t) => t !== null);
  }
  lspDiagnostics.set(v, d);
  return v;
}

function symbol(s) {
  const d = new vscode.DocumentSymbol(s.name, s.detail || '', s.kind - 1, range(s.range), range(s.selectionRange));
  d.children = (s.children || []).map(symbol);
  return d;
}

// ---------------------------------------------------------------- client

class Client {
  constructor(context) {
    this.context = context;
    this.disposables = [];
    this.diagnostics = vscode.languages.createDiagnosticCollection('spark');
    this.stopping = false;
  }

  start() {
    const cmd = serverCommand();
    if (!cmd) {
      vscode.window
        .showErrorMessage(
          'Ember Spark: the language server (`ember-editor`) was not found. Start the Ember editor once, add it to your PATH, or set `ember.server.path`.',
          'Open Settings',
          'Show Output'
        )
        .then((choice) => {
          if (choice === 'Open Settings') vscode.commands.executeCommand('workbench.action.openSettings', 'ember.server.path');
          if (choice === 'Show Output') output.show();
        });
      return false;
    }
    output.appendLine(`[client] starting ${cmd.command} ${cmd.args.join(' ')} (from ${cmd.from})`);
    let proc;
    try {
      proc = cp.spawn(cmd.command, cmd.args, { stdio: ['pipe', 'pipe', 'pipe'] });
    } catch (e) {
      vscode.window.showErrorMessage('Ember Spark: could not start the language server: ' + e.message);
      return false;
    }
    this.proc = proc;
    const trace = vscode.workspace.getConfiguration('ember').get('trace.server') === 'messages';
    const conn = new Connection(proc, trace);
    this.conn = conn;
    proc.stderr.on('data', (d) => output.append(d.toString()));
    proc.on('error', (e) => {
      output.appendLine('[client] ' + e.message);
      vscode.window.showErrorMessage('Ember Spark: could not start the language server: ' + e.message, 'Show Output').then((c) => {
        if (c) output.show();
      });
    });
    proc.on('exit', (code) => {
      conn.failAll('the language server stopped');
      if (this.stopping) return;
      output.appendLine(`[client] the language server exited (${code})`);
      this.diagnostics.clear();
      const now = Date.now();
      restarts = restarts.filter((t) => now - t < 180000);
      if (restarts.length < 3) {
        restarts.push(now);
        this.dispose(false);
        client = new Client(this.context);
        client.start();
      } else {
        vscode.window.showErrorMessage('Ember Spark: the language server keeps stopping.', 'Restart', 'Show Output').then((c) => {
          if (c === 'Restart') vscode.commands.executeCommand('ember.restartServer');
          if (c === 'Show Output') output.show();
        });
      }
    });

    conn.onNotification('textDocument/publishDiagnostics', (p) => {
      this.diagnostics.set(uri(p.uri), (p.diagnostics || []).map(diagnostic));
    });
    conn.onNotification('window/showMessage', (p) => {
      const show = p.type === 1 ? vscode.window.showErrorMessage : p.type === 2 ? vscode.window.showWarningMessage : vscode.window.showInformationMessage;
      show(p.message);
    });
    conn.onNotification('window/logMessage', (p) => output.appendLine(p.message));

    this.ready = conn
      .request('initialize', {
        processId: process.pid,
        clientInfo: { name: 'vscode-ember-spark', version: vscode.version },
        rootUri: vscode.workspace.workspaceFolders ? vscode.workspace.workspaceFolders[0].uri.toString() : null,
        workspaceFolders: (vscode.workspace.workspaceFolders || []).map((f) => ({ uri: f.uri.toString(), name: f.name })),
        capabilities: {
          general: { positionEncodings: ['utf-16'] },
          textDocument: {
            completion: { completionItem: { snippetSupport: true } },
            publishDiagnostics: { tagSupport: { valueSet: [1, 2] } },
          },
        },
      })
      .then(() => {
        conn.notify('initialized', {});
        for (const doc of vscode.workspace.textDocuments) this.didOpen(doc);
      });
    this.ready.catch((e) => output.appendLine('[client] initialize failed: ' + e.message));
    this.register();
    return true;
  }

  isSpark(doc) {
    return doc.languageId === 'spark' && doc.uri.scheme === 'file';
  }

  didOpen(doc) {
    if (!this.isSpark(doc)) return;
    this.conn.notify('textDocument/didOpen', {
      textDocument: { uri: doc.uri.toString(), languageId: 'spark', version: doc.version, text: doc.getText() },
    });
  }

  async req(method, params, token) {
    await this.ready;
    return this.conn.request(method, params, token);
  }

  register() {
    const d = this.disposables;
    const ws = vscode.workspace;
    d.push(ws.onDidOpenTextDocument((doc) => this.ready.then(() => this.didOpen(doc))));
    d.push(
      ws.onDidChangeTextDocument((e) => {
        if (!this.isSpark(e.document) || e.contentChanges.length === 0) return;
        this.ready.then(() =>
          this.conn.notify('textDocument/didChange', {
            textDocument: { uri: e.document.uri.toString(), version: e.document.version },
            contentChanges: e.contentChanges.map((c) => ({ range: lspRange(c.range), text: c.text })),
          })
        );
      })
    );
    d.push(
      ws.onDidSaveTextDocument((doc) => {
        if (this.isSpark(doc)) this.ready.then(() => this.conn.notify('textDocument/didSave', { textDocument: docId(doc) }));
      })
    );
    d.push(
      ws.onDidCloseTextDocument((doc) => {
        if (!this.isSpark(doc)) return;
        this.ready.then(() => this.conn.notify('textDocument/didClose', { textDocument: docId(doc) }));
        this.diagnostics.delete(doc.uri);
      })
    );
    const L = vscode.languages;
    d.push(
      L.registerCompletionItemProvider(
        SELECTOR,
        {
          provideCompletionItems: async (doc, p, token) => {
            const r = await this.req('textDocument/completion', at(doc, p), token);
            if (!r) return undefined;
            const items = (Array.isArray(r) ? r : r.items || []).map((it) => {
              const ci = new vscode.CompletionItem(it.label, (it.kind || 1) - 1);
              ci.detail = it.detail;
              ci.documentation = markdown(it.documentation);
              ci.sortText = it.sortText;
              ci.filterText = it.filterText;
              const text = it.textEdit ? it.textEdit.newText : it.insertText || it.label;
              ci.insertText = it.insertTextFormat === 2 ? new vscode.SnippetString(text) : text;
              if (it.textEdit) ci.range = range(it.textEdit.range);
              if (it.insertTextFormat === 2 && /\(\$1\)/.test(text)) {
                ci.command = { command: 'editor.action.triggerParameterHints', title: 'Signature help' };
              }
              return ci;
            });
            return new vscode.CompletionList(items, !Array.isArray(r) && !!r.isIncomplete);
          },
        },
        '.'
      )
    );
    d.push(
      L.registerHoverProvider(SELECTOR, {
        provideHover: async (doc, p, token) => {
          const r = await this.req('textDocument/hover', at(doc, p), token);
          if (!r) return undefined;
          return new vscode.Hover(markdown(r.contents), r.range ? range(r.range) : undefined);
        },
      })
    );
    d.push(
      L.registerDefinitionProvider(SELECTOR, {
        provideDefinition: async (doc, p, token) => {
          const r = await this.req('textDocument/definition', at(doc, p), token);
          if (!r) return undefined;
          return Array.isArray(r) ? r.map(location) : location(r);
        },
      })
    );
    d.push(
      L.registerReferenceProvider(SELECTOR, {
        provideReferences: async (doc, p, ctx, token) => {
          const r = await this.req(
            'textDocument/references',
            { ...at(doc, p), context: { includeDeclaration: ctx.includeDeclaration } },
            token
          );
          return (r || []).map(location);
        },
      })
    );
    d.push(
      L.registerDocumentHighlightProvider(SELECTOR, {
        provideDocumentHighlights: async (doc, p, token) => {
          const r = await this.req('textDocument/documentHighlight', at(doc, p), token);
          return (r || []).map((h) => new vscode.DocumentHighlight(range(h.range), (h.kind || 1) - 1));
        },
      })
    );
    d.push(
      L.registerRenameProvider(SELECTOR, {
        prepareRename: async (doc, p, token) => {
          const r = await this.req('textDocument/prepareRename', at(doc, p), token);
          if (!r) throw new Error('This cannot be renamed.');
          return { range: range(r.range), placeholder: r.placeholder };
        },
        provideRenameEdits: async (doc, p, newName, token) => {
          const r = await this.req('textDocument/rename', { ...at(doc, p), newName }, token);
          return workspaceEdit(r);
        },
      })
    );
    d.push(
      L.registerDocumentSymbolProvider(SELECTOR, {
        provideDocumentSymbols: async (doc, token) => {
          const r = await this.req('textDocument/documentSymbol', { textDocument: docId(doc) }, token);
          return (r || []).map(symbol);
        },
      })
    );
    d.push(
      L.registerWorkspaceSymbolProvider({
        provideWorkspaceSymbols: async (query, token) => {
          const r = await this.req('workspace/symbol', { query }, token);
          return (r || []).map(
            (s) => new vscode.SymbolInformation(s.name, s.kind - 1, s.containerName || '', location(s.location))
          );
        },
      })
    );
    d.push(
      L.registerSignatureHelpProvider(
        SELECTOR,
        {
          provideSignatureHelp: async (doc, p, token) => {
            const r = await this.req('textDocument/signatureHelp', at(doc, p), token);
            if (!r || !r.signatures || r.signatures.length === 0) return undefined;
            const help = new vscode.SignatureHelp();
            help.signatures = r.signatures.map((s) => {
              const si = new vscode.SignatureInformation(s.label, markdown(s.documentation));
              si.parameters = (s.parameters || []).map((q) => new vscode.ParameterInformation(q.label, markdown(q.documentation)));
              return si;
            });
            help.activeSignature = r.activeSignature || 0;
            help.activeParameter = r.activeParameter || 0;
            return help;
          },
        },
        { triggerCharacters: ['(', ','], retriggerCharacters: [','] }
      )
    );
    d.push(
      L.registerCodeActionsProvider(
        SELECTOR,
        {
          provideCodeActions: async (doc, rng, ctx, token) => {
            const r = await this.req(
              'textDocument/codeAction',
              {
                textDocument: docId(doc),
                range: lspRange(rng),
                context: { diagnostics: ctx.diagnostics.map((x) => lspDiagnostics.get(x)).filter(Boolean) },
              },
              token
            );
            return (r || []).map((a) => {
              const ca = new vscode.CodeAction(a.title, vscode.CodeActionKind.QuickFix);
              ca.edit = workspaceEdit(a.edit);
              ca.isPreferred = !!a.isPreferred;
              ca.diagnostics = ctx.diagnostics.filter((x) => {
                const l = lspDiagnostics.get(x);
                return l && (a.diagnostics || []).some((y) => y.message === l.message);
              });
              return ca;
            });
          },
        },
        { providedCodeActionKinds: [vscode.CodeActionKind.QuickFix] }
      )
    );
    d.push(
      L.registerDocumentFormattingEditProvider(SELECTOR, {
        provideDocumentFormattingEdits: async (doc, options, token) => {
          const r = await this.req(
            'textDocument/formatting',
            { textDocument: docId(doc), options: { tabSize: options.tabSize, insertSpaces: options.insertSpaces } },
            token
          );
          return (r || []).map((e) => vscode.TextEdit.replace(range(e.range), e.newText));
        },
      })
    );
  }

  /** Stops the server; with `graceful` it is asked to shut down first. */
  dispose(graceful = true) {
    this.stopping = true;
    for (const x of this.disposables) x.dispose();
    this.disposables = [];
    this.diagnostics.dispose();
    const proc = this.proc;
    const conn = this.conn;
    if (!proc || proc.exitCode !== null) return Promise.resolve();
    return new Promise((resolve) => {
      const kill = setTimeout(() => {
        try {
          proc.kill();
        } catch (_) {
          // already gone
        }
        resolve();
      }, 2000);
      proc.on('exit', () => {
        clearTimeout(kill);
        resolve();
      });
      if (graceful && conn) {
        conn
          .request('shutdown', null)
          .then(() => conn.notify('exit', null))
          .catch(() => proc.kill());
      } else {
        proc.kill();
      }
    });
  }
}

function activate(context) {
  output = vscode.window.createOutputChannel('Ember Spark');
  context.subscriptions.push(output);
  client = new Client(context);
  client.start();
  context.subscriptions.push(
    vscode.commands.registerCommand('ember.restartServer', async () => {
      if (client) await client.dispose(true);
      restarts = [];
      client = new Client(context);
      client.start();
    }),
    vscode.commands.registerCommand('ember.showOutput', () => output.show()),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration('ember.server')) vscode.commands.executeCommand('ember.restartServer');
    })
  );
}

function deactivate() {
  return client ? client.dispose(true) : undefined;
}

module.exports = { activate, deactivate };
