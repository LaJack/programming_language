"""Native lowering of `defer` and `errdefer` to every scope exit.

The interpreter runs deferred statements from its scopes; native code gets
copies at each exit from cleanup lowering. Both must run the same statements
in the same order on every path.
"""

from copy import deepcopy
from dataclasses import fields, is_dataclass, replace
import io
from contextlib import redirect_stdout
from pathlib import Path
import subprocess
import tempfile
import unittest

from jack.compiler_driver import CompilationOptions, CompilerDriver
from jack.hir_nodes import HIRErrorCleanup, HIRFunctionDeclaration, HIRPrint, HIRRaise
from jack.hir_validation_pass import HIRValidationError, validate_backend_hir
from jack.interpreter import Interpreter


PROGRAM = '''
struct Fault { }
struct Other { i32 code; }
void fail(bool really) raises Fault { if (really) { raise Fault { }; } }
void either(i32 which) raises Fault, Other {
    if (which == 1) { raise Fault { }; }
    if (which == 2) { raise Other { code = 7 }; }
}
i32 value(i32 v, bool really) raises Fault { fail(really); return v; }
struct Pair { i32 left; i32 right; }

void early(bool leave) { defer print(1); if (leave) { defer print(2); return; } print(3); }
void raising(bool really) raises Fault {
    defer print(10);
    errdefer print(11);
    { defer print(12); fail(really); }
    print(13);
}
void two_errors(i32 which) raises Fault, Other { errdefer print(20); either(which); print(21); }
void operands(bool really) raises Fault {
    errdefer print(30);
    Pair p = Pair { left = value(31, false), right = value(32, really) };
    print(p.left + p.right);
}
void conditions(bool really) raises Fault {
    defer print(40);
    if (value(1, really) == 1) { print(41); }
    i32 i = 0;
    while (i < value(2, false)) { defer print(42); i = i + 1; }
}
i32 returns() { defer print(50); return 51; }
i32 main(&in str[] arguments) {
    early(true); early(false);
    try { raising(true); } catch Fault { print(19); }
    try { raising(false); } catch Fault { print(19); }
    i32 which = 0;
    while (which < 3) {
        try { two_errors(which); } catch Fault { print(29); } catch Other failure { print(failure.code); }
        which = which + 1;
    }
    try { operands(true); } catch Fault { print(39); }
    try { operands(false); } catch Fault { print(39); }
    try { conditions(true); } catch Fault { print(49); }
    try { conditions(false); } catch Fault { print(49); }
    print(returns());
    return 0;
}
'''


def compiled(source):
    with tempfile.TemporaryDirectory() as directory:
        entry = Path(directory) / "program.jack"
        entry.write_text(source)
        return CompilerDriver(print_handler=None).compile_backend_program(
            entry, CompilationOptions()).program


def nodes(node, kind):
    found = []
    stack = [node]
    while stack:
        item = stack.pop()
        if isinstance(item, list):
            stack.extend(item)
            continue
        if not is_dataclass(item):
            continue
        if isinstance(item, kind):
            found.append(item)
        stack.extend(getattr(item, field.name) for field in fields(item))
    return found


def function(program, name):
    return next(declaration for declaration in program.declarations
                if isinstance(declaration, HIRFunctionDeclaration) and declaration.name == name)


class DeferLoweringTests(unittest.TestCase):
    maxDiff = None

    def test_deferred_statements_match_the_interpreter_on_every_path(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "program.jack"
            entry.write_text(PROGRAM)
            driver = CompilerDriver(print_handler=None)
            frontend = driver.compile_frontend(entry, CompilationOptions())
            output = io.StringIO()
            with redirect_stdout(output):
                status = Interpreter().eval_hir_program(deepcopy(frontend.program), ["program"])
            self.assertEqual(0, status)
            expected = output.getvalue()
            self.assertEqual([
                "2", "1", "3", "1",
                "12", "11", "10", "19", "12", "13", "10",
                "21", "20", "29", "20", "7",
                "30", "39", "63",
                "40", "49", "41", "42", "42", "40",
                "50", "51",
            ], [line.split(" = ")[-1] for line in expected.splitlines()])
            for optimization in (0, 2):
                with self.subTest(optimization=optimization):
                    executable = Path(directory) / f"program-{optimization}"
                    driver.emit_executable(
                        driver.lower_backend_program(deepcopy(frontend)), entry,
                        CompilationOptions(optimization=optimization, output=executable))
                    result = subprocess.run([executable], capture_output=True, text=True, timeout=10)
                    self.assertEqual((0, expected, ""),
                                     (result.returncode, result.stdout, result.stderr))

    def test_one_error_cleanup_serves_every_raised_error(self):
        guards = nodes(function(compiled(PROGRAM), "two_errors").body, HIRErrorCleanup)
        # `either` raises Fault and Other; both share one copy of the errdefer.
        self.assertEqual(1, len(guards))
        self.assertEqual(1, len(nodes(guards[0].cleanup, HIRPrint)))

    def test_error_cleanup_cannot_raise(self):
        program = compiled(PROGRAM)
        target = function(program, "two_errors")
        guard = nodes(target.body, HIRErrorCleanup)[0]
        raise_statement = nodes(function(program, "fail").body, HIRRaise)[0]
        broken = replace(guard, cleanup=[*guard.cleanup, raise_statement])
        body = [broken if statement is guard else statement for statement in target.body]
        declarations = [replace(target, body=body) if declaration is target else declaration
                        for declaration in program.declarations]
        with self.assertRaisesRegex(HIRValidationError, "cannot raise"):
            validate_backend_hir(replace(program, declarations=declarations))


if __name__ == "__main__":
    unittest.main()
