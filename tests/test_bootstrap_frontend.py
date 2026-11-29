from copy import deepcopy
import io
import subprocess
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

from jack.compiler_driver import CompilationOptions, CompilerDriver
from jack.interpreter import Interpreter
from jack.runtime_externs import default_runtime_externs, malloc
from tests.fatal_probes import interpreted_fatal_error, native_fatal_error


ROOT = Path(__file__).resolve().parents[1]
SELFHOST = ROOT / 'selfhost'

# The harness treats storage and bounds failures as the bootstrap does (D22,
# E7): they end the program, so only recoverable errors are listed.
PRELUDE = '''
import bootstrap.frontend;
import bootstrap.source;
import bootstrap.syntax;
import bootstrap.lexer;
import bootstrap.parser;
import bootstrap.diagnostics;
import std.collections.vector;
import std.collections.arena;
import std.memory;
import bootstrap.memory;
import std.string;

fatal StorageError, BoundsError;

SourceId add_text(&inout FrontendContext context, str text) {
    Memory allocator = context.memory();
    String(Memory) source(allocator, text);
    return context.add_source("fixture.jack", source);
}
Vector(Token, Memory) tokenize(&in FrontendContext context, SourceId source) {
    &in SourceMap sources = context.source_map();
    &in u8[] bytes = sources.bytes(source);
    Memory allocator = context.memory();
    return lex(Memory, source, bytes, allocator);
}
ParsedFileId parse_source(&inout FrontendContext context, SourceId source,
    &inout DiagnosticBag diagnostics) raises ParseFailed {
    Vector(Token, Memory) tokens = tokenize(context, source);
    return parse_strict(context, source, tokens, diagnostics);
}
bool is_variable(&in FrontendContext context, NodeRef reference) {
    &in SyntaxNode node = context.node(reference);
    return node.kind() == SyntaxKind.variable_declaration;
}
'''

# A probe named by the first argument runs where the program checks that
# rejection and must end it with a fatal error; the code it returns otherwise
# says which check failed.
MAIN = '''
i32 main(&in str[] arguments) {
    str probe = "";
    if (len(arguments) > usize(1)) { probe = arguments[1]; }
    try { return run(probe); }
    catch ParseFailed { return 17; }
}
'''

