"""Fatal errors (D22, E6): `fatal X;` in a module.

In that module, an error that no handler catches and that a function's
`raises` clause does not list is fatal instead of a compile error, also in
deferred statements and top-level code. It leaves each frame like an error,
running `defer` and `errdefer`, no handler catches it, and at the top the
program reports the error and where it became fatal, then aborts. The
interpreter and native code at -O0 and -O2 must agree on what is printed and
on the report; at comptime it is a compile error.
"""

from copy import deepcopy
import io
from contextlib import redirect_stdout
from pathlib import Path
import signal
import subprocess
import tempfile
import unittest

from jack.compile_time_pass import CompileTimeError, apply_compile_time_pass
from jack.compiler_driver import CompilationOptions, CompilerDriver

from jack.interpreter import EvaluationError, Interpreter
from jack.jack_emit_pass import emit_jack
from jack.parser import ParseError, parse
from jack.semantic_pass import SemanticError, validate_runtime_ast


ERRORS = '''
struct A { i32 code; }
struct B { }
void fa() raises A { raise A { code = 1 }; }
void fb(bool fail) raises B { if (fail) { raise B { }; } }
'''


def compile_and_validate(source: str):
    return validate_runtime_ast(apply_compile_time_pass(parse(source), print_handler=None))


def fatal_run(test, source: str, roots: dict[str, str] | None = None):
    """Run a program that ends in a fatal error everywhere; return what it
    printed and the report, which must agree across backends."""
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        for relative, text in (roots or {}).items():
            path = root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        entry = root / 'main.jack'
        entry.write_text(source)
        options = CompilationOptions(module_roots=(root,))
        driver = CompilerDriver(print_handler=None)
        frontend = driver.compile_frontend(entry, options)
        output = io.StringIO()
        with test.assertRaises(EvaluationError) as raised:
            with redirect_stdout(output):
                Interpreter().eval_hir_program(deepcopy(frontend.program), ['program'])
        printed = [line.split(' = ')[-1] for line in output.getvalue().splitlines()]
        report = str(raised.exception)
        for optimization in (0, 2):
            with test.subTest(optimization=optimization):
                executable = root / f'program-{optimization}'
                driver.emit_executable(
                    driver.lower_backend_program(deepcopy(frontend)), entry,
                    CompilationOptions(module_roots=(root,), optimization=optimization,
                                       output=executable))
                result = subprocess.run([executable], capture_output=True, text=True, timeout=10)
                test.assertEqual(-signal.SIGABRT, result.returncode, result.stderr)
                test.assertEqual(output.getvalue(), result.stdout)
                # Files are named by module path, not where they were built.
                test.assertNotIn(str(root).encode(), executable.read_bytes())
                native = result.stderr.strip()
                test.assertEqual(report, f'Fatal error "{native.split(" ")[2]}" at '
                                 f'{native.split(" at ", 1)[1]}.')
    return printed, report


