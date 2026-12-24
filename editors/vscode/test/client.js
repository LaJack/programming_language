// The extension against the real compiler, with a stand-in for VS Code:
//
//     node editors/vscode/test/client.js [PATH OF jackc]

const assert = require('assert');
const fs = require('fs');
const Module = require('module');
const os = require('os');
const path = require('path');

const jackc = path.resolve(process.argv[2] || path.join(__dirname, '../../../compiler/target/debug/jackc'));
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'jack-client-'));
const file = path.join(dir, 'main.jack');
const good = 'never main() {\n    u32 x = 1;\n    assert(x == 1);\n    loop { }\n}\n';
const bad = good.replace('= 1;', '= true;');
fs.writeFileSync(file, good);

const handlers = {};
const commands = {};
const shown = new Map();
const warnings = [];
const tasks = [];
const logged = [];
const providers = {};
const provider = (name) => (selector, given) => { providers[name] = given; return { dispose() {} }; };
let settings = jackc;
const on = (name) => (handler) => { handlers[name] = handler; return { dispose() {} }; };
const uri = (at) => ({ scheme: 'file', fsPath: at, toString: () => `file://${at}` });
const document = { languageId: 'jack', version: 1, uri: uri(file), text: good, getText() { return this.text; } };
const vscode = {
  Position: class { constructor(line, character) { Object.assign(this, { line, character }); } },
  Range: class { constructor(start, end) { Object.assign(this, { start, end }); } },
  Diagnostic: class { constructor(range, message, severity) { Object.assign(this, { range, message, severity }); } },
  DiagnosticSeverity: { Error: 0 },
  Location: class { constructor(at, range) { Object.assign(this, { uri: at, range }); } },
  CompletionItem: class { constructor(label, kind) { Object.assign(this, { label, kind }); } },
  SignatureHelp: class {},
  SignatureInformation: class { constructor(label, documentation) { Object.assign(this, { label, documentation }); } },
  ParameterInformation: class { constructor(label) { this.label = label; } },
  WorkspaceEdit: class {
    constructor() { this.edits = []; }
    renameFile(from, to) { this.edits.push([from.fsPath, to.fsPath]); }
    replace(at, range, text) { this.edits.push([at.fsPath, range.start.line, range.start.character, text]); }
  },
  Hover: class { constructor(contents, range) { Object.assign(this, { contents, range }); } },
  MarkdownString: class { constructor(value) { this.value = value; } },
  DocumentSymbol: class {
    constructor(name, detail, kind, range, at) { Object.assign(this, { name, detail, kind, range, selectionRange: at }); }
  },
  Uri: { parse: (text) => uri(text.replace('file://', '')) },
  Task: class { constructor(...parts) { this.parts = parts; } },
  TaskScope: { Workspace: 2 },
  TaskPanelKind: { Dedicated: 2 },
  ProcessExecution: class { constructor(command, args) { Object.assign(this, { command, args }); } },
  languages: {
    registerDefinitionProvider: provider('definition'),
    registerCompletionItemProvider: provider('completion'),
    registerSignatureHelpProvider: provider('signatures'),
    registerReferenceProvider: provider('references'),
    registerRenameProvider: provider('rename'),
    registerHoverProvider: provider('hover'),
    registerDocumentSymbolProvider: provider('outline'),
    createDiagnosticCollection: () => ({
      set: (at, list) => shown.set(at.fsPath, list), clear: () => shown.clear(), dispose() {},
    }),
  },
  window: {
    activeTextEditor: { document },
    createOutputChannel: () => ({ append: (t) => logged.push(t), appendLine: (t) => logged.push(t), dispose() {} }),
    showWarningMessage: (text) => { warnings.push(text); },
  },
  workspace: {
    workspaceFolders: [{ uri: uri(dir), name: 'test' }],
    textDocuments: [document],
    getConfiguration: () => ({ get: () => settings }),
    createFileSystemWatcher: () => ({ onDidChange: on('touch'), onDidCreate: on('create'), onDidDelete: on('delete'), dispose() {} }),
    onDidOpenTextDocument: on('open'),
    onDidChangeTextDocument: on('change'),
    onDidCloseTextDocument: on('close'),
    onDidChangeWorkspaceFolders: on('folders'),
    onWillRenameFiles: on('rename'),
    onDidChangeConfiguration: on('settings'),
    saveAll: async () => true,
  },
  commands: { registerCommand: (name, run) => { commands[name] = run; return { dispose() {} }; } },
  tasks: { executeTask: async (task) => tasks.push(task) },
};
const load = Module._load;
Module._load = (name, ...rest) => (name === 'vscode' ? vscode : load(name, ...rest));