IDENTITIES = '''
// Builds the tree a probe names, which the builder accepts but validation must
// reject; false when the probe names no tree.
bool validate_invalid_tree(&in FrontendContext context, SourceId source, str probe) {
    Vector(Token, Memory) tokens = tokenize(context, source);
    SyntaxBuilder builder(context.memory(), source, tokens);
    SourceSpan span = source_span(source, usize(0), usize(1), usize(1), usize(1));
    ArenaHandle(SyntaxNode) root;
    if (probe == "tree-missing-child") {
        root = builder.insert(make_syntax_node(span, SyntaxData.print_statement(NodeLink.absent)));
    } elif (probe == "tree-wrong-child-kind") {
        ArenaHandle(SyntaxNode) child = builder.insert(make_syntax_node(span, SyntaxData.module_declaration(span)));
        root = builder.insert(make_syntax_node(span, SyntaxData.print_statement(NodeLink.present(child))));
    } elif (probe == "tree-shared-child") {
        ArenaHandle(SyntaxNode) child = builder.insert(make_syntax_node(span, SyntaxData.name_expression(span)));
        ArenaHandle(SyntaxNode) binary = builder.insert(make_syntax_node(span,
            SyntaxData.binary_expression(span, SyntaxOperator.add,
                NodeLink.present(child), NodeLink.present(child))));
        root = builder.insert(make_syntax_node(span, SyntaxData.print_statement(NodeLink.present(binary))));
    } elif (probe == "tree-span-outside-source") {
        SourceSpan outside = source_span(source, usize(1), usize(2), usize(1), usize(2));
        ArenaHandle(SyntaxNode) child = builder.insert(make_syntax_node(outside, SyntaxData.name_expression(outside)));
        root = builder.insert(make_syntax_node(span, SyntaxData.print_statement(NodeLink.present(child))));
    } elif (probe == "tree-invalid-node") {
        root = builder.insert(make_syntax_node(span, SyntaxData.invalid_statement));
    } else {
        return false;
    }
    builder.append_root(root);
    ParsedFile file(builder);
    &in SourceMap sources = context.source_map();
    validate_syntax(sources, file);
    return true;
}

i32 run(str probe) raises ParseFailed {
    ArenaAllocator arena(usize(4096));
    defer arena.deinit();
    Memory memory(arena);
    FrontendContext first = frontend_context(memory);
    FrontendContext second = frontend_context(memory);
    SourceId source = add_text(first, "i32 first = 1;");
    SourceId other = add_text(second, "i32 other = 2;");
    if (source.equals(other)) { return 22; }
    DiagnosticBag diagnostics(memory, usize(1));
    if (validate_invalid_tree(first, source, probe)) { return 24; }
    Vector(Token, Memory) missing_eof = tokenize(first, source);
    missing_eof.pop();
    if (probe == "missing-eof") { parse_strict(first, source, missing_eof, diagnostics); return 23; }
    ParsedFileId original = parse_source(first, source, diagnostics);
    NodeRef reference = first.root(original, usize(0));
    ParsedFileId reparse = parse_source(first, source, diagnostics);
    if (original.equals(reparse)) { return 1; }
    ParsedFileId other_file = parse_source(second, other, diagnostics);
    if (probe == "foreign-file") { second.file(original); return 2; }
    if (probe == "foreign-node") { second.node(reference); return 3; }
    if (probe == "foreign-source") { tokenize(first, other); return 4; }
    FrontendContext moved = first;
    if (is_variable(moved, reference) == false) { return 5; }
    if (probe == "missing-root") { moved.root(original, usize(1)); return 6; }
    Diagnostic existing = locationless_diagnostic(memory, DiagnosticSeverity.error, "test.existing", "existing");
    diagnostics.add(existing);
    parse_source(moved, source, diagnostics);
    SourceId invalid = add_text(moved, "i32 broken = ;");
    usize files_before = moved.file_count();
    try { parse_source(moved, invalid, diagnostics); return 7; }
    catch ParseFailed { }
    try { parse_source(moved, invalid, diagnostics); return 8; }
    catch ParseFailed { }
    if (files_before != moved.file_count() || diagnostics.omitted() == usize(0)) { return 9; }
    Vector(Token, Memory) tokens = tokenize(moved, invalid);
    ParsedFileId recovered = parse_recovering(moved, invalid, tokens, diagnostics);
    if (moved.file_count() != files_before + usize(1)) { return 20; }
    SourceId deep = add_text(moved, "i32 value = (((1)));");
    Vector(Token, Memory) deep_tokens = tokenize(moved, deep);
    ParserOptions options(usize(2));
    try { parse_strict_with_options(moved, deep, deep_tokens, diagnostics, options); return 21; }
    catch ParseFailed { }
    return 0;
}
'''

# What each probe is rejected with, and where it becomes fatal.
REJECTIONS = {
    'tree-missing-child': ('SyntaxValidationError', 'validate_link'),
    'tree-wrong-child-kind': ('SyntaxValidationError', 'validate_edge'),
    'tree-shared-child': ('SyntaxValidationError', 'validate_syntax'),
    'tree-span-outside-source': ('SyntaxValidationError', 'validate_edge'),
    'tree-invalid-node': ('SyntaxValidationError', 'validate_payload'),
    'missing-eof': ('SourceMapError', 'build_recovering_with_options'),
    'foreign-source': ('SourceMapError', 'SourceMap.bytes'),
    'foreign-file': ('FrontendReferenceError', 'FrontendContext.file'),
    'foreign-node': ('FrontendReferenceError', 'FrontendContext.file'),
    'missing-root': ('BoundsError', 'SyntaxBuilder.root'),
}

