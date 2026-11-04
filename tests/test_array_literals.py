"""Array list and repeat literals on the interpreter and native code."""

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
from jack.interpreter import Interpreter
from jack.parser import ParseError, parse
from jack.semantic_pass import SemanticError


RESOURCES = '''
struct R { i32 id; deinit(move self) { print(self.id); } }
struct Fault { }
R make(i32 id) { print(id); return R { id = id }; }
R fail_make() raises Fault { raise Fault { }; }
void consume(move R r) { }
'''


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


class ArrayLiteralTests(unittest.TestCase):
    maxDiff = None

    def test_list_and_repeat_initialize_every_element(self):
        self.assertEqual(["i = 7", "j = 2", "k = 9", "l = 300", "m = 5", "n = 0"], outputs(self, program('''
            u8[3] a = [7, 8, 9];
            u8[3] b = [2; 3];
            u8[0] e = [];
            u16[2] c = [300, 1];
            i32[4096] large = [5; 4096];
            i32[4096] zero = [0; 4096];
            u8 i = a[0]; u8 j = b[2]; u8 k = a[2]; u16 l = c[0];
            i32 m = large[4095]; i32 n = zero[17];
            print(i); print(j); print(k); print(l); print(m); print(n);
        ''')))

    def test_elements_run_in_order_and_a_repeat_value_runs_once(self):
        declarations = 'i32 side(i32 value) { print(value); return value; }'
        self.assertEqual(
            ["value = 1", "value = 2", "value = 3", "value = 4", "x = 4"],
            outputs(self, program('''
                i32[3] a = [side(1), 20, side(2) + side(3)];
                i32[3] b = [side(4); 3];
                i32 x = b[2];
                print(x);
            ''', declarations)))

    def test_assignment_reads_old_elements_before_storing(self):
        self.assertEqual(["x = 2", "y = 1"], outputs(self, program('''
            i32[2] a = [1, 2];
            a = [a[1], a[0]];
            i32 x = a[0]; i32 y = a[1];
            print(x); print(y);
        ''')))

    def test_return_field_and_borrowed_call_result(self):
        declarations = '''
            struct Row { i32[2] cells; i32 tag; }
            i32[2] pair(i32 base) { return [base, base + 1]; }
            i32 second(&in i32[2] values) { return values[1]; }
            i32 total(&in i32[] values) { return values[0] + values[1]; }
        '''
        self.assertEqual(["x = 11", "y = 4", "z = 21", "w = 5"], outputs(self, program('''
            i32 x = second(pair(10));
            Row row = Row { cells = [3, 4], tag = 0 };
            i32 y = row.cells[1];
            i32[2] copied = pair(10);
            i32 z = total(copied[0..2]);
            row.cells = [5; 2];
            i32 w = row.cells[0];
            print(x); print(y); print(z); print(w);
        ''', declarations)))

    def test_resources_are_destroyed_exactly_once(self):
        self.assertEqual([
            "id = 1", "id = 2", "self.id = 2", "self.id = 1",
            "id = 3", "id = 4", "self.id = 3", "self.id = 4",
        ], outputs(self, RESOURCES + '''
            void whole() { R[2] a = [make(1), make(2)]; }
            void partial() { R[2] a = [make(3), make(4)]; R taken = move a[0]; consume(taken); }
            i32 main(&in str[] arguments) { whole(); partial(); return 0; }
        '''))

    def test_moved_places_become_elements(self):
        self.assertEqual(["id = 1", "id = 2", "x = 2", "self.id = 2", "self.id = 1"], outputs(self, RESOURCES + '''
            i32 main(&in str[] arguments) {
                R first = make(1);
                R second = make(2);
                R[2] a = [move first, move second];
                i32 x = a[1].id;
                print(x);
                return 0;
            }
        '''))

    def test_raising_element_destroys_elements_already_built(self):
        self.assertEqual(["id = 1", "self.id = 1", "99 = 99"], outputs(self, RESOURCES + '''
            void build() raises Fault { R[2] a = [make(1), fail_make()]; print(0); }
            i32 main(&in str[] arguments) {
                try { build(); } catch Fault { print(99); }
                return 0;
            }
        '''))

    def test_custom_copy_runs_for_each_repeated_element(self):
        declarations = '''
            struct Tracked {
                i32 value;
                deinit(move self) { print(f"drop {self.value}"); }
            }
            Tracked implements Copyable {
                init(&init self, &in Self other) {
                    self.value = other.value + 100;
                    print(f"copy {other.value}");
                }
            }
        '''
        self.assertEqual(
            # The value is copied out of `source` once, then once per element,
            # and the intermediate local is destroyed with the statement.
            ["copy 10", "copy 110", "copy 110", "drop 110", "drop 210", "drop 210", "drop 10"],
            outputs(self, program('''
                Tracked source = Tracked { value = 10 };
                Tracked[2] a = [source; 2];
            ''', declarations)))

    def test_comptime_arrays_and_constants(self):
        declarations = '''
            comptime u8[3] built = [1, 2, 3];
            comptime built[1] = 20;
            const u8[2] FIXED = comptime [7, 8];
        '''
        self.assertEqual(["x = 20", "y = 8", "z = 9"], outputs(self, program('''
            u8 x = built[1];
            u8 y = FIXED[1];
            comptime u8[2] repeated = [9; 2];
            u8 z = repeated[0];
            print(x); print(y); print(z);
        ''', declarations)))

    def test_generic_extents_fold(self):
        declarations = '''
            comptime usize LENGTH = 3;
            struct Buffer(comptime usize N) { u8[N] data; }
            Buffer(4) fresh() { return Buffer(4) { data = [1; 4] }; }
        '''
        self.assertEqual(["x = 6", "y = 1"], outputs(self, program('''
            u8[LENGTH] a = [6; LENGTH];
            Buffer(4) b = fresh();
            u8 x = a[2]; u8 y = b.data[3];
            print(x); print(y);
        ''', declarations)))

    def test_partial_move_rejects_a_part_of_a_type_declaring_deinit(self):
        for body in ('R[2] a = [make(1), make(2)]; i32 x = move a[0].id;',
                     'Holder h = Holder { r = make(1) }; i32 x = move h.r.id;'):
            with self.subTest(body=body):
                with self.assertRaisesRegex(SemanticError, 'type "R" declares deinit'):
                    compile_to_hir(parse(RESOURCES + 'struct Holder { R r; }\n' + program(body)),
                                   print_handler=None)

    def test_rejections(self):
        for source, error, message in (
            ('u8[2] a = [1, 2, 3];', SemanticError, 'has 3 elements'),
            ('u8[2] a = [1; 3];', SemanticError, 'count 3 does not match'),
            ('u8[2] a = [1, 256];', SemanticError, 'Cannot assign'),
            ('i32 a = [1];', SemanticError, 'cannot initialize'),
            ('print([1, 2]);', SemanticError, 'known array type'),
            ('i32 a = [1, 2][0];', SemanticError, 'known array type'),
            ('u8[2] b = [0; 2]; &in u8[2] a = [1, 2];', SemanticError, 'cannot initialize'),
            ('i32 n = 2; u8[2] a = [1; n];', (SemanticError, CompileTimeError), 'compile-time'),
            (RESOURCES + 'R[2] a = [make(1); 2];', SemanticError, 'must be copyable'),
            (RESOURCES + 'R r = make(1); R[1] a = [r];', SemanticError, 'non-copyable'),
            ('comptime u8[2] a = [1, 256];', CompileTimeError, 'Cannot convert'),
            ('comptime u8[2] a = [1, 2, 3];', CompileTimeError, 'length 3'),
        ):
            with self.subTest(source=source):
                with self.assertRaisesRegex(error, message):
                    compile_to_hir(parse(source), print_handler=None)

    def test_parse_errors(self):
        for source in ('u8[2] a = [1 2];', 'u8[2] a = [1; 2; 3];', 'u8[2] a = [;2];', 'u8[2] a = [1, 2;'):
            with self.subTest(source=source):
                with self.assertRaises(ParseError):
                    parse(source)


if __name__ == "__main__":
    unittest.main()
