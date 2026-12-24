// Colours of the grammar, with the engine VS Code uses:
//
//     node editors/vscode/test/grammar.js [DIRECTORY OF vscode-textmate]
//
// Without a directory, those of a VS Code server in ~/.vscode-server.

const assert = require('assert');
const fs = require('fs');
const path = require('path');

const server = path.join(process.env.HOME, '.vscode-server/bin');
const modules = process.argv[2] || path.join(server, fs.readdirSync(server)[0], 'node_modules');
const { Registry, parseRawGrammar, INITIAL } = require(path.join(modules, 'vscode-textmate'));
const oniguruma = require(path.join(modules, 'vscode-oniguruma'));

const cases = [
  ['public interrupt(1) void tick() {', { public: 'storage.modifier', interrupt: 'annotation', 1: 'numeric', void: 'storage.type', tick: 'function' }],
  ['mut b8[4] raw = undefined; // mut', { mut: 'storage.modifier', b8: 'primitive', undefined: 'constant.language', '// mut': 'comment' }],
  ['print(f"a {x.len:08x} {{b}} \\n");', { print: 'function', 'a ': 'string', len: 'member', '08x': 'format', '{{': 'escape', b: 'string', '\\n': 'escape' }],
  ['f"{g("}")}" if', { g: 'function', if: 'keyword.control' }],
  ['str s = c"in"; char c = \'"\'; if (x) { }', { str: 'primitive', in: 'string', '\'"\'': 'string.quoted.single', if: 'keyword.control' }],
  ['import drivers.uart as serial;', { import: 'keyword', 'drivers.uart': 'namespace', serial: 'namespace' }],
  ['padded struct Pair(comptime type T) {', { padded: 'annotation', struct: 'storage.type', Pair: 'name.type', comptime: 'modifier', T: 'name.type' }],
  ['string(8) t = string(8).format(f"{y}");', { string: 'primitive', format: 'function' }],
  ['u32 in_use = stack + b65 + p.in;', { u32: 'primitive', in_use: 'source.jack', stack: 'source.jack', b65: 'source.jack' }],
  ['x = 1..0x1F; y = 2.5e-3; ..18 => a', { '..': 'range', '0x1F': 'numeric', '2.5e-3': 'numeric', '=>': 'arrow' }],
  ['fn void(u8) fails E run;', { fn: 'storage.type', fails: 'modifier', E: 'name.type' }],
  ['"unclosed', { unclosed: 'string' }],
  ['public builtin uint operator +%(uint a, uint b);', { builtin: 'storage.modifier', operator: 'storage.type.function.operator', '+%': 'entity.name.function.operator', uint: 'primitive' }],
  ['public Q16 operator -(Q16 a) {', { operator: 'storage.type.function.operator', '-': 'entity.name.function.operator', Q16: 'name.type' }],
  ['bool operator ==(Angle a, Angle b) {', { '==': 'entity.name.function.operator', Angle: 'name.type' }],
  ['Word bits;', { Word: 'name.type', bits: 'source.jack' }],
  ['bits(4) b = float.zero(false);', { bits: 'primitive', float: 'primitive', zero: 'function' }],
  ['public i32 i32.from(Q16 x) {', { i32: 'primitive', from: 'function' }],
  ['comptime Q16 product = half * -2.25;', { '*': 'keyword.operator', '2.25': 'numeric' }],
];

(async () => {
  const wasm = fs.readFileSync(path.join(modules, 'vscode-oniguruma/release/onig.wasm'));
  await oniguruma.loadWASM(wasm.buffer.slice(wasm.byteOffset, wasm.byteOffset + wasm.byteLength));
  const file = path.join(__dirname, '../syntaxes/jack.tmLanguage.json');
  const registry = new Registry({
    onigLib: Promise.resolve({
      createOnigScanner: (patterns) => new oniguruma.OnigScanner(patterns),
      createOnigString: (text) => new oniguruma.OnigString(text),
    }),
    loadGrammar: async () => parseRawGrammar(fs.readFileSync(file, 'utf8'), file),
  });
  const grammar = await registry.loadGrammar('source.jack');
  for (const [line, expected] of cases) {
    const { tokens, ruleStack } = grammar.tokenizeLine(line, INITIAL);
    for (const [text, scope] of Object.entries(expected)) {
      const token = tokens.find((t) => line.slice(t.startIndex, t.endIndex) === text)
        || tokens.find((t) => line.slice(t.startIndex, t.endIndex).includes(text));
      assert(token, `${line}: no token ${text}`);
      const last = token.scopes[token.scopes.length - 1];
      assert(token.scopes.slice(1).concat(last).some((s) => s.includes(scope)), `${line}: ${text} is ${token.scopes}, not ${scope}`);
    }
    // Nothing goes on to the next line.
    assert.strictEqual(ruleStack.depth, 1, `${line} does not end`);
  }
  // Every program: no line goes on, and nothing is taken for a mistake.
  const root = path.join(__dirname, '../../..');
  let lines = 0;
  const walk = (dir) => fs.readdirSync(dir, { withFileTypes: true }).forEach((entry) => {
    const at = path.join(dir, entry.name);
    if (entry.isDirectory()) return entry.name === 'target' ? undefined : walk(at);
    if (!entry.name.endsWith('.jack')) return undefined;
    fs.readFileSync(at, 'utf8').split('\n').forEach((line, i) => {
      const { tokens, ruleStack } = grammar.tokenizeLine(line, INITIAL);
      assert.strictEqual(ruleStack.depth, 1, `${at}:${i + 1} does not end`);
      const wrong = tokens.find((t) => t.scopes.some((s) => s.startsWith('invalid')));
      assert(!wrong || line.includes('// error'), `${at}:${i + 1}: ${line}`);
      lines += 1;
    });
    return undefined;
  });
  ['compiler/examples', 'compiler/std', 'compiler/drivers', 'compiler/tests', 'documentation'].forEach((dir) => walk(path.join(root, dir)));
  console.log(`${cases.length} lines coloured as expected, ${lines} lines of programs read`);
})().catch((error) => { console.error(error.message); process.exit(1); });
