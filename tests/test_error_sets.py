"""Named error sets (D22, E3): `errors Name { ... }` names a set of errors.

A set lists error types and other sets and may appear wherever errors are
listed; a list means the union of what it names. In a handler, a set must
receive one of its errors. A public set lists only public errors and sets, and
visibility applies to the set where it is used.
"""

from pathlib import Path
import tempfile
import unittest

from jack.compile_time_pass import apply_compile_time_pass
from jack.compiler_driver import CompilationOptions, CompilerDriver
from jack.jack_emit_pass import emit_jack
from jack.lsp_analysis import ProjectAnalyzer
from jack.module_loader import ModuleLoadError
from jack.parser import ParseError, parse
from jack.semantic_pass import SemanticError, validate_runtime_ast
from tests.test_array_literals import outputs
from tests.test_type_aliases import outputs as module_outputs


ERRORS = '''
    struct A { u8 code; }
    struct B { }
    struct C { }
    void fa() raises A { raise A { code = 7 }; }
    void fb() raises B { raise B { }; }
    errors S { A, B }
    errors T { S, C }
'''


def compile_and_validate(source: str):
    return validate_runtime_ast(apply_compile_time_pass(parse(source), print_handler=None))


class ErrorSetDeclarationTests(unittest.TestCase):
    def rejected(self, source: str, message: str) -> None:
        with self.assertRaisesRegex(SemanticError, message):
            compile_and_validate(source)

    def test_a_set_stands_for_the_errors_of_its_members(self):
        compiled = apply_compile_time_pass(parse(ERRORS), print_handler=None)
        sets = {node.name: [error.name for error in node.errors]
                for node in compiled if hasattr(node, 'members')}
        self.assertEqual({'S': ['A', 'B'], 'T': ['A', 'B', 'C']}, sets)

    def test_declarations_are_checked(self):
        self.rejected('struct A { } errors S { S }', 'Error set "S" contains itself')
        self.rejected('struct A { } errors S { R } errors R { S, A }', 'contains itself')
        self.rejected('struct A { } errors S { A, A }', 'Error set "S" lists "A" twice')
        self.rejected('errors S { Missing }', 'Unknown type "Missing"')
        self.rejected('struct A { str text; } errors S { A }', 'Error payload type "str"')
        self.rejected('struct A { } errors S { &in A }', 'only error types and error sets')
        self.rejected('struct A { } pub errors S { A }', 'Public error set "S" cannot list private "A"')
        self.rejected('pub struct A { } errors P { A } pub errors S { P }',
                      'Public error set "S" cannot list private "P"')
        with self.assertRaisesRegex(ParseError, 'at least one error'):
            parse('errors S { }')
        with self.assertRaisesRegex(ParseError, 'can only be marked pub'):
            parse('struct A { } comptime errors S { A }')

    def test_a_set_is_not_a_type_and_is_declared_at_module_level(self):
        self.rejected(ERRORS + 'void f() { S x; }', 'Error set "S" is not a type')
        self.rejected(ERRORS + 'void f() { errors U { A } }', 'declared at module level')

    def test_errors_stays_an_ordinary_name(self):
        compile_and_validate(ERRORS + '''
            struct errors { i32 count; }
            void f() { i32 errors = 1; print(errors); }
        ''')

    def test_the_emitter_writes_sets_and_wider_handlers(self):
        source = 'struct A { } pub errors S { A } void f() raises S { try { } catch A, S { } catch { } }'
        emitted = emit_jack(parse(source))
        self.assertIn('pub errors S { A }', emitted)
        self.assertIn('catch A, S {', emitted)
        self.assertEqual(emitted, emit_jack(parse(emitted)))


