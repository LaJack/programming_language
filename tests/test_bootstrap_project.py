import io
import subprocess
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

from jack.compiler_driver import CompilationOptions, CompilerDriver
from jack.interpreter import Interpreter
from jack.runtime_externs import default_runtime_externs, malloc
from tests.bootstrap_interpreter_runner import run_hir_isolated
from tests.fatal_probes import (
    interpreted_fatal_error, isolated_fatal_error, native_fatal_error,
)


ROOT = Path(__file__).resolve().parents[1]

INTERNER = '''
import bootstrap.names;
import std.memory;
import bootstrap.memory;
import std.string;

fatal StorageError;

i32 run(str probe) {
    ArenaAllocator arena(usize(4096));
    defer arena.deinit();
    Memory memory(arena);
    NameInterner names = name_interner(memory);
    NameId empty = names.intern("");
    NameId first = names.intern("alpha");
    NameId again = names.intern("alpha");
    if (first.equals(again) == false) { return 1; }
    usize index = usize(0);
    while (index < usize(80)) {
        Memory allocator = memory;
        String(Memory) text(allocator, "name");
        text.append_usize(index);
        NameId id = names.intern(text.as_str());
        if (names.text(id) != text.as_str()) { return 2; }
        index = index + usize(1);
    }
    NameInterner moved = names;
    if (moved.text(first) != "alpha" || moved.text(empty) != "") { return 3; }
    NameId indexed = moved.at(usize(1));
    if (indexed.equals(first) == false) { return 4; }
    if (moved.len() != usize(82)) { return 5; }
    NameInterner other = name_interner(memory);
    NameId foreign = other.intern("alpha");
    NameId collision_left = other.intern("aA");
    NameId collision_right = other.intern("b!");
    if (collision_left.equals(collision_right)) { return 20; }
    if (other.text(collision_left) != "aA" || other.text(collision_right) != "b!") {
        return 21;
    }
    if (moved.contains(foreign)) { return 6; }
    if (probe == "foreign-name") { moved.text(foreign); return 7; }
    if (probe == "index-past-end") { moved.at(moved.len()); return 8; }
    index = usize(0);
    while (index < usize(80)) {
        Memory allocator = memory;
        String(Memory) text(allocator, "name");
        text.append_usize(index);
        NameId id = moved.intern(text.as_str());
        if (id.equals(moved.at(index + usize(2))) == false) { return 19; }
        index = index + usize(1);
    }
    return 0;
}
i32 main(&in str[] arguments) {
    str probe = "";
    if (len(arguments) > usize(1)) { probe = arguments[1]; }
    return run(probe);
}
'''

PATH_PROGRAM = '''
import std.path;
import std.io;
import std.string;
import std.memory;

i32 run(str input, str expected)
    raises IoError, Utf8Error, CapacityError, LayoutError, AllocationError {
    u8[1] tiny = [u8(77)];
    usize required = canonical_path_into(input, tiny[..]);
    if (required != len(expected) || tiny[0] != u8(77)) { return 1; }
    SystemAllocator resolved_allocator();
    String(SystemAllocator) resolved = canonical_path(SystemAllocator, input, resolved_allocator);
    defer resolved.deinit();
    if (resolved.as_str() != expected) { return 2; }
    bool rejected = false;
    try { SystemAllocator empty_allocator(); canonical_path(SystemAllocator, "", empty_allocator); }
    catch IoError { rejected = true; }
    if (rejected == false) { return 3; }
    rejected = false;
    try { SystemAllocator missing_allocator(); canonical_path(SystemAllocator, "missing-bootstrap-project-file", missing_allocator); }
    catch IoError { rejected = true; }
    if (rejected == false) { return 4; }
    return 0;
}
i32 main(&in str[] arguments) {
    try { return run(arguments[1], arguments[2]); }
    catch IoError { return 10; }
    catch Utf8Error { return 11; }
    catch CapacityError { return 12; }
    catch LayoutError { return 13; }
    catch AllocationError { return 14; }
}
'''

