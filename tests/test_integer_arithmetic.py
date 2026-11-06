"""Integer arithmetic either produces the exact result or stops the program.

The interpreter raises EvaluationError, comptime reports a compile error, and
native code executes llvm.trap. Results that do exist agree on every backend.
"""

from copy import deepcopy
from contextlib import redirect_stdout
import io
from pathlib import Path
import subprocess
import tempfile
import unittest

from jack.compile_time_pass import CompileTimeError
from jack.compiler_driver import CompilationOptions, CompilerDriver
from jack.hir_lowering_pass import compile_to_hir
from jack.interpreter import EvaluationError, Interpreter
from jack.parser import parse


def program(body, declarations=''):
    return f'{declarations}\ni32 main(&in str[] arguments) {{\n{body}\nreturn 0;\n}}\n'


class Backends:
    """Builds each program once and runs it on the interpreter and natively."""

    def __init__(self, test, source):
        self.test = test
        self.directory = tempfile.TemporaryDirectory()
        self.entry = Path(self.directory.name) / "program.jack"
        self.entry.write_text(source)
        self.driver = CompilerDriver(print_handler=None)
        self.frontend = self.driver.compile_frontend(self.entry, CompilationOptions())

    def interpret(self):
        output = io.StringIO()
        with redirect_stdout(output):
            status = Interpreter().eval_hir_program(deepcopy(self.frontend.program), ["program"])
        return status, output.getvalue()

    def native(self, optimization):
        executable = Path(self.directory.name) / f"program-{optimization}"
        self.driver.emit_executable(
            self.driver.lower_backend_program(deepcopy(self.frontend)), self.entry,
            CompilationOptions(optimization=optimization, output=executable))
        return subprocess.run([executable], capture_output=True, text=True, timeout=10)

    def close(self):
        self.directory.cleanup()


def outputs(test, source):
    """Run `source` everywhere and require one output."""
    backends = Backends(test, source)
    try:
        status, expected = backends.interpret()
        test.assertEqual(0, status)
        for optimization in (0, 2):
            with test.subTest(optimization=optimization):
                result = backends.native(optimization)
                test.assertEqual((0, expected, ""), (result.returncode, result.stdout, result.stderr))
        return [line.split(" = ")[-1] for line in expected.splitlines()]
    finally:
        backends.close()


def assert_stops(test, source):
    """Require the interpreter to raise and native code to trap.

    A bare trap does not flush stdio, so native output before it may be lost.
    """
    backends = Backends(test, source)
    try:
        output = io.StringIO()
        with test.assertRaises(EvaluationError):
            with redirect_stdout(output):
                Interpreter().eval_hir_program(deepcopy(backends.frontend.program), ["program"])
        for optimization in (0, 2):
            with test.subTest(optimization=optimization):
                result = backends.native(optimization)
                test.assertLess(result.returncode, 0, result.stdout)
                test.assertNotIn("after", result.stdout)
    finally:
        backends.close()


class StoppingTests(unittest.TestCase):
    def test_overflow_division_and_lossy_conversions_stop_the_program(self):
        for body in (
            'i32 a = 2147483647; i32 b = 1; print(a + b);',
            'i32 a = -2147483648; i32 b = 1; print(a - b);',
            'u32 a = 0; u32 b = 1; print(a - b);',
            'u8 a = 16; print(a * a);',
            'i64 a = 4611686018427387904; i64 b = 2; print(a * b);',
            'u64 a = 18446744073709551615; u64 b = 1; print(a + b);',
            'usize a = 0; usize b = 1; print(a - b);',
            'be_i32 a = 2147483647; be_i32 b = 1; print(a + b);',
            'i8 a = -128; print(-a);',
            'i32 a = 1; i32 z = 0; print(a / z);',
            'u32 a = 1; u32 z = 0; print(a % z);',
            'i32 a = -2147483648; i32 m = -1; print(a / m);',
            'i64 a = 300; print(i8(a));',
            'i32 a = -1; print(u32(a));',
            'u32 a = 3000000000; print(i32(a));',
            'u64 a = 256; print(u8(a));',
            'b32 a = b32(u32(300)); print(b8(a));',
        ):
            with self.subTest(body=body):
                assert_stops(self, program(f'print("before"); {body} print("after");'))

    def test_comptime_reports_the_same_failures_as_errors(self):
        for source in (
            'comptime i32 a = 2147483647; comptime i32 b = a + 1;',
            'comptime u8 a = 0; comptime u8 b = a - u8(1);',
            'comptime i32 a = 1; comptime i32 b = a / 0;',
            'comptime i32 a = -2147483648; comptime i32 b = a / -1;',
            'comptime i64 a = 300; comptime i8 b = i8(a);',
        ):
            with self.subTest(source=source):
                with self.assertRaises(CompileTimeError):
                    compile_to_hir(parse(source))


class ExactResultTests(unittest.TestCase):
    def test_results_at_the_edges_of_each_range(self):
        self.assertEqual(
            ["2147483647", "-2147483648", "18446744073709551614", "255", "0", "-128", "200", "127",
             "4294967295"],
            outputs(self, program('''
                i32 max = 2147483646; i32 one = 1; print(max + one);
                i32 min = -2147483647; print(min - one);
                u64 top = 18446744073709551615; u64 unit = 1; print(top - unit);
                u8 a = 15; u8 b = 17; print(a * b);
                u8 c = 3; print(c - c);
                i8 d = -127; i8 e = 1; print(d - e);
                i64 f = 200; print(u8(f));
                u32 g = 127; print(i8(g));
                u32 h = 4294967295; print(u64(h));
            ''')))

    def test_signed_division_rounds_toward_zero(self):
        self.assertEqual(["-3", "-1", "-3", "1", "3", "-1", "0", "-3", "-1"], outputs(self, program('''
            i32 a = -7; i32 b = 2; i32 c = 7; i32 d = -2;
            print(a / b); print(a % b); print(c / d); print(c % d); print(a / d); print(a % d);
            i32 min = -2147483648; i32 neg = -1; print(min % neg);
            be_i32 e = -7; be_i32 f = 2; print(e / f); print(e % f);
        ''')))

    def test_comptime_division_matches_runtime(self):
        self.assertEqual(["-3", "-1", "-1.5"], outputs(self, program('''
            print(q); print(r); print(m);
        ''', '''
            comptime i32 a = -7;
            comptime i32 q = a / 2;
            comptime i32 r = a % 2;
            comptime f64 m = -7.5 % 2.0;
        ''')))

    def test_float_remainder_follows_the_dividend(self):
        self.assertEqual(["-1.5", "1.5"], outputs(self, program('''
            f64 a = -7.5; f64 b = 2.0; f64 c = 7.5; f64 d = -2.0;
            print(a % b); print(c % d);
        ''')))

    def test_large_shift_counts_give_zero_without_narrowing_first(self):
        self.assertEqual(["0", "0", "128"], outputs(self, program('''
            u8 a = 1; u32 big = 256; u32 wide = 9; u32 seven = 7;
            print(a << big); print(a << wide); print(a << seven);
        ''')))

    def test_print_label_keeps_percent_signs(self):
        self.assertEqual(["a % b = 1"], [line for line in labelled_output(self, program('''
            i32 a = 7; i32 b = 3; print(a % b);
        '''))])


def labelled_output(test, source):
    backends = Backends(test, source)
    try:
        status, expected = backends.interpret()
        for optimization in (0, 2):
            result = backends.native(optimization)
            test.assertEqual((0, expected), (result.returncode, result.stdout))
        return expected.splitlines()
    finally:
        backends.close()


if __name__ == "__main__":
    unittest.main()
