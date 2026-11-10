"""Type aliases: `comptime type Name = <type>;` names an existing type transparently."""

from copy import deepcopy
from contextlib import redirect_stdout
import io
from pathlib import Path
import subprocess
import tempfile
import unittest

from jack.compile_time_pass import CompileTimeError, apply_compile_time_pass
from jack.compiler_driver import CompilationOptions, CompilerDriver
from jack.interpreter import Interpreter
from jack.jack_emit_pass import emit_jack
from jack.lsp_analysis import ProjectAnalyzer
from jack.parser import parse
from jack.semantic_pass import SemanticError


def outputs(test, entry: Path, roots=()):
    """Run `entry` on the interpreter and require the same output natively."""
    driver = CompilerDriver(print_handler=None)
    options = CompilationOptions(module_roots=tuple(roots))
    frontend = driver.compile_frontend(entry, options)
    output = io.StringIO()
    with redirect_stdout(output):
        status = Interpreter().eval_hir_program(deepcopy(frontend.program), ["program"])
    test.assertEqual(0, status)
    expected = output.getvalue()
    for optimization in (0, 2):
        with test.subTest(optimization=optimization):
            executable = entry.parent / f"program-{optimization}"
            driver.emit_executable(
                driver.lower_backend_program(deepcopy(frontend)), entry,
                CompilationOptions(module_roots=tuple(roots), optimization=optimization,
                                   output=executable))
            result = subprocess.run([executable], capture_output=True, text=True, timeout=10)
            test.assertEqual((0, expected, ""), (result.returncode, result.stdout, result.stderr))
    return [line.split(" = ")[-1] for line in expected.splitlines()]


def frontend(source: str):
    with tempfile.TemporaryDirectory() as directory:
        entry = Path(directory) / "program.jack"
        entry.write_text(source)
        return CompilerDriver(print_handler=None).compile_frontend(entry, CompilationOptions())


DECLARATIONS = '''
    struct Box(comptime type T) { T value; T get(&in self) { return self.value; } }
    union Choice(comptime type T) { none; some(T value); }
    comptime type Int = i32;
    comptime type IntBox = Box(Int);
    comptime type Digest = u8[3];
    comptime type Bytes = u8[];
    comptime type Maybe = Choice(Int);
'''


class TypeAliasRuntimeTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name)

    def tearDown(self):
        self.directory.cleanup()

    def write(self, relative: str, source: str) -> Path:
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source)
        return path

    def test_aliases_are_their_targets_on_every_backend(self):
        entry = self.write("program.jack", DECLARATIONS + '''
            usize total(&in Bytes bytes) { return len(bytes); }
            Int unwrap(Maybe value) {
                return match (&in value) { .none => 0, .some(v) => v, };
            }
            i32 main(&in str[] arguments) {
                IntBox boxed = IntBox { value = Int(i64(40)) };
                Box(i32) same = boxed;
                Digest digest = [u8(1), u8(2), u8(255)];
                print(same.get() + 2);
                print(digest[2] + u8(1));
                print(total(digest[..]));
                print(unwrap(Maybe.some(7)));
                print(sizeof(Digest));
                return 0;
            }
        ''')
        self.assertEqual(["42", "0", "3", "7", "3"], outputs(self, entry))

    def test_comptime_code_uses_aliases_like_runtime_code(self):
        printed = []
        apply_compile_time_pass(parse(DECLARATIONS + '''
            Int twice(Int v) { return v * 2; }
            comptime {
                IntBox boxed = IntBox { value = twice(Int(i64(5))) };
                Digest digest = [u8(1), u8(2), u8(250)];
                print(boxed.get());
                print(digest[2] + u8(10));
            }
        '''), print_handler=printed.append)
        self.assertEqual(["10", "4"], [line.split(" = ")[-1] for line in printed])

    def test_conversion_through_a_type_value(self):
        # A type parameter bound to a primitive converts like the primitive.
        entry = self.write("program.jack", '''
            comptime type Int = i32;
            T narrow(comptime type T, i64 value) { return T(value); }
            i32 main(&in str[] arguments) {
                print(Int(i64(4294967297)));
                print(narrow(u8, i64(258)));
                return 0;
            }
        ''')
        self.assertEqual(["1", "2"], outputs(self, entry))

    def test_public_aliases_export_their_target_across_modules(self):
        self.write("app/defs.jack", '''
            module app.defs;
            pub struct Box(comptime type T) { T value; T get(&in self) { return self.value; } }
            pub comptime type Int = i32;
            pub comptime type IntBox = Box(Int);
            pub IntBox make(Int value) { return IntBox { value = value }; }
        ''')
        entry = self.write("app/main.jack", '''
            module app.main;
            import app.defs as d;
            import app.defs.{IntBox, make};
            i32 main(&in str[] arguments) {
                IntBox boxed = make(5);
                d.IntBox other = d.make(d.Int(i64(6)));
                print(boxed.get() + other.get());
                return 0;
            }
        ''')
        self.assertEqual(["11"], outputs(self, entry, roots=(self.root,)))

    def test_alias_visibility_follows_the_alias(self):
        self.write("app/defs.jack", '''
            module app.defs;
            struct Secret { i32 v; }
            comptime type Hidden = i64;
            comptime type Wrapped = Secret;
        ''')
        for body, message in (
            ('import app.defs; Hidden h = 1;', 'Type "Hidden" is private to module "app.defs"'),
            ('import app.defs as d; d.Wrapped w;', 'Type "Wrapped" is private to module "app.defs"'),
        ):
            with self.subTest(body=body):
                entry = self.write("app/main.jack", 'module app.main;\n' + body.replace(
                    '; ', ';\ni32 main(&in str[] arguments) { ', 1) + ' return 0; }\n')
                with self.assertRaisesRegex(SemanticError, message):
                    CompilerDriver(print_handler=None).compile_frontend(
                        entry, CompilationOptions(module_roots=(self.root,)))
        self.write("app/other.jack", '''
            module app.other;
            import app.defs as d;
            comptime type Leak = d.Hidden;
        ''')
        entry = self.write("app/main.jack", 'module app.main;\nimport app.other;\n')
        with self.assertRaisesRegex(CompileTimeError, 'Type "Hidden" is private to module "app.defs"'):
            CompilerDriver(print_handler=None).compile_frontend(
                entry, CompilationOptions(module_roots=(self.root,)))


