from pathlib import Path
import subprocess
import tempfile
import unittest

from jack.compiler_driver import CompilationOptions
from tests.bootstrap_artifacts import artifacts, ROOTS
from tests.bootstrap_interpreter_runner import run_hir_isolated, run_hir_isolated_all
from tests.fatal_probes import isolated_fatal_error, native_fatal_error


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
import bootstrap.memory;
import std.string;

fatal StorageError;

// A probe named by the first argument runs where the program checks that
// rejection and must end it with a fatal error (D22, E7); the code it returns
// otherwise says which check failed.
i32 run(str probe) {
    ArenaAllocator arena(usize(4096));
    defer arena.deinit();
    Memory memory(arena);
    ProjectBuilder builder = project_builder(memory);
    ProjectOptions options = project_options(memory);
    DiagnosticBag diagnostics(memory, usize(1));
    Memory allocator = memory;
    String(Memory) text(allocator, "i32 value = 1; i32 second = 2;");
    ParsedFileId file = builder.parse_source("fixture.jack", text, diagnostics,
        options.parser_options());
    NameId integer_name = builder.intern("i32");
    FrontendProject project = finish_project(builder);
    NodeRef node = project.frontend().root(file, usize(0));
    TypeTables tables = type_tables(project.identity_value(), memory);
    if (probe == "intern-before-prepare") {
        tables.intern(TypeShape.primitive(integer_name));
        return 15;
    }
    if (probe == "enter-bodies-before-prepare") {
        tables.enter_bodies(project.identity_value());
        return 1;
    }
    tables.prepare(project);
    if (probe == "prepare-twice") { tables.prepare(project); return 2; }
    if (tables.has_result(node)) { return 3; }
    if (probe == "result-before-record") { tables.result_for(node); return 4; }
    tables.record(node, TypeResult.deferred(TypeDeferred.computed_type), false, false);
    tables.add_pending(node, TypeDeferred.computed_type);
    if (tables.pending_count() != usize(1)) { return 5; }
    if (tables.has_result(node) == false) { return 6; }
    ProjectBuilder other_builder = project_builder(memory);
    NameId other_integer_name = other_builder.intern("i32");
    FrontendProject other = finish_project(other_builder);
    TypeTables foreign = type_tables(other.identity_value(), memory);
    foreign.prepare(other);
    TypeId foreign_type = foreign.intern(TypeShape.primitive(other_integer_name));
    TypeTables invalid = type_tables(project.identity_value(), memory);
    invalid.prepare(project);
    invalid.enter_bodies(project.identity_value());
    invalid.intern(TypeShape.array(foreign_type, usize(1)));
    invalid.finish_bodies(project.identity_value());
    if (probe == "foreign-type-in-tables") {
        validate_typed_tables(project, invalid);
        return 16;
    }
    if (probe == "node-of-another-project") { foreign.has_result(node); return 7; }
    tables.enter_bodies(project.identity_value());
    TypeTables moved = tables;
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
    if (probe == "intern-after-bodies") {
        moved.intern(TypeShape.primitive(integer_name));
        return 17;
    }
    if (probe == "record-after-bodies") {
        moved.record(node, TypeResult.deferred(TypeDeferred.computed_type), false, false);
        return 9;
    }
    if (probe == "finish-bodies-twice") {
        moved.finish_bodies(project.identity_value());
        return 10;
    }
    return 0;
}
i32 main(&in str[] arguments) {
    str probe = "";
    if (len(arguments) > usize(1)) { probe = arguments[1]; }
    return run(probe);
}
'''


# What each table probe is rejected with, and where it becomes fatal.
TABLE_REJECTIONS = {
    'intern-before-prepare': ('BoundsError', 'TypeTables.intern'),
    'enter-bodies-before-prepare': ('ProjectReferenceError', 'TypeTables.enter_bodies'),
    'prepare-twice': ('ProjectReferenceError', 'TypeTables.prepare'),
    'result-before-record': ('ProjectReferenceError', 'TypeTables.result_for'),
    'foreign-type-in-tables': ('ProjectReferenceError', 'TypeTables.shape'),
    'node-of-another-project': ('BoundsError', 'TypeTables.result_index'),
    'intern-after-bodies': ('BoundsError', 'TypeTables.intern'),
    'record-after-bodies': ('BoundsError', 'TypeTables.record_category'),
    'finish-bodies-twice': ('ProjectReferenceError', 'TypeTables.finish_bodies'),
}


class BootstrapTypingAcceptanceTests(unittest.TestCase):
    def assert_runtime_parity(self, fixtures, mode, label, optimizations=(0,)):
        """Each fixture has its status on the interpreter and the same result natively."""
        with tempfile.TemporaryDirectory() as directory:
            cases = []
            for index, (source, _) in enumerate(fixtures):
                entry = Path(directory) / f"fixture-{index}.jack"
                entry.write_text(source)
                cases.append(["jack-bootstrap", *mode, "--diagnostic-format", "stable", str(entry)])
            program = artifacts.hir(options=CompilationOptions(module_roots=ROOTS))
            results = run_hir_isolated_all(program, cases, label=label)
            executables = [
                artifacts.executable(options=CompilationOptions(
                    backend="llvm", optimization=optimization, module_roots=ROOTS)).output_path
                for optimization in optimizations
            ]
            for (source, status), arguments, expected in zip(fixtures, cases, results):
                with self.subTest(source=source):
                    self.assertEqual(status, expected[0], expected)
                    for executable in executables:
                        result = subprocess.run([str(executable), *arguments[1:]],
                                                capture_output=True, text=True, timeout=30)
                        self.assertEqual(expected, (result.returncode, result.stdout, result.stderr))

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
        self.assert_runtime_parity(fixtures, ("--check-types",), "intrinsic categories", optimizations=(0, 2))

    def test_generic_arity_matches_interpreter_and_llvm(self):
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
        self.assert_runtime_parity(fixtures, ("--check-types",), "generic arity")

    def test_implementation_self_matches_interpreter_and_llvm(self):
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
        self.assert_runtime_parity(fixtures, ("--check-types",), "implementation Self")

    def test_optimized_concrete_checking_matches_native_backends(self):
        fixtures = (
            ("module app; struct Resource { void deinit(&inout self) {} } "
             "void accept(comptime type T, T value) {} "
             "void check() { Resource value; accept(Resource, value); }", 3),
            ("module app; struct Resource { i32 id; void deinit(&inout self) {} } "
             "void check() { Resource value = Resource { id = 1 }; value.deinit(); }", 0),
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
                for backend in ("llvm",):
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
            program = artifacts.hir(entry, options=options)
            expected = run_hir_isolated(program, ["tables-test"], timeout=180,
                                       label="type-table invariants")
            self.assertEqual((0, "", ""), expected)
            for name, rejection in TABLE_REJECTIONS.items():
                with self.subTest(probe=name):
                    self.assertEqual(rejection, isolated_fatal_error(
                        self, program, ["tables-test", name], timeout=180, label=name))
            for backend in ("llvm",):
                with self.subTest(backend=backend):
                    executable = artifacts.executable(entry, options=CompilationOptions(
                        backend=backend, module_roots=ROOTS)).output_path
                    result = subprocess.run([executable], capture_output=True,
                                            text=True, timeout=30)
                    self.assertEqual(expected,
                                     (result.returncode, result.stdout, result.stderr))
                    for name, rejection in TABLE_REJECTIONS.items():
                        with self.subTest(probe=name):
                            self.assertEqual(rejection, native_fatal_error(
                                self, executable, [name]))

    def test_contextual_checker_matches_interpreter_and_llvm(self):
        fixtures = (
            ("module app; struct Resource { void deinit(&inout self) {} } "
             "void accept(comptime type T, T value) {} "
             "void check() { Resource value; accept(Resource, value); }", 3),
            ("module app; struct Resource { void deinit(&inout self) {} } "
             "union Choice(comptime type T) { item(T value); } "
             "void check() { Resource value; Choice(Resource) choice = Choice(Resource).item(value); }", 3),
            ("module app; struct Resource { i32 id; void deinit(&inout self) {} } "
             "void check() { Resource value = Resource { id = 1 }; value.deinit(); }", 0),
            ("module app; u8 narrow() { u8 value = 42; return 7; }", 0),
            ("module app; bool flag = 42;", 1),
            ("module app; union Choice { first; second; } "
             "i32 choose(&in Choice value) { "
             "return match (value) { .first => 1, .second => 2, }; }", 0),
            ("module app; struct Box(comptime type T) { T item; } "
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
            ("module app; struct Resource { void deinit(&inout self) {} } "
             "void consume(Resource value) {}", 0),
            ("module app; struct Fault {} i32 fail() raises Fault { raise Fault {}; } "
             "i32 check() { try { return fail(); } catch Fault { return 0; } }", 0),
            ("module app; void maybe() raises {} i32 incomplete() raises { maybe(); }", 1),
            ("module app; struct Fault {} void maybe() raises {} i32 depends() raises { "
             "try { maybe(); return 1; } catch Fault {} }", 3),
        )
        self.assert_runtime_parity(fixtures, ("--dump", "types"), "type-check parity")