FAILURE_PROGRAM = '''
import bootstrap.names;
import std.memory;
import bootstrap.memory;
import std.string;
extern "c" void arm_failure();

fatal StorageError;

i32 run() {
    // A chunk no larger than its header gives every allocation its own
    // malloc, so the test can fail each allocation point in turn.
    ArenaAllocator arena(usize(16));
    defer arena.deinit();
    Memory memory(arena);
    NameInterner names = name_interner(memory);
    usize index = usize(0);
    while (index < usize(8)) {
        Memory allocator = memory;
        String(Memory) text(allocator, "existing");
        text.append_usize(index);
        names.intern(text.as_str());
        index = index + usize(1);
    }
    NameId first = names.at(usize(0));
    arm_failure();
    names.intern("a-new-owned-name");
    if (names.len() != usize(9)) { return 3; }
    NameId last = names.at(usize(8));
    if (names.text(last) != "a-new-owned-name") { return 4; }
    if (names.text(first) != "existing0") { return 2; }
    return 0;
}
i32 main(&in str[] arguments) { return run(); }
'''

STORAGE_PROGRAM = '''
import bootstrap.project;
import bootstrap.frontend;
import bootstrap.names;
import bootstrap.source;
import bootstrap.syntax;
import bootstrap.parser;
import bootstrap.diagnostics;
import std.collections.vector;
import std.collections.arena;
import std.string;
import std.memory;
import bootstrap.memory;

fatal StorageError;

NodeRef project_root(&in ProjectBuilder builder, ParsedFileId file, usize index) {
    &in FrontendProject project = builder.project();
    &in FrontendContext context = project.frontend();
    return context.root(file, index);
}
SourceSpan node_span(&in ProjectBuilder builder, NodeRef reference) {
    &in FrontendProject project = builder.project();
    &in FrontendContext context = project.frontend();
    &in SyntaxNode node = context.node(reference);
    return node.source_span();
}
i32 run(str probe) {
    ArenaAllocator arena(usize(4096));
    defer arena.deinit();
    Memory memory(arena);
    ProjectOptions options = project_options(memory);
    if (options.maximum_diagnostics() != usize(100)) { return 1; }
    options.set_maximum_diagnostics(usize(0));
    if (options.maximum_diagnostics() != usize(1)) { return 2; }
    options.add_module_root("selfhost");
    options.add_module_root("jack");
    options.add_stub("hardware", "test.hardware");
    if (options.module_root(usize(0)) != "selfhost") { return 3; }
    &in ModuleOverride override = options.stub(usize(0));
    if (override.replacement_name() != "test.hardware") { return 4; }

    ProjectBuilder builder = project_builder(memory);
    NameId module_name = builder.intern("fixture");
    NameId path = builder.intern("fixture.jack");
    NameId name = builder.intern("value");
    Memory allocator = memory;
    String(Memory) source(allocator, "import hardware as hw; i32 value = 1;");
    DiagnosticBag diagnostics(memory, usize(1));
    ParsedFileId file = builder.parse_source("fixture.jack", source, diagnostics, options.parser_options());
    ModuleId module_id = builder.add_module(module_name, path, file, ModuleState.loaded);
    ScopeId scope_id = builder.add_scope(ScopeLink.none, ModuleLink.present(module_id), SymbolLink.none);
    NodeRef node = project_root(builder, file, usize(1));
    NodeRef import_node = project_root(builder, file, usize(0));
    NameId requested = builder.intern("hardware");
    NameId effective = builder.intern("test.hardware");
    NameId alias = builder.intern("hw");
    usize edge_index = builder.add_import(module_id, import_node,
        NameLink.present(requested), NameLink.present(effective), NameLink.present(alias));
    builder.resolve_import(edge_index, ModuleLink.present(module_id));
    SourceSpan span = node_span(builder, node);
    DeclarationModifiers modifiers = declaration_modifiers(u32(0), false);
    SymbolId symbol_id = builder.add_symbol(name, SymbolKind.global, scope_id,
        SymbolLink.none, SymbolOrigin.source(node, span), modifiers);
    ScopeId nested_scope = builder.add_lexical_scope(scope_id, SymbolLink.present(symbol_id), node);
    builder.add_occurrence(node, span, scope_id, OccurrenceRole.declaration,
        ReferenceStatus.resolved(symbol_id));
    usize deferred_index = builder.add_occurrence(node, span, scope_id, OccurrenceRole.member,
        ReferenceStatus.deferred(DeferredReason.receiver_type));
    builder.bind_occurrence(deferred_index, ReferenceStatus.resolved(symbol_id));
    if (true) {
        &in FrontendProject current = builder.project();
        if (current.deferred_count() != usize(0)) { return 24; }
    }
    builder.bind_occurrence(deferred_index, ReferenceStatus.deferred(DeferredReason.generic_type));
    builder.set_module_state(module_id, ModuleState.loading);
    builder.set_module_state(module_id, ModuleState.loaded);

    ProjectBuilder other = project_builder(memory);
    ScopeId foreign_scope = other.add_scope(ScopeLink.none, ModuleLink.none, SymbolLink.none);
    NameId foreign_name = other.intern("foreign");
    SymbolId foreign_symbol = other.add_symbol(foreign_name, SymbolKind.builtin_type,
        foreign_scope, SymbolLink.none, SymbolOrigin.builtin, modifiers);
    if (probe == "foreign-parent-scope") {
        builder.add_scope(ScopeLink.present(foreign_scope), ModuleLink.none, SymbolLink.none);
        return 5;
    }
    if (probe == "foreign-symbol-reference") {
        builder.add_occurrence(node, span, scope_id, OccurrenceRole.read,
            ReferenceStatus.resolved(foreign_symbol));
        return 6;
    }
    if (probe == "rebind-to-foreign-symbol") {
        builder.bind_occurrence(deferred_index, ReferenceStatus.resolved(foreign_symbol));
        return 25;
    }
    if (probe == "bind-missing-occurrence") {
        builder.bind_occurrence(usize(999), ReferenceStatus.deferred(DeferredReason.receiver_type));
        return 26;
    }
    Diagnostic failure = locationless_diagnostic(memory, DiagnosticSeverity.error, "test.poison", "poison");
    IssueId foreign_issue = other.report_issue(diagnostics, failure);
    other.poison(foreign_symbol, foreign_issue);
    if (probe == "rebind-to-foreign-issue") {
        builder.bind_occurrence(deferred_index, ReferenceStatus.invalid(foreign_issue));
        return 34;
    }
    other.set_diagnostic_budget(usize(1));
    Diagnostic omitted = locationless_diagnostic(memory, DiagnosticSeverity.error, "test.omitted", "omitted");
    IssueId omitted_issue = other.report_issue(diagnostics, omitted);
    Diagnostic repeated = locationless_diagnostic(memory, DiagnosticSeverity.error, "test.omitted", "omitted");
    IssueId repeated_issue = other.report_issue(diagnostics, repeated);
    if (omitted_issue.equals(repeated_issue) == false) { return 35; }
    if (diagnostics.len() != usize(1) || diagnostics.omitted() != usize(1)) { return 36; }
    if (true) {
        &in FrontendProject failed = other.project();
        &in SymbolRecord poisoned = failed.symbol(foreign_symbol);
        if (failed.has_errors() == false || poisoned.is_poisoned() == false) { return 27; }
    }
    FrontendProject failed_project = finish_project(other);
    FrontendProject moved_failed_project = failed_project;
    if (moved_failed_project.issue_count() != usize(2)) { return 37; }
    if (moved_failed_project.issue(omitted_issue).detail().code_text() != "test.omitted") { return 38; }

    SourceSpan outside = source_span(span.source_id(), usize(0), usize(999), usize(1), usize(1));
    if (probe == "occurrence-outside-source") {
        builder.add_occurrence(node, outside, scope_id, OccurrenceRole.read, ReferenceStatus.deferred(DeferredReason.receiver_type));
        return 28;
    }
    if (probe == "import-from-non-import") {
        builder.add_import(module_id, node, NameLink.none, NameLink.none, NameLink.none);
        return 29;
    }

    FrontendProject project = finish_project(builder);
    FrontendProject moved = project;
    if (moved.module_count() != usize(1) || moved.symbol_count() != usize(1)
        || moved.scope_count() != usize(2) || moved.occurrence_count() != usize(2)
        || moved.deferred_count() != usize(1) || moved.has_errors()) { return 7; }
    if (moved.name(name) != "value") { return 8; }
    &in ScopeRecord nested = moved.scope(nested_scope);
    ScopeLocation location = nested.source_location();
    bool same_node = match (&in location) {
        .builtin => false,
        .module_file(_) => false,
        .source(reference) => reference.equals(node),
    };
    if (same_node == false) { return 33; }
    if (moved.import_count() != usize(1)) { return 30; }
    &in ImportRecord edge = moved.import_edge(edge_index);
    if (edge.load_state() != ImportState.resolved) { return 31; }
    NameLink stored_requested = edge.requested_name();
    bool same_request = match (&in stored_requested) {
        .none => false,
        .present(id) => id.equals(requested),
    };
    if (same_request == false) { return 32; }
    &in SymbolRecord symbol = moved.symbol(symbol_id);
    if (symbol.symbol_kind() != SymbolKind.global) { return 9; }
    &in ModuleRecord module_record = moved.module_record(module_id);
    ParsedFileId recorded_file = module_record.parsed_file();
    if (recorded_file.equals(file) == false) { return 20; }
    if (probe == "finished-foreign-name") { moved.name(foreign_name); return 21; }
    if (probe == "finished-foreign-symbol") { moved.symbol(foreign_symbol); return 22; }
    if (probe == "finished-module-past-end") { moved.module_at(usize(1)); return 23; }
    return 0;
}
i32 main(&in str[] arguments) {
    str probe = "";
    if (len(arguments) > usize(1)) { probe = arguments[1]; }
    return run(probe);
}
'''



