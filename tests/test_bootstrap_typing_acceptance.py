from pathlib import Path
import subprocess
import tempfile
import unittest

from jack.compiler_driver import CompilationOptions
from tests.bootstrap_artifacts import artifacts, ROOTS
from tests.bootstrap_interpreter_runner import run_hir_isolated


TABLE_INVARIANTS = '''
import bootstrap.types;
import bootstrap.type_model;
import bootstrap.project;
import bootstrap.frontend;
import bootstrap.names;
import bootstrap.source;
import bootstrap.syntax;
import bootstrap.parser;
import bootstrap.diagnostics;
import std.collections.arena;
import std.collections.vector;
import std.memory;
import std.string;

i32 run() raises CapacityError, LayoutError, AllocationError, BoundsError,
    ProjectReferenceError, FrontendReferenceError, NameReferenceError,
    SourceMapError, ArenaHandleError, SyntaxValidationError {
    ProjectBuilder builder = project_builder();
    ProjectOptions options = project_options();
    DiagnosticBag diagnostics(usize(1));
    SystemAllocator allocator;
    String(SystemAllocator) text(allocator, "i32 value = 1; i32 second = 2;");
    ParsedFileId file = builder.parse_source("fixture.jack", text, diagnostics,
        options.parser_options());
    NameId integer_name = builder.intern("i32");
    FrontendProject project = finish_project(builder);
    NodeRef node = project.frontend().root(file, usize(0));
    TypeTables tables = type_tables(project.identity_value());
    bool rejected = false;
    try { tables.intern(TypeShape.primitive(integer_name)); }
    catch BoundsError { rejected = true; }
    if (rejected == false) { return 15; }
    rejected = false;
    try { tables.enter_bodies(project.identity_value()); }
    catch ProjectReferenceError { rejected = true; }
    if (rejected == false) { return 1; }
    tables.prepare(project);
    rejected = false;
    try { tables.prepare(project); }
    catch ProjectReferenceError { rejected = true; }
    if (rejected == false) { return 2; }
    if (tables.has_result(node)) { return 3; }
    rejected = false;
    try { tables.result_for(node); }
    catch ProjectReferenceError { rejected = true; }
    if (rejected == false) { return 4; }
    tables.record(node, TypeResult.deferred(TypeDeferred.computed_type), false, false);
    tables.add_pending(node, TypeDeferred.computed_type);
    if (tables.pending_count() != usize(1)) { return 5; }
    if (tables.has_result(node) == false) { return 6; }
    ProjectBuilder other_builder = project_builder();
    NameId other_integer_name = other_builder.intern("i32");
    FrontendProject other = finish_project(other_builder);
    TypeTables foreign = type_tables(other.identity_value());
    foreign.prepare(other);
    TypeId foreign_type = foreign.intern(TypeShape.primitive(other_integer_name));
    TypeTables invalid = type_tables(project.identity_value());
    invalid.prepare(project);
    invalid.enter_bodies(project.identity_value());
    invalid.intern(TypeShape.array(foreign_type, usize(1)));
    invalid.finish_bodies(project.identity_value());
    rejected = false;
    try { validate_typed_tables(project, invalid); }
    catch ProjectReferenceError { rejected = true; }
    if (rejected == false) { return 16; }
    rejected = false;
    try { foreign.has_result(node); }
    catch BoundsError { rejected = true; }
    if (rejected == false) { return 7; }
    tables.enter_bodies(project.identity_value());
    TypeTables moved = move tables;
    if (moved.has_result(node) == false || moved.pending_count() != usize(1)) {
        return 8;
    }
    TypeId integer_type = moved.intern(TypeShape.primitive(integer_name));
    moved.record(node, TypeResult.known(integer_type), true, true);
    if (moved.pending_count() != usize(0)) { return 11; }
    NodeRef second = project.frontend().root(file, usize(1));
    moved.record(second, TypeResult.deferred(TypeDeferred.computed_type), true, true);
    moved.add_pending(node, TypeDeferred.computed_type);
    moved.add_pending(node, TypeDeferred.computed_type);
    if (moved.pending_count() != usize(2)) { return 14; }
    moved.resolve_obligations(second, TypeCheckKind.expression);
    moved.add_pending(node, TypeDeferred.computed_type);
    if (moved.pending_count() != usize(1)) { return 12; }
    moved.resolve_obligations(node, TypeCheckKind.expression);
    if (moved.pending_count() != usize(0)) { return 13; }
    moved.finish_bodies(project.identity_value());
    rejected = false;
    try { moved.intern(TypeShape.primitive(integer_name)); }
    catch BoundsError { rejected = true; }
    if (rejected == false) { return 17; }
    rejected = false;
    try { moved.record(node, TypeResult.deferred(TypeDeferred.computed_type), false, false); }
    catch BoundsError { rejected = true; }
    if (rejected == false) { return 9; }
    rejected = false;
    try { moved.finish_bodies(project.identity_value()); }
    catch ProjectReferenceError { rejected = true; }
    if (rejected == false) { return 10; }
    return 0;
}
i32 main(&in str[] arguments) {
    try { return run(); }
    catch CapacityError { return 40; }
    catch LayoutError { return 41; }
    catch AllocationError { return 42; }
    catch BoundsError { return 43; }
    catch ProjectReferenceError { return 44; }
    catch FrontendReferenceError { return 45; }
    catch NameReferenceError { return 46; }
    catch SourceMapError { return 47; }
    catch ArenaHandleError { return 48; }
    catch SyntaxValidationError { return 49; }
}
'''


