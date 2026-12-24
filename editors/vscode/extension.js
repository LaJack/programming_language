// The client of `jackc lsp`, the compiler's language server: it sends it the
// Jack files open in the editor, shows the errors it answers with, and passes
// it the editor's questions. No dependency: the protocol is a few messages.

const cp = require('child_process');
const fs = require('fs');
const path = require('path');
const vscode = require('vscode');

class Client {
  constructor() {
    this.output = vscode.window.createOutputChannel('Jack');
    this.diagnostics = vscode.languages.createDiagnosticCollection('jack');
    this.stopped = false;
    this.start();
  }

  start() {
    const command = compiler();
    const folders = vscode.workspace.workspaceFolders || [];
    this.received = Buffer.alloc(0);
    // What waits for an answer, by the number of its request.
    this.waiting = new Map();
    this.requests = 2;
    const server = cp.spawn(command, ['lsp'], { cwd: folders.length ? folders[0].uri.fsPath : undefined });
    this.server = server;
    server.on('error', (error) => {
      this.server = undefined;
      this.abandon();
      const missing = error.code === 'ENOENT';
      const message = missing
        ? `${command} is not found: install it with \`cargo install --path compiler\`, or set jack.path.`
        : `${command} does not start: ${error.message}`;
      this.output.appendLine(message);
      vscode.window.showWarningMessage(`Jack: ${message}`);
    });
    server.on('exit', (code) => {
      if (this.server !== server) return;
      this.server = undefined;
      this.abandon();
      this.diagnostics.clear();
      if (!this.stopped) {
        this.output.appendLine(`the language server stopped, with status ${code}`);
        vscode.window.showWarningMessage('Jack: the language server stopped. "Jack: Restart Language Server" starts it again.');
      }
    });
    // A server that stops closes its input.
    server.stdin.on('error', () => {});
    server.stdout.on('data', (data) => this.receive(data));
    server.stderr.on('data', (data) => this.output.append(data.toString()));
    this.send({
      id: 1,
      method: 'initialize',
      params: {
        processId: process.pid,
        capabilities: { workspace: { workspaceEdit: { documentChanges: true, resourceOperations: ['rename'] } } },
        rootUri: folders.length ? folders[0].uri.toString() : null,
        workspaceFolders: folders.map((folder) => ({ uri: folder.uri.toString(), name: folder.name })),
      },
    });
    this.send({ method: 'initialized', params: {} });
    vscode.workspace.textDocuments.forEach((document) => this.opened(document));
  }

  stop() {
    this.stopped = true;
    if (this.server) {
      this.send({ id: 2, method: 'shutdown' });
      this.send({ method: 'exit' });
    }
  }

  restart() {
    this.stop();
    this.server = undefined;
    this.abandon();
    this.diagnostics.clear();
    this.stopped = false;
    this.start();
  }

  dispose() {
    this.stop();
    this.diagnostics.dispose();
    this.output.dispose();
  }

  send(message) {
    if (!this.server || !this.server.stdin.writable) return;
    const body = JSON.stringify({ jsonrpc: '2.0', ...message });
    this.server.stdin.write(`Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`);
  }

  // Asks the server; null when it cannot answer. What it refuses is an error,
  // with the reason, which the editor shows for a rename.
  ask(method, params) {
    if (!this.server || !this.server.stdin.writable) return Promise.resolve(null);
    this.requests += 1;
    const id = this.requests;
    return new Promise((answer, refuse) => {
      this.waiting.set(id, { answer, refuse });
      this.send({ id, method, params });
    });
  }

  // No answer comes from a server that stopped.
  abandon() {
    this.waiting.forEach(({ answer }) => answer(null));
    this.waiting.clear();
  }

  async definition(document, position) {
    const places = await this.ask('textDocument/definition', at(document, position));
    return (places || []).map((place) => new vscode.Location(vscode.Uri.parse(place.uri), toRange(place.range)));
  }

  async references(document, position, { includeDeclaration }) {
    const params = { ...at(document, position), context: { includeDeclaration } };
    const places = await this.ask('textDocument/references', params);
    return (places || []).map((place) => new vscode.Location(vscode.Uri.parse(place.uri), toRange(place.range)));
  }

  // The name that would change, before the editor asks for the new one.
  async renamed(document, position) {
    const name = await this.ask('textDocument/prepareRename', at(document, position));
    if (!name) throw new Error('the language server is not running');
    return { range: toRange(name.range), placeholder: name.placeholder };
  }