ANALYSIS_BUDGET_PROGRAM = '''
import bootstrap.analysis;
import bootstrap.diagnostics;
import bootstrap.frontend;
import bootstrap.names;
import bootstrap.project;
import bootstrap.source;
import bootstrap.syntax;
import std.collections.arena;
import std.collections.vector;
import std.memory;
import bootstrap.memory;
import std.string;

i32 verify(str bad_path, str good_path, str probe) raises Utf8Error {
    ArenaAllocator arena(usize(4096));
    defer arena.deinit();
    Memory memory(arena);
    ProjectOptions options = project_options(memory);
    options.set_maximum_diagnostics(usize(1));

    DiagnosticBag full(memory, usize(1));
    full.add(locationless_diagnostic(memory, DiagnosticSeverity.error,
        "test.preexisting", "preexisting"));
    full.add(locationless_diagnostic(memory, DiagnosticSeverity.error,
        "test.preexisting", "preexisting"));
    if (full.len() != usize(1)) { return 1; }
    FrontendProject first = analyze_project(memory, bad_path, options, full);
    if (first.has_errors() == false || first.issue_count() != usize(2)) { return 2; }
    if (full.len() != usize(1) || full.omitted() != usize(2)) { return 3; }

    usize invalid = usize(0);
    usize index = usize(0);
    while (index < first.occurrence_count()) {
        ReferenceStatus status = first.occurrence(index).binding();
        match (&in status) {
            .invalid(cause) { first.issue(cause); invalid = invalid + usize(1); }
            _ { }
        }
        index = index + usize(1);
    }
    if (invalid != usize(2)) { return 4; }

    DiagnosticBag empty(memory, usize(0));
    FrontendProject second = analyze_project(memory, bad_path, options, empty);
    if (empty.len() != usize(1) || empty.omitted() != usize(1)
        || second.has_errors() == false || second.issue_count() != usize(2)) {
        return 5;
    }

    IssueId foreign = first.issue_at(usize(0));
    if (probe == "foreign-issue") { second.issue(foreign); return 6; }
    FrontendProject moved = first;
    moved.issue(foreign);

    DiagnosticBag unrelated(memory, usize(2));
    unrelated.add(locationless_diagnostic(memory, DiagnosticSeverity.error,
        "test.preexisting", "preexisting"));
    FrontendProject valid = analyze_project(memory, good_path, options, unrelated);
    if (valid.has_errors() || valid.issue_count() != usize(0)
        || unrelated.len() != usize(1) || unrelated.omitted() != usize(0)) {
        return 7;
    }
    return 0;
}

i32 main(&in str[] arguments) {
    str probe = "";
    if (len(arguments) > usize(3)) { probe = arguments[3]; }
    try { return verify(arguments[1], arguments[2], probe); }
    catch Utf8Error { return 20; }
}
'''