class ErrorSetUseTests(unittest.TestCase):
    def accepted(self, body: str, raises: str = '') -> None:
        compile_and_validate(f'{ERRORS} void f(bool c) {raises} {{ {body} }}')

    def rejected(self, body: str, message: str, raises: str = '') -> None:
        with self.assertRaisesRegex(SemanticError, message):
            compile_and_validate(f'{ERRORS} void f(bool c) {raises} {{ {body} }}')

    def test_raises_lists_the_union_of_what_it_names(self):
        self.accepted('fa(); fb();', raises='raises S')
        self.accepted('fa();', raises='raises T')
        self.accepted('fa();', raises='raises S, A')
        self.rejected('fa(); fb();', 'may raise "B"', raises='raises A')
        self.rejected('fa();', 'declares error "S" more than once', raises='raises S, S')

    def test_a_set_in_a_handler_needs_one_of_its_errors(self):
        self.accepted('try { fa(); } catch S { }')
        self.accepted('try { fa(); fb(); } catch A { } catch S { }')
        self.rejected('try { print(1); } catch S { }',
                      'handler for "S" is unreachable: the try body raises none of its errors')
        self.rejected('try { fa(); } catch A { } catch S { }', 'handler for "S" is unreachable')
        self.rejected('try { fa(); fb(); } catch A, B { } catch S { }',
                      'Every error in "S" is caught by an earlier handler')
        self.rejected('try { fa(); fb(); } catch S { } catch B { }', 'second handler for "B"')
        self.rejected('try { fa(); } catch S, S { }', 'lists "S" twice')

    def test_a_set_handler_cannot_bind(self):
        self.rejected('try { fa(); } catch S error { }', 'single error type can bind')

    def test_rethrow_raises_the_errors_of_the_set(self):
        self.accepted('try { fa(); fb(); } catch S { rethrow; }', raises='raises S')
        self.rejected('try { fa(); fb(); } catch S { rethrow; }', 'rethrow may raise "B"',
                      raises='raises A')

    def test_inference_expands_sets(self):
        compiled = apply_compile_time_pass(parse(ERRORS + '''
            void relay() raises { try { fa(); fb(); } catch A { } catch S { rethrow; } }
        '''), print_handler=None)
        relay = next(node for node in compiled if getattr(node, 'name', None) == 'relay')
        self.assertEqual(['B'], [error.name for error in relay.raises])


class ErrorSetDispatchTests(unittest.TestCase):
    maxDiff = None

    def test_a_set_handler_catches_each_of_its_errors(self):
        self.assertEqual(['1', '2', '7'], [line.split(' = ')[-1] for line in outputs(self, ERRORS + '''
            void either(bool first) raises S { if (first) { fa(); } fb(); }
            i32 main(&in str[] arguments) {
                try { either(true); } catch S { print(1); }
                try { either(false); } catch T { print(2); }
                try { either(true); } catch A error { print(error.code); } catch S { }
                return 0;
            }
        ''')])

    def test_comptime_dispatch(self):
        messages: list[str] = []
        apply_compile_time_pass(parse(ERRORS + '''
            comptime try { fb(); } catch A { print(1); } catch S { print(2); }
        '''), print_handler=messages.append)
        self.assertEqual(['2'], [message.split(' = ')[-1] for message in messages])


class ErrorSetModuleTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name)
        self.write('lib.jack', '''
            module lib;
            pub struct A { }
            pub struct B { }
            pub errors S { A, B }
            errors Hidden { A }
            pub void fa() raises A { raise A { }; }
            pub void fb() raises S { raise B { }; }
        ''')

    def tearDown(self):
        self.directory.cleanup()

    def write(self, relative: str, source: str) -> Path:
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source)
        return path

    def compile(self, source: str):
        entry = self.write('main.jack', source)
        return CompilerDriver(print_handler=None).compile_frontend(
            entry, CompilationOptions(module_roots=(self.root,)))

    def test_a_public_set_is_used_by_its_name(self):
        # Importing the set alone is enough: visibility applies to the set.
        entry = self.write('main.jack', '''
            import lib.{S, fb};
            errors Local { S }
            void relay() raises Local { fb(); }
            i32 main(&in str[] arguments) {
                try { relay(); } catch S { print(3); }
                return 0;
            }
        ''')
        self.assertEqual(['3'], module_outputs(self, entry, roots=(self.root,)))

    def test_a_private_set_stays_in_its_module(self):
        with self.assertRaisesRegex(SemanticError, 'Error set "Hidden" is private to module "lib"'):
            self.compile('import lib; void g() raises Hidden { fa(); } '
                         'i32 main(&in str[] arguments) { return 0; }')
        with self.assertRaisesRegex(ModuleLoadError, 'Symbol "Hidden" from module "lib" is private'):
            self.compile('import lib.{Hidden}; i32 main(&in str[] arguments) { return 0; }')

    def test_the_editor_resolves_sets(self):
        entry = self.write('main.jack', '''
            module app;
            struct A { }
            errors S { A }
            void fail() raises S { raise A { }; }
        ''')
        analysis = ProjectAnalyzer([self.root]).analyze(entry.resolve())
        self.assertEqual([], [item.message for item in analysis.diagnostics])
        symbol = next(symbol for symbol in analysis.model.symbols.values() if symbol.name == 'S')
        self.assertEqual(('errors', 'errors S { A }'), (symbol.kind, symbol.signature))
        references = [occurrence for occurrence in analysis.model.occurrences
                      if occurrence.symbol_id == symbol.id and not occurrence.declaration]
        self.assertEqual(1, len(references))


if __name__ == '__main__':
    unittest.main()
