"""Unary minus and negative literals on the interpreter, native code and comptime."""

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
from jack.jack_emit_pass import emit_jack
from jack.parser import parse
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
        return expected.splitlines()


def program(body, declarations=''):
    return f'{declarations}\ni32 main(&in str[] arguments) {{\n{body}\nreturn 0;\n}}\n'


class UnaryMinusTests(unittest.TestCase):
    maxDiff = None

    def test_negates_each_signed_width_and_float(self):
        self.assertEqual(["-5", "-5", "-5", "-5", "-1.5", "-1.5", "-5"], [
            line.split(" = ")[-1] for line in outputs(self, program('''
                i8 a = 5; i16 b = 5; i32 c = 5; i64 d = 5; f32 e = 1.5; f64 f = 1.5; be_i32 g = 5;
                print(-a); print(-b); print(-c); print(-d); print(-e); print(-f); print(-g);
            '''))])

    def test_negative_literals_reach_their_declared_type(self):
        self.assertEqual(
            ["a = -128", "b = -2147483648", "c = -3", "d = -1.5", "e = -3", "f = 1"],
            outputs(self, program('''
                i8 a = -128; i32 b = -2147483648; i64 c = -3; f64 d = -1.5; i8 e = i8(-3); i32 f = -(-1);
                print(a); print(b); print(c); print(d); print(e); print(f);
            ''')))

    def test_binds_tighter_than_binary_operators_and_applies_to_postfix(self):
        self.assertEqual(["1", "-6", "3", "-2", "-7", "-4"], [
            line.split(" = ")[-1] for line in outputs(self, program('''
                i32 x = 2;
                P p = P { y = 7 };
                print(-x + 3); print(-x * 3); print(x - -1); print(- - -x); print(-p.y); print(-two() * x);
            ''', 'struct P { i32 y; } i32 two() { return 2; }'))])

    def test_operand_is_evaluated_once(self):
        self.assertEqual(['"counted" = counted', "y = -2"], outputs(self, program('''
            i32 y = -counted();
            print(y);
        ''', 'i32 counted() { print("counted"); return 2; }')))

    def test_float_negation_keeps_the_sign_of_zero(self):
        self.assertEqual(["x = 0", "y = -0"], outputs(self, program('''
            f64 z = 0.0;
            f64 x = z;
            f64 y = -z;
            print(x); print(y);
        ''')))

    def test_negative_comparison_and_placeholder(self):
        self.assertEqual(["c = true", "x is -1"], outputs(self, program('''
            i32 x = -1;
            bool c = x == -1;
            print(c);
            print(f"x is {x}");
        ''')))

    def test_comptime_evaluation(self):
        self.assertEqual(["n = -3", "m = 3", "s = -3 -1", "k = -4"], outputs(self, program('''
            i32 n = comptime_n;
            i32 m = comptime_m;
            str s = comptime_s;
            print(n); print(m); print(s);
            print(k);
        ''', '''
            comptime i32 comptime_n = -3;
            comptime i32 comptime_m = -comptime_n;
            comptime str comptime_s = f"{comptime_n} {-1}";
            const i32 k = comptime i32(-comptime_m - 1);
        ''')))

    def test_rejects_operands_without_negation(self):
        for declaration, source in (
            ('u32 x = 1;', 'u32 y = -x;'),
            ('usize x = 1;', 'usize y = -x;'),
            ('b8 x = b8(1);', 'b8 y = -x;'),
            ('bool x = true;', 'bool y = -x;'),
            ('str x = "a";', 'str y = -x;'),
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex(SemanticError, 'requires a signed integer or floating-point'):
                    compile_to_hir(parse(f'void f() {{ {declaration} {source} }}'))

    def test_comptime_rejects_unsigned_and_overflow(self):
        with self.assertRaisesRegex(CompileTimeError, 'requires a signed integer or floating-point'):
            compile_to_hir(parse('comptime u8 k = 3; comptime u8 m = -k;'))
        with self.assertRaisesRegex(CompileTimeError, 'Cannot evaluate i8 operator "-"'):
            compile_to_hir(parse('comptime i8 k = -128; comptime i8 m = -k;'))

    def test_rejects_literals_outside_the_target_range(self):
        for source in ('i8 y = -129;', 'i32 y = -2147483649;', 'u8 y = -1;', 'usize y = -1;'):
            with self.subTest(source=source):
                with self.assertRaisesRegex(SemanticError, 'Cannot assign value'):
                    compile_to_hir(parse(f'void f() {{ {source} }}'))

    def test_negating_the_minimum_matches_subtraction_from_zero(self):
        source = program('''
            i8 x = -128;
            i8 y = -x;
            print(y);
        ''')
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "program.jack"
            entry.write_text(source)
            driver = CompilerDriver(print_handler=None)
            frontend = driver.compile_frontend(entry, CompilationOptions())
            with self.assertRaises(EvaluationError):
                with redirect_stdout(io.StringIO()):
                    Interpreter().eval_hir_program(deepcopy(frontend.program), ["program"])
            subtraction = program('''
                i8 x = -128;
                i8 zero = 0;
                i8 y = zero - x;
                print(y);
            ''')
            with self.assertRaises(EvaluationError):
                other = Path(directory) / "subtraction.jack"
                other.write_text(subtraction)
                compiled = driver.compile_frontend(other, CompilationOptions())
                with redirect_stdout(io.StringIO()):
                    Interpreter().eval_hir_program(deepcopy(compiled.program), ["program"])

    def test_formatter_round_trips(self):
        for source in ('i32 y = -3;', 'i32 y = -x;', 'i32 y = x - -1;', 'f64 y = -1.5;'):
            with self.subTest(source=source):
                text = f'void f(i32 x) {{ {source} }}'
                self.assertEqual(emit_jack(parse(text)), emit_jack(parse(emit_jack(parse(text)))))


class ConstantExtentTests(unittest.TestCase):
    def test_constants_size_locals_fields_and_repeats(self):
        self.assertEqual(["1", "1", "2"], [line.split(" = ")[-1] for line in outputs(self, program('''
            i32[N] a = [1; N];
            S s = S { items = [2; N + usize(1)] };
            print(a[0]); print(a[usize(3)]); print(s.items[usize(4)]);
        ''', '''
            const usize N = comptime usize(4);
            struct S { i32[N + usize(1)] items; }
        '''))])

    def test_rejects_non_integer_and_negative_extents(self):
        for source, message in (
            ('const bool N = comptime bool(true); void f() { i32[N] v; }', 'must be integer'),
            ('const f64 N = comptime f64(1.5); void f() { i32[N] v; }', 'must be integer'),
            ('const i32 N = comptime i32(-1); void f() { i32[N] v; }', 'must be non-negative'),
            ('void f() { i32[-1] v; }', 'must be non-negative'),
            ('void f() { i32[2] v = [1; -2]; }', 'must be non-negative'),
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex((SemanticError, CompileTimeError), message):
                    compile_to_hir(parse(source))


class FormattedStringPlacementTests(unittest.TestCase):
    MESSAGE = 'Runtime formatted strings are only supported directly in print'

    def test_rejects_runtime_strings_wherever_they_are_not_the_print_argument(self):
        for source in (
            'void f(str n) { str s = f"{n}"; }',
            'str f(str n) { return f"{n}"; }',
            'void f(str n) { print(f"{n}" == "b"); }',
            'void f(str n) { print(f"{f"{n}"}"); }',
            'void f(str n) { i32 c = ~(f"{n}" == "b"); }',
            'void f(str n) { if (f"{n}" == "b") { } }',
            'void h(str s) { } void f(str n) { h(f"{n}"); }',
            'struct S { str s; void init(&init self, str v) { self.s = v; } } void f(str n) { S x(f"{n}"); }',
            'struct S { str s; } void f(str n) { S x = S { s = f"{n}" }; }',
            'void f(str n) { str[1] a = [f"{n}"]; }',
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex(CompileTimeError, self.MESSAGE):
                    compile_to_hir(parse(source))

    def test_runtime_print_arguments_and_constant_strings_work(self):
        self.assertEqual(["n=7", "n=7", "k=2 a -1", "s = k=2"], outputs(self, program('''
            i32 n = 7;
            print(f"n={n}");
            print((f"n={n}"));
            print(f"k={k} {f"a"} {-1}");
            str s = f"k={k}";
            print(s);
        ''', 'comptime i32 k = 2;')))


class CCharBorrowTests(unittest.TestCase):
    def test_only_c_void_erases_the_referent(self):
        with self.assertRaisesRegex(SemanticError, 'Cannot pass value'):
            compile_to_hir(parse('extern "c" void put(&in c_char c); void f(u8 v) { put(v); }'))
        compile_to_hir(parse('extern "c" void put(&in c_void c); void f(u8 v) { put(v); }'))
        compile_to_hir(parse(
            'extern "c" void put(&in c_char c); void f(*in c_char p) { unsafe { put(*p); } }'))


if __name__ == "__main__":
    unittest.main()