# What each probe is rejected with, and where it becomes fatal (D22, E7).
INTERNER_REJECTIONS = {
    'foreign-name': ('NameReferenceError', 'NameInterner.text'),
    'index-past-end': ('NameReferenceError', 'NameInterner.at'),
}
STORAGE_REJECTIONS = {
    'foreign-parent-scope': ('ProjectReferenceError', 'FrontendProject.scope'),
    'foreign-symbol-reference': ('ProjectReferenceError', 'FrontendProject.symbol'),
    'rebind-to-foreign-symbol': ('ProjectReferenceError', 'FrontendProject.symbol'),
    'bind-missing-occurrence': ('BoundsError', 'ProjectBuilder.bind_occurrence'),
    'rebind-to-foreign-issue': ('ProjectReferenceError', 'FrontendProject.issue_at'),
    'occurrence-outside-source': ('ProjectReferenceError', 'check_source_origin'),
    'import-from-non-import': ('ProjectReferenceError', 'ProjectBuilder.add_import'),
    'finished-foreign-name': ('NameReferenceError', 'NameInterner.text'),
    'finished-foreign-symbol': ('ProjectReferenceError', 'FrontendProject.symbol'),
    'finished-module-past-end': ('ProjectReferenceError', 'FrontendProject.module_at'),
}
BUDGET_REJECTIONS = {
    'foreign-issue': ('ProjectReferenceError', 'FrontendProject.issue'),
}


