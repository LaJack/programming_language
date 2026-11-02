"""Generated destructors and precise drop expansion in native cleanup lowering.

Arrays of resources declared without an initializer are not compared here: they
are treated inconsistently by stage 0 (see the type-checking document), so element
assignment differs between the interpreter and native code independently of
cleanup lowering. Array literals are covered by test_array_literals.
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
from jack.hir_nodes import (
    HIRCallExpression, HIRErrorCleanup, HIRFunctionDeclaration, HIRRaise,
)
from jack.hir_validation_pass import HIRValidationError, validate_backend_hir
from jack.interpreter import Interpreter


RESOURCES = '''
struct R { i32 id; deinit(move self) { print(self.id); } }
struct Pair { R left; R right; i32 tag; }
struct Outer { Pair pair; R extra; }
struct Fault { }
struct Other { i32 code; }
void consume(move R r) { }
void fail(bool really) raises Fault { if (really) { raise Fault { }; } }
void either(i32 which) raises Fault, Other {
    if (which == 1) { raise Fault { }; }
    if (which == 2) { raise Other { code = 7 }; }
}
Pair pair(i32 base) { return Pair { left = R { id = base + 1 }, right = R { id = base + 2 }, tag = 0 }; }
Outer outer(i32 base) { return Outer { pair = pair(base), extra = R { id = base + 3 } }; }
'''

PROGRAM = RESOURCES + '''
void whole() { Outer o = outer(0); }
void partial() { Outer o = outer(10); consume(o.pair.left); }
void conditional(bool take) { Outer o = outer(20); if (take) { consume(o.pair.right); } }
void raising(bool really) raises Fault { Outer o = outer(30); Pair other = pair(40); fail(really); print(0); }
void two_errors(i32 which) raises Fault, Other { Outer o = outer(100); either(which); print(1); }
void moved_whole() { Outer o = outer(50); Outer kept = move o; }
union Slot { empty; full(move Pair value); }
void payload() { Slot slot = Slot.full(pair(80)); }
struct Owner { Pair pair; R extra; deinit(move self) { print(1000); R taken = move self.pair.left; } }
void consuming() { Owner owner = Owner { pair = pair(90), extra = R { id = 93 } }; }
i32 main(&in str[] arguments) {
    whole(); partial(); conditional(true); conditional(false);
    try { raising(true); } catch Fault { print(99); }
    try { raising(false); } catch Fault { print(99); }
    moved_whole(); payload(); consuming();
    i32 which = 0;
    while (which < 3) {
        try { two_errors(which); } catch Fault { print(101); } catch Other failure { print(failure.code); }
        which = which + 1;
    }
    return 0;
}
'''


ASSIGNMENTS = RESOURCES + '''
R make(i32 seed) { print(seed); return R { id = seed + 10 }; }
R fail_make(i32 seed) raises Fault { print(seed); raise Fault { }; }
R wrap(move R inner) { print(inner.id); return R { id = inner.id + 100 }; }
void reads_old() { R r = R { id = 1 }; r = make(r.id); }
void raises_new() raises Fault { R r = R { id = 2 }; r = fail_make(r.id); }
void field_reads_old() { Pair p = pair(30); p.right = make(p.right.id); }
void moves_old() { Pair p = pair(40); p.right = wrap(p.right); print(0); }
i32 main(&in str[] arguments) {
    reads_old();
    try { raises_new(); } catch Fault { print(99); }
    field_reads_old(); moves_old();
    return 0;
}
'''


PARTIAL_AGGREGATES = RESOURCES + '''
union Both { none; two(move R a, move R b); }
struct Mixed { i32 a; R b; i32 c; }
R make(i32 id) { print(id); return R { id = id }; }
R fail_make() raises Fault { raise Fault { }; }
i32 fail_value() raises Fault { raise Fault { }; }
i32 side(i32 value) { print(value); return value; }
void field_raises() raises Fault { Pair p = Pair { left = make(2), right = fail_make(), tag = 0 }; print(0); }
void payload_raises() raises Fault { Both b = Both.two(make(3), fail_make()); print(0); }
void nested_raises() raises Fault {
    Pair p = Pair { left = make(4), right = R { id = fail_value() }, tag = 0 };
    print(0);
}
void source_order() { Mixed m = Mixed { c = side(10), b = make(11), a = side(12) }; print(m.a); }
i32 main(&in str[] arguments) {
    try { field_raises(); } catch Fault { print(91); }
    try { payload_raises(); } catch Fault { print(92); }
    try { nested_raises(); } catch Fault { print(93); }
    source_order();
    return 0;
}
'''


def native_outputs(test, source):
    """Run `source` on the interpreter, then require the same output natively."""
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
        for backend in ("llvm",):
            for optimization in (0, 2):
                with test.subTest(backend=backend, optimization=optimization):
                    executable = Path(directory) / f"{backend}-{optimization}"
                    driver.emit_executable(
                        driver.lower_backend_program(deepcopy(frontend)), entry,
                        CompilationOptions(backend=backend, optimization=optimization,
                                           output=executable))
                    result = subprocess.run([executable], capture_output=True, text=True, timeout=10)
                    test.assertEqual((0, expected, ""), (result.returncode, result.stdout, result.stderr))
        return expected


def calls(node):
    """Names of every called function or method below a HIR node."""
    found = []
    stack = [node]
    while stack:
        item = stack.pop()
        if isinstance(item, list):
            stack.extend(item)
            continue
        if not is_dataclass(item):
            continue
        if isinstance(item, HIRCallExpression):
            found.append(item.target.name)
        stack.extend(getattr(item, field.name) for field in fields(item))
    return found


class DropFunctionTests(unittest.TestCase):
    maxDiff = None
    def test_destruction_matches_interpreter_on_native_backends(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "drops.jack"
            entry.write_text(PROGRAM)
            driver = CompilerDriver(print_handler=None)
            frontend = driver.compile_frontend(entry, CompilationOptions())
            output = io.StringIO()
            with redirect_stdout(output):
                status = Interpreter().eval_hir_program(deepcopy(frontend.program), ["drops"])
            self.assertEqual(0, status)
            expected = output.getvalue()
            # Every resource is destroyed exactly once, except moved-into-consume values.
            self.assertIn("self.id = 93", expected)
            for backend in ("llvm",):
                for optimization in (0, 2):
                    with self.subTest(backend=backend, optimization=optimization):
                        executable = Path(directory) / f"{backend}-{optimization}"
                        driver.emit_executable(
                            driver.lower_backend_program(deepcopy(frontend)), entry,
                            CompilationOptions(backend=backend, optimization=optimization,
                                               output=executable))
                        result = subprocess.run([executable], capture_output=True, text=True, timeout=10)
                        self.assertEqual((0, expected, ""),
                                         (result.returncode, result.stdout, result.stderr))

    def test_assignment_destroys_the_old_value_after_evaluating_the_new_one(self):
        expected = native_outputs(self, ASSIGNMENTS).splitlines()
        # The new value is computed before the old one is destroyed ...
        self.assertEqual(["seed = 1", "self.id = 1"], expected[:2])
        # ... a raising right-hand side leaves the old value to error cleanup, once ...
        self.assertEqual(1, expected.count("self.id = 2"))
        # ... overwritten owned fields are destroyed, and moved-out ones are not.
        self.assertIn("self.id = 32", expected)
        self.assertEqual(["inner.id = 42", "self.id = 42", "0 = 0"],
                         expected[expected.index("inner.id = 42"):expected.index("inner.id = 42") + 3])

    def test_raising_operands_destroy_values_already_built_for_the_aggregate(self):
        self.assertEqual([
            "id = 2", "self.id = 2", "91 = 91",
            "id = 3", "self.id = 3", "92 = 92",
            "id = 4", "self.id = 4", "93 = 93",
            # Operands run in source order, not declaration order.
            "value = 10", "id = 11", "value = 12", "m.a = 12", "self.id = 11",
        ], native_outputs(self, PARTIAL_AGGREGATES).splitlines())

    def test_whole_values_use_one_generated_destructor(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "drops.jack"
            entry.write_text(PROGRAM)
            driver = CompilerDriver(print_handler=None)
            program = driver.compile_backend_program(entry, CompilationOptions()).program
        functions = {declaration.name: declaration for declaration in program.declarations
                     if isinstance(declaration, HIRFunctionDeclaration)}
        drops = {name for name in functions if name.startswith("$jack$drop$")}
        outer_drop = next(name for name in drops if "Outer" in name)
        # A whole aggregate is one call, not an inline expansion of its fields.
        whole = calls(functions["whole"].body)
        self.assertEqual(1, whole.count(outer_drop))
        self.assertNotIn("R.deinit", whole)
        # A partial move expands only the moved path: the pair's fields, not the
        # untouched extra field's nested parts.
        partial = calls(functions["partial"].body)
        self.assertNotIn(outer_drop, partial)
        self.assertEqual(3, partial.count("R.deinit"))
        self.assertFalse(any(name in drops for name in partial))
        # Generated destructors are shared and destroy fields through other ones.
        outer = calls(functions[outer_drop].body)
        self.assertEqual(["R.deinit"], [name for name in outer if name == "R.deinit"])
        self.assertEqual(1, sum(1 for name in outer if name in drops))

    def test_one_error_cleanup_serves_every_raised_error(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "drops.jack"
            entry.write_text(PROGRAM)
            program = CompilerDriver(print_handler=None).compile_backend_program(
                entry, CompilationOptions()).program
        function = next(declaration for declaration in program.declarations
                        if isinstance(declaration, HIRFunctionDeclaration)
                        and declaration.name == "two_errors")
        guards = [statement for statement in function.body if isinstance(statement, HIRErrorCleanup)]
        # `either` raises Fault and Other; both share one cleanup copy.
        self.assertEqual(1, len(guards))
        self.assertEqual(1, sum(1 for name in calls(guards[0].cleanup) if name.startswith("$jack$drop$")))

    def test_error_cleanup_cannot_raise(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "drops.jack"
            entry.write_text(PROGRAM)
            program = CompilerDriver(print_handler=None).compile_backend_program(
                entry, CompilationOptions()).program
        function = next(declaration for declaration in program.declarations
                        if isinstance(declaration, HIRFunctionDeclaration)
                        and declaration.name == "two_errors")
        guard = next(statement for statement in function.body if isinstance(statement, HIRErrorCleanup))
        raise_statement = next(statement for statement in next(
            declaration for declaration in program.declarations
            if isinstance(declaration, HIRFunctionDeclaration) and declaration.name == "fail"
        ).body[0].branches[0].body if isinstance(statement, HIRRaise))
        broken = replace(guard, cleanup=[*guard.cleanup, raise_statement])
        function_index = program.declarations.index(function)
        body = [broken if statement is guard else statement for statement in function.body]
        declarations = list(program.declarations)
        declarations[function_index] = replace(function, body=body)
        with self.assertRaisesRegex(HIRValidationError, "cannot raise"):
            validate_backend_hir(replace(program, declarations=declarations))


if __name__ == "__main__":
    unittest.main()
