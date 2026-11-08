"""Scopes, shadowing and the code that runs when a scope exits."""

from copy import deepcopy
from contextlib import redirect_stdout
import io
from pathlib import Path
import subprocess
import tempfile
import unittest

from jack.compiler_driver import CompilationOptions, CompilerDriver
from jack.interpreter import Interpreter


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
        # HIR gives the inner `x` its own name, so cleanup copied to the inner
        # return still refers to the outer `x`.
        self.assertEqual(["2", "1", "2"], outputs(self, '''
            struct R { i32 id; deinit(move self) { print(self.id); } }
            i32 f() {
                R x = R { id = 1 };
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


if __name__ == "__main__":
    unittest.main()