class BootstrapTypingAcceptanceTests(unittest.TestCase):
    def test_intrinsic_categories_match_all_runtimes_and_optimized_backends(self):
        fixtures = (
            ("module app; struct Record { i32 value; } usize check() { "
             "return sizeof(&in Record) + alignof(*in Record); }", 0),
            ("module app; struct Box(comptime type T) { T value; } "
             "usize check() { return sizeof(Box); }", 1),
            ("module app; i32 target() { return 1; } "
             "i32 check() { return len(target); }", 1),
            ("module app; usize check(comptime type T) { return sizeof(T); }", 3),
        )
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "intrinsics.jack"
            program = artifacts.hir(options=CompilationOptions(module_roots=ROOTS))
            for index, (source, status) in enumerate(fixtures):
                with self.subTest(index=index):
                    entry.write_text(source)
                    arguments = ["jack-bootstrap", "--check-types", "--diagnostic-format", "stable", str(entry)]
                    expected = run_hir_isolated(program, arguments, timeout=180,
                                                label=f"intrinsic categories {index}")
                    self.assertEqual(status, expected[0], expected)
                    for optimization in (0, 2):
                        for backend in ("c", "llvm"):
                            executable = artifacts.executable(options=CompilationOptions(
                                backend=backend, optimization=optimization, module_roots=ROOTS)).output_path
                            result = subprocess.run([str(executable), *arguments[1:]],
                                                    capture_output=True, text=True, timeout=30)
                            self.assertEqual(expected, (result.returncode, result.stdout, result.stderr))

    def test_generic_arity_matches_interpreter_c_and_llvm(self):
        fixtures = (
            ("module app; interface Marker {} struct Box(comptime type T) { T item; } "
             "Box implements Marker {}", 1),
            ("module app; struct Box(comptime type T) { T item; } "
             "struct Holder(comptime type T) { T item; } "
             "void check(&in Holder(Box) value) {}", 1),
            ("module app; struct Fault(comptime type T) { T value; } "
             "void fail() raises Fault {}", 1),
            ("module app; struct Box(comptime type T) { T item; } "
             "struct Holder(comptime type T) { T item; } "
             "void check(&in Holder(Box(i32)) value) { i32 result = value.item.item; }", 3),
        )
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "arity.jack"
            for index, (source, status) in enumerate(fixtures):
                with self.subTest(index=index):
                    entry.write_text(source)
                    arguments = ["jack-bootstrap", "--check-types", "--diagnostic-format", "stable", str(entry)]
                    expected = run_hir_isolated(artifacts.hir(options=CompilationOptions(module_roots=ROOTS)),
                                               arguments, timeout=180, label=f"generic arity {index}")
                    self.assertEqual(status, expected[0], expected)
                    for backend in ("c", "llvm"):
                        executable = artifacts.executable(options=CompilationOptions(
                            backend=backend, module_roots=ROOTS)).output_path
                        result = subprocess.run([str(executable), *arguments[1:]],
                                                capture_output=True, text=True, timeout=30)
                        self.assertEqual(expected, (result.returncode, result.stdout, result.stderr))

    def test_implementation_self_matches_interpreter_c_and_llvm(self):
        # Conformance is a later phase, so valid implementations report status 3.
        fixtures = (
            ("module app; interface Reader { i32 read(&in self); } "
             "struct Record { i32 value; } Record implements Reader { "
             "i32 read(&in self) { return self.value; } }", 3),
            ("module app; interface Reader { i32 read(&in self); } "
             "struct Record { i32 value; } Record implements Reader { "
             "i32 read(&in self) { self.value = 1; return self.value; } }", 1),
            ("module app; interface Equal { bool equals(&in self, &in Self other); } "
             "struct Record { i32 value; } Record implements Equal { "
             "bool equals(&in self, &in Self other) { return self.value == other.value; } }", 3),
            ("module app; interface Reader { &in Self identity(&in self); } "
             "struct Box(comptime type T) { T item; } "
             "Box(comptime type U) implements Reader { "
             "&in Self identity(&in self) { return &in self; } }", 3),
            ("module app; interface Reader { i32 read(&in self); } "
             "Self implements Reader { i32 read(&in self) { return 0; } }", 1),
            ("module app; interface Reader { i32 read(&in self); } "
             "struct Box(comptime type T) { T item; } "
             "Box(i32) implements Reader { i32 read(&in self) { return 0; } }", 1),
        )
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "implementation.jack"
            for index, (source, status) in enumerate(fixtures):
                with self.subTest(index=index):
                    entry.write_text(source)
                    arguments = ["jack-bootstrap", "--check-types", "--diagnostic-format", "stable", str(entry)]
                    expected = run_hir_isolated(artifacts.hir(options=CompilationOptions(module_roots=ROOTS)),
                                               arguments, timeout=180, label=f"implementation Self {index}")
                    self.assertEqual(status, expected[0], expected)
                    for backend in ("c", "llvm"):
                        executable = artifacts.executable(options=CompilationOptions(
                            backend=backend, module_roots=ROOTS)).output_path
                        result = subprocess.run([str(executable), *arguments[1:]],
                                                capture_output=True, text=True, timeout=30)
                        self.assertEqual(expected, (result.returncode, result.stdout, result.stderr))

    def test_optimized_concrete_checking_matches_native_backends(self):
        fixtures = (
            ("module app; struct Resource { deinit(move self) {} } "
             "void accept(comptime type T, T value) {} "
             "void check() { Resource value; accept(Resource, value); }", 1),
            ("module app; struct Resource { deinit(move self) {} } "
             "void check() { Resource value; value.deinit(); }", 1),
            ("module app; union Choice { first(i32 value); second; } "
             "i32 choose(&in Choice value) { "
             "return match (value) { .first(item) => item, .second => 0, }; }", 0),
            ("module app; void check(comptime type T, T value) { "
             "i32 dependent = value; bool invalid = 42; }", 1),
            ("module app; void maybe() raises {} i32 incomplete() raises { maybe(); }", 1),
            ("module app; struct Fault {} void maybe() raises {} i32 depends() raises { "
             "try { maybe(); return 1; } catch Fault {} }", 3),
        )
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "optimized.jack"
            for source, status in fixtures:
                entry.write_text(source)
                expected = None
                for backend in ("c", "llvm"):
                    executable = artifacts.executable(options=CompilationOptions(
                        backend=backend, optimization=2, module_roots=ROOTS)).output_path
                    result = subprocess.run(
                        [str(executable), "--dump", "types", "--diagnostic-format", "stable", str(entry)],
                        capture_output=True, text=True, timeout=30,
                    )
                    actual = (result.returncode, result.stdout, result.stderr)
                    self.assertEqual(status, result.returncode, result.stderr)
                    if expected is None:
                        expected = actual
                    else:
                        self.assertEqual(expected, actual)

    def test_checked_tables_reject_phase_and_identity_misuse(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "tables.jack"
            entry.write_text(TABLE_INVARIANTS)
            options = CompilationOptions(module_roots=ROOTS)
            expected = run_hir_isolated(artifacts.hir(entry, options=options),
                                       ["tables-test"], timeout=180,
                                       label="type-table invariants")
            self.assertEqual((0, "", ""), expected)
            for backend in ("c", "llvm"):
                with self.subTest(backend=backend):
                    executable = artifacts.executable(entry, options=CompilationOptions(
                        backend=backend, module_roots=ROOTS)).output_path
                    result = subprocess.run([executable], capture_output=True,
                                            text=True, timeout=30)
                    self.assertEqual(expected,
                                     (result.returncode, result.stdout, result.stderr))

    def test_contextual_checker_matches_interpreter_c_and_llvm(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "parity.jack"
            for source, status in (
                ("module app; struct Resource { deinit(move self) {} } "
                 "void accept(comptime type T, T value) {} "
                 "void check() { Resource value; accept(Resource, value); }", 1),
                ("module app; struct Resource { deinit(move self) {} } "
                 "union Choice(comptime type T) { item(T value); } "
                 "void check() { Resource value; Choice(Resource) choice = Choice(Resource).item(value); }", 1),
                ("module app; struct Resource { deinit(move self) {} } "
                 "void check() { Resource value; value.deinit(); }", 1),
                ("module app; u8 narrow() { u8 value = 42; return 7; }", 0),
                ("module app; bool flag = 42;", 1),
                ("module app; union Choice { first; second; } "
                 "i32 choose(&in Choice value) { "
                 "return match (value) { .first => 1, .second => 2, }; }", 0),
                ("module app; struct Box(comptime type T: Copyable) { T item; } "
                 "void build() { Box(i32) value = Box(i32) { item = 1 }; }", 3),
                ("module app; void inspect(&in i32[] values) {} "
                 "void slice(&in i32[] values) { inspect(values[..]); }", 0),
                ("module app; union Choice { first(i32 value); second; } "
                 "i32 choose(&in Choice value) { "
                 "return match (value) { .first(item) => item, .second => 0, }; }", 0),
                ("module app; void check(comptime type T, T value) { "
                 "i32 dependent = value; bool same = value == value; }", 3),
                ("module app; union Choice { first; second; } "
                 "bool same(Choice a, Choice b) { return a == b; }", 0),
                ("module app; unsafe i32 read(?*in i32 pointer) { "
                 "if (pointer == null) { return 0; } return *pointer; }", 0),
                ("module app; struct Resource { deinit(move self) {} } "
                 "void consume(Resource value) {}", 1),
                ("module app; struct Fault {} i32 fail() raises Fault { raise Fault {}; } "
                 "i32 check() { try { return fail(); } catch Fault { return 0; } }", 0),
                ("module app; void maybe() raises {} i32 incomplete() raises { maybe(); }", 1),
                ("module app; struct Fault {} void maybe() raises {} i32 depends() raises { "
                 "try { maybe(); return 1; } catch Fault {} }", 3),
            ):
                with self.subTest(source=source):
                    entry.write_text(source)
                    arguments = ["jack-bootstrap", "--dump", "types",
                                 "--diagnostic-format", "stable", str(entry)]
                    expected = run_hir_isolated(
                        artifacts.hir(), arguments, timeout=180, label="type-check parity")
                    self.assertEqual(status, expected[0])
                    for backend in ("c", "llvm"):
                        executable = artifacts.executable(options=CompilationOptions(
                            backend=backend, module_roots=ROOTS)).output_path
                        result = subprocess.run([str(executable), *arguments[1:]],
                                                capture_output=True, text=True, timeout=30)
                        self.assertEqual(expected,
                                         (result.returncode, result.stdout, result.stderr))
