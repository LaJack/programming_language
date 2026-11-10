"""Scopes, shadowing and the code that runs when a scope exits."""

from copy import deepcopy
from contextlib import redirect_stdout
import io
from pathlib import Path
import subprocess
import tempfile
import unittest

from jack.compile_time_pass import CompileTimeError, apply_compile_time_pass
from jack.compiler_driver import CompilationOptions, CompilerDriver
from jack.hir_lowering_pass import compile_to_hir
from jack.interpreter import Interpreter
from jack.jack_emit_pass import emit_jack
from jack.parser import ParseError, parse
from jack.semantic_pass import SemanticError


def outputs(test, source):
    """Run `source` on the interpreter and require the same output natively."""
    with tempfile.TemporaryDirectory() as directory:
        entry = Path(directory) / "program.jack"
        entry.write_text(source)
        driver = CompilerDriver(print_handler=None)
        frontend = driver.compile_frontend(entry, CompilationOptions())
        output = io.StringIO()
        with redirect_stdout(output):
            status = Interpreter().eval_hir_program(deepcopy(frontend.program), ["program"])
        test.assertEqual(0, status)
        expected = output.getvalue()
        for optimization in (0, 2):
            with test.subTest(optimization=optimization):
                executable = Path(directory) / f"program-{optimization}"
                driver.emit_executable(
                    driver.lower_backend_program(deepcopy(frontend)), entry,
                    CompilationOptions(optimization=optimization, output=executable))
                result = subprocess.run([executable], capture_output=True, text=True, timeout=10)
                test.assertEqual((0, expected, ""), (result.returncode, result.stdout, result.stderr))
        return [line.split(" = ")[-1] for line in expected.splitlines()]


class ShadowingTests(unittest.TestCase):
    def test_exit_code_for_an_outer_local_does_not_reach_a_shadowing_one(self):
        # HIR gives the inner `x` its own name, so a deferred statement copied
        # to the inner return still refers to the outer `x`.
        self.assertEqual(["1", "2"], outputs(self, '''
            struct R { i32 id; }
            i32 f() {
                R x = R { id = 1 };
                defer print(x.id);
                {
                    R x = R { id = 2 };
                    return x.id;
                }
            }
            i32 main(&in str[] arguments) { i32 v = f(); print(v); return 0; }
        '''))

    def test_shadowing_match_bindings_and_catch_names(self):
        self.assertEqual(["7", "1", "3", "1"], outputs(self, '''
            struct Fault { i32 code; }
            union Choice { some(i32 value); none; }
            void fail() raises Fault { raise Fault { code = 3 }; }
            i32 main(&in str[] arguments) {
                i32 value = 1;
                Choice c = Choice.some(7);
                match (&in c) {
                    .some(value) { print(value); }
                    .none { }
                }
                print(value);
                Fault e = Fault { code = 1 };
                try { fail(); } catch Fault e { print(e.code); }
                print(e.code);
                return 0;
            }
        '''))


FAULT = '''
struct Fault { i32 code; }
void step(i32 n, i32 fail_at) raises Fault { if (n == fail_at) { raise Fault { code = n }; } }
'''


class DeferTests(unittest.TestCase):
    def test_deferred_statements_run_in_reverse_at_each_block_exit(self):
        self.assertEqual(["enter", "body", "2", "1", "after"], outputs(self, FAULT + '''
            i32 main(&in str[] arguments) {
                print("enter");
                {
                    defer print(1);
                    defer print(2);
                    print("body");
                }
                print("after");
                return 0;
            }
        '''))

    def test_errdefer_runs_only_when_an_error_leaves_the_block(self):
        self.assertEqual(
            ["0", "1", "2", "leave", "2", "0", "1", "2", "failed", "leave", "3"],
            outputs(self, FAULT + '''
                i32 work(i32 fail_at) raises Fault {
                    defer print("leave");
                    errdefer print("failed");
                    for (i32 i = 0; i < 3; i = i + 1) {
                        defer print(i);
                        step(i, fail_at);
                    }
                    return 2;
                }
                i32 main(&in str[] arguments) {
                    try { print(work(9) - 0); } catch Fault e { print(e.code); }
                    try { print(work(2) - 0); } catch Fault e { print(e.code + 1); }
                    return 0;
                }
            '''))

    def test_return_value_is_evaluated_before_deferred_statements_run(self):
        self.assertEqual(["deferred", "1"], outputs(self, '''
            i32 counter = 0;
            i32 read() {
                counter = 1;
                defer counter = 5;
                defer print("deferred");
                return counter;
            }
            i32 main(&in str[] arguments) { print(read()); return 0; }
        '''))

    def test_errdefer_runs_when_a_rethrow_leaves_the_block(self):
        self.assertEqual(["cleanup", "4"], outputs(self, FAULT + '''
            void forward() raises Fault {
                try { step(4, 4); }
                catch Fault e {
                    errdefer print("cleanup");
                    rethrow;
                }
            }
            i32 main(&in str[] arguments) {
                try { forward(); } catch Fault e { print(e.code); }
                return 0;
            }
        '''))

    def test_errdefer_does_not_run_when_the_error_is_caught_inside_the_block(self):
        self.assertEqual(["caught", "end"], outputs(self, FAULT + '''
            i32 main(&in str[] arguments) {
                {
                    errdefer print("failed");
                    try { step(1, 1); } catch Fault e { print("caught"); }
                }
                print("end");
                return 0;
            }
        '''))

    def test_comptime_blocks_run_deferred_statements(self):
        printed = []
        apply_compile_time_pass(parse('''
            comptime {
                defer print(1);
                errdefer print(3);
                print(2);
            }
        '''), print_handler=printed.append)
        self.assertEqual(["2", "1"], [line.split(" = ")[-1] for line in printed])

    def test_a_deferred_statement_cannot_leave_its_block(self):
        for body, message in (
            ('defer return;', 'cannot return'),
            ('defer raise Fault { code = 1 };', 'deferred statement cannot raise'),
            ('defer step(1, 1);', 'deferred statement cannot raise'),
            ('i32 x; defer x = 1; print(x);', 'cannot assign a variable declared outside it'),
        ):
            with self.subTest(body=body):
                with self.assertRaisesRegex(SemanticError, message):
                    compile_to_hir(parse(FAULT + f'void f() raises Fault {{ {body} }}'))
        compile_to_hir(parse(FAULT + '''
            void f() { defer { try { step(1, 1); } catch Fault e { print(e.code); } } }
        '''))

    def test_defer_cannot_be_comptime_and_formats_back(self):
        with self.assertRaisesRegex(CompileTimeError, 'cannot be marked comptime'):
            apply_compile_time_pass(parse('void f() { comptime defer print(1); }'))
        source = 'void f() {\n    defer print(1);\n    errdefer {\n        print(2);\n    }\n}\n'
        self.assertEqual(emit_jack(parse(source)), emit_jack(parse(emit_jack(parse(source)))))
        self.assertIn('errdefer {', emit_jack(parse(source)))


if __name__ == "__main__":
    unittest.main()