async function until(what, holds) {
  for (let i = 0; i < 500; i += 1) {
    if (holds()) return;
    await new Promise((done) => { setTimeout(done, 20); });
  }
  throw new Error(`timeout: ${what}\n${logged.join('\n')}`);
}
const errors = () => shown.get(file);
const type = (text) => {
  document.text = text;
  document.version += 1;
  handlers.change({ document });
};

(async () => {
  const context = { subscriptions: [] };
  require('../extension.js').activate(context);
  await until('a correct file has no error', () => errors() && errors().length === 0);

  type(bad);
  await until('an error as one types', () => errors().length === 1);
  const [error] = errors();
  assert.strictEqual(bad.split('\n')[error.range.start.line].slice(error.range.start.character, error.range.end.character), 'true');
  type(good);
  await until('the error is gone', () => errors().length === 0);

  // The x of the assertion is the one declared on the line above.
  const x = { line: 2, character: 11 };
  const [found] = await providers.definition.provideDefinition(document, x);
  assert.deepStrictEqual([found.uri.fsPath, { ...found.range.start }], [file, { line: 1, character: 8 }]);
  const hover = await providers.hover.provideHover(document, x);
  assert(hover.contents.value.includes('u32 x = 1'), hover.contents.value);
  assert.strictEqual(await providers.hover.provideHover(document, { line: 1, character: 0 }), undefined);
  const provided = await providers.hover.provideHover(document, { line: 2, character: 6 });
  assert(provided.contents.value.includes('void assert(bool condition)'), provided.contents.value);
  const uses = await providers.references.provideReferences(document, x, { includeDeclaration: false });
  assert.deepStrictEqual(uses.map((use) => use.range.start.line), [2]);
  assert.strictEqual((await providers.rename.prepareRename(document, x)).placeholder, 'x');
  const { edits } = await providers.rename.provideRenameEdits(document, x, 'total');
  assert.deepStrictEqual(edits, [[file, 1, 8, 'total'], [file, 2, 11, 'total']]);
  await assert.rejects(providers.rename.provideRenameEdits(document, x, 'if'), /is not a name/);
  await assert.rejects(providers.rename.prepareRename(document, { line: 0, character: 7 }), /looks for main/);
  const [main] = await providers.outline.provideDocumentSymbols(document);
  // 11: a function, for the editor.
  assert.deepStrictEqual([main.name, main.kind, main.children], ['main', 11, []]);

  // A module and its file, from either.
  const [led, lamp] = ['led.jack', 'lamp.jack'].map((name) => path.join(dir, name));
  fs.writeFileSync(led, 'public void on() { }\n');
  type(`import led;\n${good.replace('loop', 'led.on();\n    loop')}`);
  const texts = [[file, 0, 7, 'lamp'], [file, 4, 4, 'lamp']];
  const moved = await providers.rename.provideRenameEdits(document, { line: 4, character: 5 }, 'lamp');
  assert.deepStrictEqual(moved.edits, [...texts, [led, lamp]]);
  const move = async () => {
    let edit;
    handlers.rename({ files: [{ oldUri: uri(led), newUri: uri(lamp) }], waitUntil: (given) => { edit = given; } });
    return (await edit).edits;
  };
  // Not renamed after all, and then in the explorer.
  assert.deepStrictEqual(await move(), texts);
  // The same in a program that names the file, in a directory that is added.
  const other = fs.mkdtempSync(path.join(os.tmpdir(), 'jack-client-'));
  const [start, flags] = ['main.jack', 'jack.flags'].map((name) => path.join(other, name));
  const [led2, lamp2] = [led, lamp].map((name) => path.relative(other, name));
  fs.writeFileSync(start, 'import led;\nnever main() { led.on(); loop { } }\n');
  fs.writeFileSync(flags, `--with ${led2}\n`);
  handlers.folders({ added: [{ uri: uri(other), name: 'other' }], removed: [] });
  const [inFlags, ...others] = (await providers.rename.provideRenameEdits(document, { line: 4, character: 5 }, 'lamp')).edits
    .sort((a, b) => (a[0] === flags ? -1 : 0) - (b[0] === flags ? -1 : 0));
  assert.deepStrictEqual(inFlags, [flags, 0, 7, lamp2]);
  assert.strictEqual(others.length, 5);
  // The editor says that the file moves once the texts have the changes, which
  // are not saved: nothing is left to do.
  const now = (at, languageId, text) => ({ languageId, version: 2, uri: uri(at), getText: () => text });
  handlers.open(now(flags, 'jack-flags', `--with ${lamp2}\n`));
  handlers.open(now(start, 'jack', 'import lamp;\nnever main() { lamp.on(); loop { } }\n'));
  type(document.text.replace(/led/g, 'lamp'));
  assert.deepStrictEqual(await move(), []);
  handlers.close(now(flags, 'jack-flags', ''));
  handlers.close(now(start, 'jack', ''));
  handlers.folders({ added: [], removed: [{ uri: uri(other), name: 'other' }] });
  [start, flags, led].forEach((each) => fs.unlinkSync(each));
  fs.rmdirSync(other);

  // What is being typed counts at once, though it is not correct yet.
  type(good.replace('loop', 'std.\n    loop'));
  const members = await providers.completion.provideCompletionItems(document, { line: 3, character: 8 });
  // 8: a module, for the editor.
  assert.strictEqual(members.find((item) => item.label === 'math').kind, 8);
  type(good.replace('loop', 'u32.truncate(x\n    loop'));
  const help = await providers.signatures.provideSignatureHelp(document, { line: 3, character: 18 });
  const [signature] = help.signatures;
  assert(signature.label.startsWith('u32 truncate('), signature.label);
  assert.strictEqual(signature.label.slice(...signature.parameters[0].label).split(' ')[1], 'x');
  assert.deepStrictEqual([help.activeSignature, help.activeParameter], [0, 0]);
  assert.strictEqual(await providers.signatures.provideSignatureHelp(document, { line: 1, character: 4 }), undefined);
  type(good.replace('x == 1', ''));
  const names = await providers.completion.provideCompletionItems(document, { line: 2, character: 11 });
  const local = names.find((item) => item.label === 'x');
  assert.deepStrictEqual([local.kind, local.detail], [5, 'u32']);
  assert(local.documentation.value.includes('u32 x = 1'), local.documentation.value);

  type(bad);
  await until('the error is back', () => errors().length === 1);
  await commands['jack.restart']();
  await until('the error after a restart', () => errors() && errors().length === 1);
  assert.deepStrictEqual(warnings, []);

  await commands['jack.run']();
  const execution = tasks[0].parts[4];
  assert.deepStrictEqual([execution.command, execution.args], [jackc, ['run', dir]]);

  settings = '/no/jackc';
  handlers.settings({ affectsConfiguration: () => true });
  await until('a missing compiler is said', () => warnings.length === 1);
  assert(warnings[0].includes('cargo install --path compiler'));
  assert.deepStrictEqual(await providers.definition.provideDefinition(document, x), []);
  context.subscriptions.forEach((each) => each.dispose());
  fs.unlinkSync(file);
  fs.rmdirSync(dir);
  console.log('errors shown and cleared, definition, references, rename, modules, completion, signatures, hover, outline, restart, run, missing compiler: ok');
})().catch((error) => { console.error(error); process.exit(1); });