class TypeAliasDeclarationTests(unittest.TestCase):
    def test_invalid_alias_targets_are_rejected_at_the_alias(self):
        for source, message in (
            ('comptime type X = void;', 'cannot name "void"'),
            ('interface I { } comptime type X = I;', 'cannot name interface "I"'),
            ('struct Box(comptime type T) { T value; } comptime type X = Box;',
             'generic type "Box" without arguments'),
            ('comptime type D = u8[4]; comptime type X = D[2];', 'cannot nest array or slice types'),
            ('comptime type X = u8[..];', 'Slice types are spelled "u8\\[\\]"'),
            ('comptime type X = &in u8;', 'cannot name a borrow'),
            ('comptime type X = *inout u8;', 'cannot name a raw pointer type'),
            ('struct P { i32 x; } pub comptime type X = P;',
             'Public type alias "X" cannot name private type "P"'),
            ('struct P { i32 x; } comptime type Q = P; pub comptime type X = Q;',
             'Public type alias "X" cannot name private type "Q"'),
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex(CompileTimeError, message):
                    apply_compile_time_pass(parse(source))

    def test_use_sites_cannot_nest_arrays_or_convert_to_structs(self):
        for source, message in (
            ('comptime type D = u8[4]; void f() { D[2] d; }', 'already names an array or slice'),
            ('comptime type D = u8[4]; void f(&in D[] d) { }', 'already names an array or slice'),
            ('struct P { i32 x; } comptime type Q = P; void f() { Q q = Q(1); }',
             'has no conversion call'),
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex(CompileTimeError, message):
                    apply_compile_time_pass(parse(source))

    def test_slice_alias_requires_a_borrow_like_its_target(self):
        with self.assertRaisesRegex(SemanticError, 'Bare slice type'):
            frontend('comptime type Bytes = u8[]; void f(Bytes b) { }')
        frontend('comptime type Bytes = u8[]; usize f(&in Bytes b) { return len(b); }')

    def test_type_syntax_initializers_format_back(self):
        source = 'comptime type B = u8[];\n\ncomptime type F = bool[2];\n\ncomptime type I = Box(i32);\n'
        self.assertEqual(source, emit_jack(parse(source)))

    def test_computed_unions_still_create_types(self):
        ast = apply_compile_time_pass(parse('''
            comptime str[1] names;
            comptime names[0] = "ready";
            comptime type State = Union(names[..]);
            comptime type Alias = State;
            Alias state = State.ready;
        '''))
        self.assertEqual('State', ast[-1].type.name)


class TypeAliasEditorTests(unittest.TestCase):
    def test_editor_resolves_aliases(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "main.jack"
            entry.write_text('module app;\n' + DECLARATIONS + '''
                i32 use_it() {
                    IntBox b = IntBox { value = Int(i64(2)) };
                    Digest d = [u8(1), u8(2), u8(3)];
                    return b.get();
                }
            ''')
            analysis = ProjectAnalyzer([Path(directory)]).analyze(entry.resolve())
        self.assertEqual([], [item.message for item in analysis.diagnostics])
        signatures = {symbol.name: symbol.signature for symbol in analysis.model.symbols.values()
                      if symbol.kind == 'type'}
        self.assertEqual('comptime type IntBox = Box(Int)', signatures['IntBox'])
        local = next(symbol for symbol in analysis.model.symbols.values()
                     if symbol.kind == 'variable' and symbol.name == 'b')
        self.assertEqual('Box', local.resolved_type)


if __name__ == "__main__":
    unittest.main()