  async rename(document, position, newName) {
    const answer = await this.ask('textDocument/rename', { ...at(document, position), newName });
    const edit = toEdit(answer);
    // A module: its file moves too, after the changes to the texts.
    const moving = ((answer && answer.documentChanges) || []).find((change) => change.kind === 'rename');
    if (moving) edit.renameFile(vscode.Uri.parse(moving.oldUri), vscode.Uri.parse(moving.newUri));
    return edit;
  }

  // Before files or directories move: the imports of the modules follow. The
  // editor asks for a rename of a module too, once its texts are changed: there
  // is nothing more to do then.
  async moves(files) {
    const moving = files.map(({ oldUri, newUri }) => ({ oldUri: oldUri.toString(), newUri: newUri.toString() }));
    return toEdit(await this.ask('workspace/willRenameFiles', { files: moving }));
  }

  async completion(document, position) {
    const items = await this.ask('textDocument/completion', at(document, position));
    return (items || []).map(({ label, kind, detail, documentation, sortText }) => {
      // The protocol counts the kinds from 1, and the editor from 0.
      const item = new vscode.CompletionItem(label, kind - 1);
      Object.assign(item, { detail, sortText });
      if (documentation) item.documentation = new vscode.MarkdownString(documentation.value);
      return item;
    });
  }

  async signatures(document, position) {
    const found = await this.ask('textDocument/signatureHelp', at(document, position));
    if (!found) return undefined;
    const help = new vscode.SignatureHelp();
    help.signatures = found.signatures.map(({ label, documentation, parameters }) => {
      const signature = new vscode.SignatureInformation(label, new vscode.MarkdownString(documentation.value));
      signature.parameters = parameters.map((parameter) => new vscode.ParameterInformation(parameter.label));
      return signature;
    });
    help.activeSignature = found.activeSignature;
    help.activeParameter = found.activeParameter;
    return help;
  }

  async hover(document, position) {
    const hover = await this.ask('textDocument/hover', at(document, position));
    return hover ? new vscode.Hover(new vscode.MarkdownString(hover.contents.value), toRange(hover.range)) : undefined;
  }

  async outline(document) {
    const symbols = await this.ask('textDocument/documentSymbol', at(document));
    return (symbols || []).map(toSymbol);
  }

  receive(data) {
    this.received = Buffer.concat([this.received, data]);
    for (;;) {
      const end = this.received.indexOf('\r\n\r\n');
      if (end < 0) return;
      const length = Number(/Content-Length: *(\d+)/i.exec(this.received.subarray(0, end).toString())[1]);
      const from = end + 4;
      if (this.received.length < from + length) return;
      const message = JSON.parse(this.received.subarray(from, from + length).toString());
      this.received = this.received.subarray(from + length);
      if (message.method === undefined && this.waiting.has(message.id)) {
        const { answer, refuse } = this.waiting.get(message.id);
        if (message.error) refuse(new Error(message.error.message));
        else answer(message.result);
        this.waiting.delete(message.id);
      }
      if (message.method === 'textDocument/publishDiagnostics') this.show(message.params);
      if (message.method === 'window/showMessage') vscode.window.showWarningMessage(`Jack: ${message.params.message}`);
      if (message.method === 'window/logMessage') this.output.appendLine(message.params.message);
    }
  }

  show({ uri, diagnostics }) {
    this.diagnostics.set(
      vscode.Uri.parse(uri),
      diagnostics.map(({ range, message, source }) => {
        const shown = new vscode.Diagnostic(toRange(range), message, vscode.DiagnosticSeverity.Error);
        shown.source = source;
        return shown;
      }),
    );
  }

  opened(document) {
    if (!isSent(document)) return;
    const { uri, version } = document;
    this.send({
      method: 'textDocument/didOpen',
      params: { textDocument: { uri: uri.toString(), languageId: document.languageId, version, text: document.getText() } },
    });
  }

  changed(document) {
    if (!isSent(document)) return;
    this.send({
      method: 'textDocument/didChange',
      params: {
        textDocument: { uri: document.uri.toString(), version: document.version },
        contentChanges: [{ text: document.getText() }],
      },
    });
  }

  closed(document) {
    if (!isSent(document)) return;
    this.send({ method: 'textDocument/didClose', params: { textDocument: { uri: document.uri.toString() } } });
  }

  folders({ added, removed }) {
    const named = (list) => list.map(({ uri, name }) => ({ uri: uri.toString(), name }));
    this.send({
      method: 'workspace/didChangeWorkspaceFolders',
      params: { event: { added: named(added), removed: named(removed) } },
    });
  }

  // Files changed on disk: by git, or another program.
  touched() {
    this.send({ method: 'workspace/didChangeWatchedFiles', params: { changes: [] } });
  }
}

function at(document, position) {
  const textDocument = { uri: document.uri.toString() };
  return position ? { textDocument, position: { line: position.line, character: position.character } } : { textDocument };
}