class BootstrapProjectTests(unittest.TestCase):
    def test_analysis_budget_and_issue_identity_match_all_runtimes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            entry = root / "budget.jack"
            bad = root / "bad.jack"
            good = root / "good.jack"
            entry.write_text(ANALYSIS_BUDGET_PROGRAM)
            bad.write_text("module bad; i32 result = missing_one + missing_two;")
            good.write_text("module good; i32 result = 42;")
            options = CompilationOptions(module_roots=(ROOT / "selfhost", ROOT / "jack"))
            driver = CompilerDriver(print_handler=None)
            program = driver.compile_hir(entry, options)
            arguments = ["budget", str(bad), str(good)]
            status, stdout, stderr = run_hir_isolated(
                program, arguments, timeout=240, label="analysis-budget",
            )
            self.assertEqual((0, "", ""), (status, stdout, stderr))
            for name, rejection in BUDGET_REJECTIONS.items():
                with self.subTest(probe=name):
                    self.assertEqual(rejection, isolated_fatal_error(
                        self, program, [*arguments, name], timeout=240, label=name))
            for backend, optimization in (("llvm", 0), ("llvm", 2)):
                with self.subTest(backend=backend, optimization=optimization):
                    output = root / f"{backend}-{optimization}"
                    driver.compile_executable(
                        entry, CompilationOptions(
                            module_roots=options.module_roots, backend=backend,
                            optimization=optimization, output=output,
                        ),
                    )
                    result = subprocess.run(
                        [str(output), str(bad), str(good)],
                        capture_output=True, text=True, timeout=45,
                    )
                    self.assertEqual((0, "", ""),
                                     (result.returncode, result.stdout, result.stderr))
                    for name, rejection in BUDGET_REJECTIONS.items():
                        with self.subTest(probe=name):
                            self.assertEqual(rejection, native_fatal_error(
                                self, output, [str(bad), str(good), name]))

    def test_checked_project_storage_and_movement(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / 'storage.jack'
            entry.write_text(STORAGE_PROGRAM)
            options = CompilationOptions(module_roots=(ROOT / 'selfhost',))
            program = CompilerDriver(print_handler=None).compile_hir(entry, options)
            # A rejection ends the program, and the arena is still released.
            for name in (None, *STORAGE_REJECTIONS):
                with self.subTest(probe=name):
                    pointers = []

                    def allocate(size):
                        pointer = malloc(size)
                        pointers.append(pointer)
                        return pointer

                    externs = {**default_runtime_externs(), 'malloc': allocate}
                    if name is None:
                        status = Interpreter(externs=externs).eval_hir_program(
                            program, ['storage'])
                        self.assertEqual(0, status)
                    else:
                        self.assertEqual(STORAGE_REJECTIONS[name], interpreted_fatal_error(
                            self, program, ['storage', name], externs))
                    self.assertTrue(pointers)
                    self.assertTrue(all(not pointer.allocation.live for pointer in pointers))
            for backend, optimization in (('llvm', 0), ('llvm', 2)):
                with self.subTest(backend=backend, optimization=optimization):
                    output = Path(directory) / f'{backend}-{optimization}'
                    CompilerDriver(print_handler=None).compile_executable(
                        entry, CompilationOptions(module_roots=options.module_roots,
                            backend=backend, optimization=optimization, output=output)
                    )
                    result = subprocess.run([str(output)], capture_output=True, text=True, timeout=30)
                    self.assertEqual(0, result.returncode, result.stderr)
                    for name, rejection in STORAGE_REJECTIONS.items():
                        with self.subTest(probe=name):
                            self.assertEqual(rejection, native_fatal_error(self, output, [name]))

    def test_failed_interning_is_fatal_and_releases_allocations(self):
        # Allocation failures are fatal in the bootstrap (D22, E7); the
        # deferred statements they leave through still free every chunk.
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / 'failure.jack'
            entry.write_text(FAILURE_PROGRAM)
            program = CompilerDriver(print_handler=None).compile_hir(
                entry, CompilationOptions(module_roots=(ROOT / 'selfhost',))
            )
            failures = [None]
            for fail_at in failures:
                with self.subTest(fail_at=fail_at):
                    count = 0
                    armed = False
                    pointers = []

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
                        status = Interpreter(externs=externs).eval_hir_program(program, ['failure'])
                        self.assertEqual(0, status)
                        self.assertGreater(count, 1)
                        failures.extend(range(1, count + 1))
                    else:
                        error, _ = interpreted_fatal_error(self, program, ['failure'], externs)
                        self.assertEqual('AllocationError', error)
                    self.assertTrue(pointers)
                    self.assertTrue(all(not pointer.allocation.live for pointer in pointers))

    def test_canonical_paths_and_buffer_resize_match_all_runtimes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            target = root / ('long-name-' * 16)
            target.mkdir()
            source = target / 'source.jack'
            source.write_text('')
            link = root / 'alias.jack'
            link.symlink_to(source)
            entry = root / 'paths.jack'
            entry.write_text(PATH_PROGRAM)
            program = CompilerDriver(print_handler=None).compile_hir(entry, CompilationOptions())
            arguments = ['paths', str(link), str(source.resolve())]
            status = Interpreter(externs=default_runtime_externs()).eval_hir_program(program, arguments)
            self.assertEqual(0, status)
            for backend, optimization in (('llvm', 0), ('llvm', 2)):
                with self.subTest(backend=backend, optimization=optimization):
                    output = root / f'{backend}-{optimization}'
                    CompilerDriver(print_handler=None).compile_executable(
                        entry, CompilationOptions(backend=backend, optimization=optimization, output=output)
                    )
                    result = subprocess.run([str(output), *arguments[1:]], capture_output=True, text=True)
                    self.assertEqual(0, result.returncode, result.stderr)
                    self.assertEqual('', result.stdout)

    def test_interner_growth_movement_identity_and_insertion_order(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / 'main.jack'
            entry.write_text(INTERNER)
            options = CompilationOptions(module_roots=(ROOT / 'selfhost',))
            program = CompilerDriver(print_handler=None).compile_hir(entry, options)
            with redirect_stdout(io.StringIO()):
                status = Interpreter(externs=default_runtime_externs()).eval_hir_program(
                    program, ['interner-test']
                )
            self.assertEqual(0, status)
            for name, rejection in INTERNER_REJECTIONS.items():
                with self.subTest(probe=name):
                    self.assertEqual(rejection, interpreted_fatal_error(
                        self, program, ['interner-test', name]))
            for backend, optimization in (('llvm', 0), ('llvm', 2)):
                with self.subTest(backend=backend, optimization=optimization):
                    output = Path(directory) / f'{backend}-{optimization}'
                    CompilerDriver(print_handler=None).compile_executable(
                        entry, CompilationOptions(
                            module_roots=options.module_roots, backend=backend,
                            optimization=optimization, output=output,
                        )
                    )
                    result = subprocess.run([str(output)], capture_output=True, text=True)
                    self.assertEqual(0, result.returncode, result.stderr)
                    self.assertEqual('', result.stdout)
                    for name, rejection in INTERNER_REJECTIONS.items():
                        with self.subTest(probe=name):
                            self.assertEqual(rejection, native_fatal_error(self, output, [name]))


if __name__ == '__main__':
    unittest.main()
