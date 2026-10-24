"""Generated destructors and precise drop expansion in native cleanup lowering.

Arrays of resources are not compared here: resources declared without an
initializer are treated inconsistently by stage 0 (see the type-checking
document), so element assignment differs between the interpreter and native
code independently of cleanup lowering.
"""

from copy import deepcopy
from dataclasses import fields, is_dataclass
import io
from contextlib import redirect_stdout
from pathlib import Path
import subprocess
import tempfile
import unittest

from jack.compiler_driver import CompilationOptions, CompilerDriver
from jack.hir_nodes import HIRCallExpression, HIRFunctionDeclaration
from jack.interpreter import Interpreter


RESOURCES = '''
struct R { i32 id; deinit(move self) { print(self.id); } }
struct Pair { R left; R right; i32 tag; }
struct Outer { Pair pair; R extra; }
struct Fault { }
void consume(move R r) { }
void fail(bool really) raises Fault { if (really) { raise Fault { }; } }
Pair pair(i32 base) { return Pair { left = R { id = base + 1 }, right = R { id = base + 2 }, tag = 0 }; }
Outer outer(i32 base) { return Outer { pair = pair(base), extra = R { id = base + 3 } }; }
'''

PROGRAM = RESOURCES + '''
void whole() { Outer o = outer(0); }
void partial() { Outer o = outer(10); consume(o.pair.left); }
void conditional(bool take) { Outer o = outer(20); if (take) { consume(o.pair.right); } }
void raising(bool really) raises Fault { Outer o = outer(30); Pair other = pair(40); fail(really); print(0); }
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
    return 0;
}
'''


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
            for backend in ("c", "llvm"):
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


if __name__ == "__main__":
    unittest.main()