function toRange({ start, end }) {
  return new vscode.Range(new vscode.Position(start.line, start.character), new vscode.Position(end.line, end.character));
}

// The changes to texts, by file.
function toEdit(answer) {
  const edit = new vscode.WorkspaceEdit();
  const { changes = {}, documentChanges = [] } = answer || {};
  const files = documentChanges.filter((change) => change.textDocument);
  [...Object.entries(changes), ...files.map(({ textDocument, edits }) => [textDocument.uri, edits])].forEach(([uri, edits]) => {
    edits.forEach(({ range, newText }) => edit.replace(vscode.Uri.parse(uri), toRange(range), newText));
  });
  return edit;
}

function toSymbol({ name, detail, kind, range, selectionRange, children }) {
  // The protocol counts the kinds from 1, and the editor from 0.
  const symbol = new vscode.DocumentSymbol(name, detail, kind - 1, toRange(range), toRange(selectionRange));
  symbol.children = children.map(toSymbol);
  return symbol;
}

function compiler() {
  return vscode.workspace.getConfiguration('jack').get('path') || 'jackc';
}

function isJack(document) {
  return document.languageId === 'jack' && document.uri.scheme === 'file';
}

// The server knows what is typed in a jack.flags too: a rename can change it.
function isSent(document) {
  return isJack(document) || (document.languageId === 'jack-flags' && document.uri.scheme === 'file');
}

// The directory of the program a file belongs to: the nearest one with a
// main.jack, as for the compiler.
function programOf(file) {
  for (let dir = path.dirname(file); ; dir = path.dirname(dir)) {
    if (fs.existsSync(path.join(dir, 'main.jack'))) return dir;
    if (dir === path.dirname(dir)) return undefined;
  }
}

async function run() {
  const editor = vscode.window.activeTextEditor;
  if (!editor || !isJack(editor.document)) return;
  const dir = programOf(editor.document.uri.fsPath);
  if (!dir) {
    vscode.window.showWarningMessage('Jack: this file is in no program: no directory above it has a main.jack.');
    return;
  }
  await vscode.workspace.saveAll(false);
  const task = new vscode.Task(
    { type: 'jack', program: dir },
    vscode.TaskScope.Workspace,
    `run ${path.basename(dir)}`,
    'jack',
    new vscode.ProcessExecution(compiler(), ['run', dir]),
  );
  task.presentationOptions = { clear: true, panel: vscode.TaskPanelKind.Dedicated, focus: true };
  await vscode.tasks.executeTask(task);
}

function activate(context) {
  const client = new Client();
  const jack = { language: 'jack', scheme: 'file' };
  const files = vscode.workspace.createFileSystemWatcher('**/{*.jack,jack.flags}');
  context.subscriptions.push(
    client,
    files,
    files.onDidChange(() => client.touched()),
    files.onDidCreate(() => client.touched()),
    files.onDidDelete(() => client.touched()),
    vscode.workspace.onDidOpenTextDocument((document) => client.opened(document)),
    vscode.workspace.onDidChangeTextDocument((event) => client.changed(event.document)),
    vscode.workspace.onDidCloseTextDocument((document) => client.closed(document)),
    vscode.workspace.onDidChangeWorkspaceFolders((event) => client.folders(event)),
    vscode.workspace.onWillRenameFiles((event) => event.waitUntil(client.moves(event.files))),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration('jack')) client.restart();
    }),
    vscode.languages.registerDefinitionProvider(jack, {
      provideDefinition: (document, position) => client.definition(document, position),
    }),
    vscode.languages.registerCompletionItemProvider(jack, {
      provideCompletionItems: (document, position) => client.completion(document, position),
    }, '.', '@'),
    vscode.languages.registerSignatureHelpProvider(jack, {
      provideSignatureHelp: (document, position) => client.signatures(document, position),
    }, '(', ','),
    vscode.languages.registerReferenceProvider(jack, {
      provideReferences: (document, position, context) => client.references(document, position, context),
    }),
    vscode.languages.registerRenameProvider(jack, {
      prepareRename: (document, position) => client.renamed(document, position),
      provideRenameEdits: (document, position, name) => client.rename(document, position, name),
    }),
    vscode.languages.registerHoverProvider(jack, {
      provideHover: (document, position) => client.hover(document, position),
    }),
    vscode.languages.registerDocumentSymbolProvider(jack, {
      provideDocumentSymbols: (document) => client.outline(document),
    }),
    vscode.commands.registerCommand('jack.restart', () => client.restart()),
    vscode.commands.registerCommand('jack.run', run),
  );
}

module.exports = { activate, deactivate() {} };
