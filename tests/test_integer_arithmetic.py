"""Integer arithmetic is unchecked in native code (D18, D19 in docs/design-decisions.md).

Overflow wraps and explicit conversions truncate on every backend. Division by
zero and MIN / -1 are undefined behavior: native code does not check them, while
the interpreter and comptime report them as errors.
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
from jack.semantic_pass import SemanticError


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


def assert_interpreter_reports(test, source):
    """Undefined behavior is an evaluation error; native code has no defined result to compare."""
    backends = Backends(test, source)
    try:
        with test.assertRaises(EvaluationError):
            with redirect_stdout(io.StringIO()):
                Interpreter().eval_hir_program(deepcopy(backends.frontend.program), ["program"])
    finally:
        backends.close()


class WrappingTests(unittest.TestCase):
    def test_overflow_wraps_on_every_backend(self):
        self.assertEqual(
            ["-2147483648", "2147483647", "4294967295", "0", "-9223372036854775808", "0", "-128",
             "-2147483648", "18446744073709551615"],
            outputs(self, program('''
                i32 a = 2147483647; i32 one = 1; print(a + one);
                i32 b = -2147483648; print(b - one);
                u32 c = 0; u32 d = 1; print(c - d);
                u8 e = 16; print(e * e);
                i64 f = 4611686018427387904; i64 two = 2; print(f * two);
                u64 g = 18446744073709551615; u64 h = 1; print(g + h);
                i8 i = -128; print(-i);
                be_i32 j = 2147483647; be_i32 k = 1; print(j + k);
                usize l = 0; usize m = 1; print(l - m);
            ''')))

    def test_explicit_conversions_truncate(self):
        self.assertEqual(["44", "4294967295", "-1294967296", "0", "0x00", "44", "255"], outputs(self, program('''
            i64 a = 300; print(i8(a));
            i32 b = -1; print(u32(b));
            u32 c = 3000000000; print(i32(c));
            u64 d = 256; print(u8(d));
            b32 e = b32(u32(300)); print(b8(e));
            print(u8(300));
            print(u8(-1));
        ''')))

    def test_comptime_wraps_and_truncates_like_runtime(self):
        self.assertEqual(["-2147483648", "44", "-128"], outputs(self, program('''
            print(a); print(b); print(c);
        ''', '''
            comptime i32 big = 2147483647;
            comptime i32 a = big + 1;
            comptime i64 wide = 300;
            comptime i8 b = i8(wide);
            comptime i8 low = -128;
            comptime i8 c = -low;
        ''')))

    def test_a_literal_that_does_not_fit_is_still_a_type_error(self):
        for source in ('u8 x = 300;', 'i8 x = -129;', 'u32 x = -1;'):
            with self.subTest(source=source):
                with self.assertRaisesRegex(SemanticError, 'Cannot assign value'):
                    compile_to_hir(parse(f'void f() {{ {source} }}'))


class ImplicitConversionTests(unittest.TestCase):
    """Only conversions that lose no value are implicit (D20)."""

    def test_lossless_conversions_are_implicit(self):
        self.assertEqual(["-5", "200", "4000000000", "7", "1.5", "-3", "65535"], outputs(self, program('''
            i8 a = -5; u8 b = 200; u32 c = 4000000000; usize d = 7; f32 e = 1.5; i32 g = -3; u16 h = 65535;
            i64 w = a; i32 x = b; usize y = c; u64 z = d; f64 v = e; f64 u = g; f32 t = h;
            print(w); print(x); print(y); print(z); print(v); print(u); print(t);
        ''')))

    def test_lossy_conversions_need_an_explicit_conversion(self):
        for declaration in ('i64 a = 1; i8 b = a;', 'i32 a = 1; u32 b = a;', 'u64 a = 1; usize b = a;',
                            'usize a = 1; i64 b = a;', 'f64 a = 1.0; f32 b = a;', 'i32 a = 1; f32 b = a;',
                            'i32 a = 1; be_i32 b = a;', 'u8 a = 1; b8 b = a;'):
            with self.subTest(declaration=declaration):
                with self.assertRaisesRegex(SemanticError, 'Cannot assign value'):
                    compile_to_hir(parse(f'void f() {{ {declaration} }}'))
        compile_to_hir(parse('void f(i64 a, i32 b, f64 c) { i8 x = i8(a); u32 y = u32(b); f32 z = f32(c); }'))

    def test_a_literal_operand_takes_the_other_operands_type(self):
        self.assertEqual(["4294967297", "8589934592", "false", "6", "3", "8", "4"], outputs(self, program('''
            i64 a = 4294967296; print(a + 1); print(a * 2); print(a < -1);
            usize n = 0;
            for (usize i = 0; i < 4; i = i + 1) { n = n + i; }
            print(n);
            f32 x = 1.5; print(x * 2);
            u64 m = 1; print(m << 3);
            print(comptime_sum);
        ''', 'comptime usize base = 3; comptime usize comptime_sum = base + 1;')))

    def test_a_literal_operand_must_fit_the_other_type(self):
        for body, message in (('u8 a = 1; u8 b = a + 300;', 'does not fit type "u8"'),
                              ('u32 a = 1; bool b = a == -1;', 'does not fit type "u32"'),
                              ('i32 a = 1; i32 b = a + 1.5;', 'Cannot combine')):
            with self.subTest(body=body):
                with self.assertRaisesRegex(SemanticError, message):
                    compile_to_hir(parse(f'void f() {{ {body} }}'))


class UndefinedBehaviorTests(unittest.TestCase):
    def test_interpreter_reports_division_by_zero_and_minimum_by_minus_one(self):
        for body in (
            'i32 a = 1; i32 z = 0; print(a / z);',
            'u32 a = 1; u32 z = 0; print(a % z);',
            'i32 a = -2147483648; i32 m = -1; print(a / m);',
            'i8 a = -128; i8 m = -1; print(a % m);',
        ):
            with self.subTest(body=body):
                assert_interpreter_reports(self, program(body))

    def test_comptime_reports_them_as_errors(self):
        for source in (
            'comptime i32 a = 1; comptime i32 b = a / 0;',
            'comptime i32 a = -2147483648; comptime i32 b = a / -1;',
            'comptime i32 a = -2147483648; comptime i32 b = a % -1;',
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
        self.assertEqual(["-3", "-1", "-3", "1", "3", "-1", "-3", "-1"], outputs(self, program('''
            i32 a = -7; i32 b = 2; i32 c = 7; i32 d = -2;
            print(a / b); print(a % b); print(c / d); print(c % d); print(a / d); print(a % d);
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