class FatalDeclarationTests(unittest.TestCase):
    def test_fatal_is_a_keyword_only_in_the_declaration(self):
        declaration = parse('fatal A, lib.B;')[0]
        self.assertEqual(['A', 'lib.B'], [member.name for member in declaration.members])
        compile_and_validate('void f() { i32 fatal = 1; print(fatal); }')
        self.assertEqual('fatal A, B;\n', emit_jack(parse('fatal A, B;')))
        with self.assertRaisesRegex(ParseError, 'cannot have modifiers'):
            parse('pub fatal A;')

    def test_declarations_are_checked(self):
        for source, message in (
            ('struct A { } fatal A, A;', 'lists "A" twice'),
            ('fatal Missing;', 'Unknown type "Missing"'),
            ('struct A { str text; } fatal A;', 'Error payload type "str"'),
            ('struct A { } void f() { fatal A; }', 'at module level'),
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex(SemanticError, message):
                    compile_and_validate(source)


class FatalRuleTests(unittest.TestCase):
    def accepted(self, body: str) -> None:
        compile_and_validate(ERRORS + 'fatal A; ' + body)

    def rejected(self, body: str, message: str, fatal: str = 'fatal A; ') -> None:
        with self.assertRaisesRegex(SemanticError, message):
            compile_and_validate(ERRORS + fatal + body)

    def test_an_unlisted_fatal_error_needs_no_handler(self):
        self.accepted('void g() { fa(); }')
        self.accepted('void g() { raise A { code = 2 }; }')
        self.accepted('void g() { try { fa(); } catch A { rethrow; } }')
        self.rejected('void g() { fb(true); }', 'may raise "B"')
        self.rejected('void g() { fa(); }', 'may raise "A"', fatal='')

    def test_listing_it_or_handling_it_keeps_it_an_ordinary_error(self):
        self.accepted('void g() raises A { fa(); } void h() { try { g(); } catch A { } }')
        self.accepted('void g() { try { fa(); } catch A { } }')
        # Nothing else reaches a handler for it once it is fatal.
        self.rejected('void g() { fa(); } void h() { try { g(); } catch A { } }', 'unreachable')

    def test_deferred_statements_and_top_level_code(self):
        self.accepted('void g() { defer fa(); }')
        self.accepted('fa();')

    def test_sets_are_expanded(self):
        compile_and_validate(ERRORS + 'errors S { A, B } fatal S; void g() { fa(); fb(true); }')

    def test_inference_leaves_fatal_errors_out(self):
        compiled = apply_compile_time_pass(parse(ERRORS + '''
            fatal A;
            void g() raises { fa(); fb(true); }
        '''), print_handler=None)
        g = next(node for node in compiled if getattr(node, 'name', None) == 'g')
        self.assertEqual(['B'], [error.name for error in g.raises])

    def test_comptime_reports_a_compile_error_no_handler_catches(self):
        with self.assertRaisesRegex(CompileTimeError, 'Fatal error "A" in function "g"'):
            apply_compile_time_pass(parse(ERRORS + '''
                fatal A;
                void g() { fa(); }
                comptime { try { g(); } catch { print(1); } }
            '''), print_handler=None)


class FatalPropagationTests(unittest.TestCase):
    maxDiff = None

    def test_cleanups_run_and_handlers_let_it_pass(self):
        source = ERRORS + '''
            fatal A;
            void g() { defer print(1); errdefer print(2); fa(); }
            void h() { try { fb(false); g(); } catch { print(9); } }
            i32 arm() { return 0; }
            void k() { defer print(4); h(); }
            i32 main(&in str[] arguments) {
                defer print(3);
                try { fb(false); k(); } catch B { print(8); }
                return 0;
            }
        '''
        printed, report = fatal_run(self, source)
        self.assertEqual(['2', '1', '4', '3'], printed)
        # Where it became fatal: the call in `g`, which does not list it.
        lines = source.splitlines()
        line = next(index for index, text in enumerate(lines, 1) if 'void g()' in text)
        column = lines[line - 1].index('fa();') + 1
        self.assertEqual(f'Fatal error "A" at main.jack:{line}:{column} in function "g".', report)

    def test_a_catch_all_arm_lets_it_pass(self):
        printed, report = fatal_run(self, ERRORS + '''
            fatal A;
            i32 g() { fa(); return 5; }
            i32 h() raises B { fb(false); return g(); }
            i32 main(&in str[] arguments) { print(h() catch _ => 7); return 0; }
        ''')
        self.assertEqual([], printed)
        self.assertIn('in function "g"', report)

    def test_where_it_becomes_fatal(self):
        for body, where in (
            ('void g() { raise A { code = 3 }; }', 'in function "g"'),
            ('void g() { try { fa(); } catch A { print(6); rethrow; } }', 'in function "g"'),
            ('struct P { init(&out self) raises A { raise A { code = 2 }; } } '
             'void g() { P p(); }', 'in function "g"'),
            ('void g() { defer fa(); print(5); }', 'in function "g"'),
        ):
            with self.subTest(body=body):
                _, report = fatal_run(self, ERRORS + 'fatal A; ' + body + '''
                    i32 main(&in str[] arguments) { g(); return 0; }
                ''')
                self.assertIn(where, report)

    def test_methods_keep_the_error_convention_when_crossed(self):
        # Methods are named by their owner, so a fatal error crossing one, a
        # generic one included, reaches callers with the right convention.
        printed, report = fatal_run(self, ERRORS + '''
            fatal A;
            struct S {
                i32 value;
                i32 get(&in self, bool fail) { if (fail) { fa(); } return self.value; }
            }
            struct Box(comptime type T) {
                T value;
                T get(&in self, bool fail) { if (fail) { fa(); } return self.value; }
            }
            i32 twice(&in S s, bool fail) { return s.get(fail) * 2; }
            i32 main(&in str[] arguments) {
                S s = S { value = 21 };
                Box(i32) b = Box(i32) { value = 4 };
                print(twice(s, false));
                print(b.get(false));
                print(b.get(true));
                return 0;
            }
        ''')
        self.assertEqual(['42', '4'], printed)
        self.assertIn('in function "Box.get"', report)

    def test_an_error_already_fatal_keeps_its_site(self):
        # `g` lets A become fatal and lists B. At the call in `h`, B becomes
        # fatal as well, while an A already fatal keeps the site in `g`.
        for first, error, where in ((True, 'A', 'g'), (False, 'B', 'h')):
            with self.subTest(first=first):
                _, report = fatal_run(self, ERRORS + f'''
                    fatal A, B;
                    void g(bool first) raises B {{ if (first) {{ fa(); }} fb(true); }}
                    void h() {{ g({str(first).lower()}); }}
                    i32 main(&in str[] arguments) {{ h(); return 0; }}
                ''')
                self.assertRegex(report, rf'^Fatal error "{error}" at .* in function "{where}"\.$')

    def test_top_level_code(self):
        printed, report = fatal_run(self, ERRORS + 'fatal A;\nprint(1);\nfa();\nprint(2);\n')
        self.assertEqual(['1'], printed)
        self.assertIn('in top-level code', report)

    def test_another_module_cannot_catch_it(self):
        printed, report = fatal_run(self, '''
            module app.main;
            import app.lib;
            i32 main(&in str[] arguments) {
                try { fb(false); work(); } catch { print(9); }
                return 0;
            }
        ''', roots={'app/lib.jack': '''
            module app.lib;
            pub struct A { }
            pub struct B { }
            pub void fb(bool fail) raises B { if (fail) { raise B { }; } }
            void fa() raises A { raise A { }; }
            fatal A;
            pub void work() { defer print(1); fa(); }
        '''})
        self.assertEqual(['1'], printed)
        self.assertRegex(report, r' at app/lib\.jack:\d+:\d+ in function "work"\.$')


if __name__ == '__main__':
    unittest.main()