ALLOCATION_FAILURE = '''
extern "c" void arm_failure();
i32 run(str probe) raises ParseFailed {
    ArenaAllocator arena(usize(4096));
    defer arena.deinit();
    Memory memory(arena);
    FrontendContext context = frontend_context(memory);
    SourceId source = add_text(context, "void f(i32 value) { print(value + 1); }");
    DiagnosticBag diagnostics(memory, usize(4));
    Vector(Token, Memory) tokens = tokenize(context, source);
    arm_failure();
    parse_strict(context, source, tokens, diagnostics);
    return 0;
}
'''


class BootstrapFrontendTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory()
        cls.root = Path(cls.temporary.name)
        cls.entry = cls.root / 'identities.jack'
        cls.entry.write_text(PRELUDE + IDENTITIES + MAIN)
        cls.driver = CompilerDriver(print_handler=None)
        cls.options = CompilationOptions(module_roots=(SELFHOST,))
        # One frontend serves the interpreter and every native build.
        cls.frontend = cls.driver.compile_frontend(cls.entry, cls.options)
        failure = cls.root / 'failure.jack'
        failure.write_text(PRELUDE + ALLOCATION_FAILURE + MAIN)
        cls.failure_program = cls.driver.compile_hir(failure, cls.options)

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def test_context_identity_movement_reparse_and_strict_diagnostics(self):
        program = deepcopy(self.frontend.program)
        with redirect_stdout(io.StringIO()):
            status = Interpreter(externs=default_runtime_externs()).eval_hir_program(
                program, ['fixture'])
        self.assertEqual(0, status)
        for name, error in REJECTIONS.items():
            with self.subTest(probe=name):
                self.assertEqual(
                    error, interpreted_fatal_error(self, program, ['fixture', name]))
        for backend, optimization in [('llvm', 0), ('llvm', 2)]:
            with self.subTest(backend=backend, optimization=optimization):
                executable = self.root / f'identity-{backend}-{optimization}'
                self.driver.emit_executable(
                    self.driver.lower_backend_program(deepcopy(self.frontend)), self.entry,
                    CompilationOptions(backend=backend, optimization=optimization,
                                       output=executable, module_roots=(SELFHOST,)))
                result = subprocess.run([executable], capture_output=True, text=True, timeout=20)
                self.assertEqual((0, '', ''), (result.returncode, result.stdout, result.stderr))
                for name, error in REJECTIONS.items():
                    with self.subTest(probe=name):
                        self.assertEqual(error, native_fatal_error(self, executable, [name]))

    def test_parser_allocation_failures_are_fatal_and_release_every_allocation(self):
        # Allocation failures are fatal in the bootstrap (D22, E7); the
        # deferred statements they leave through still free every chunk.
        failures = [None]
        for fail_at in failures:
            with self.subTest(fail_at=fail_at):
                pointers = []
                armed = False
                count = 0

                def arm():
                    nonlocal armed
                    armed = True

                def allocate(size):
                    nonlocal count
                    if armed:
                        count += 1
                        if count == fail_at:
                            return None
                    pointer = malloc(size)
                    pointers.append(pointer)
                    return pointer

                externs = {**default_runtime_externs(), 'malloc': allocate, 'arm_failure': arm}
                if fail_at is None:
                    with redirect_stdout(io.StringIO()):
                        status = Interpreter(externs=externs).eval_hir_program(
                            self.failure_program, ['failure'])
                    self.assertEqual(0, status)
                    failures.extend(range(1, count + 1))
                else:
                    error, _ = interpreted_fatal_error(
                        self, self.failure_program, ['failure'], externs)
                    self.assertEqual('AllocationError', error)
                self.assertTrue(pointers)
                self.assertTrue(all(not pointer.allocation.live for pointer in pointers))
        self.assertGreater(len(failures), 1)


if __name__ == '__main__':
    unittest.main()
