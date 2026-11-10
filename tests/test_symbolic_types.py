"""Checked symbolic storage and capture-free substitution conformance."""

from copy import deepcopy
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

from jack.compiler_driver import CompilationOptions, CompilerDriver
from tests.bootstrap_interpreter_runner import run_hir_isolated


ROOT = Path(__file__).resolve().parents[1]
ROOTS = (ROOT / "selfhost", ROOT / "jack")

PROGRAM = '''
import bootstrap.project;
import bootstrap.names;
import bootstrap.frontend;
import bootstrap.source;
import bootstrap.syntax;
import bootstrap.diagnostics;
import bootstrap.type_model;
import bootstrap.types;
import bootstrap.symbolic_storage;
import bootstrap.type_terms;
import std.collections.vector;
import std.collections.arena;
import std.memory;
import bootstrap.memory;
import std.string;

SymbolId declare_parameter(&inout ProjectBuilder builder, ParsedFileId file, ChildRange parameters,
    ScopeId scope, usize index, str spelling)
    raises CapacityError, LayoutError, AllocationError, BoundsError, ProjectReferenceError,
        FrontendReferenceError, NameReferenceError {
    NodeRef node = builder.project().frontend().reference(file, builder.project().frontend().file(file).child(parameters, index));
    SyntaxData parameter = builder.project().frontend().node(node).payload();
    match (&in parameter) {
        .parameter(name, modifiers, _, _) {
            return builder.add_symbol(builder.intern(spelling), SymbolKind.parameter, scope,
                SymbolLink.none, SymbolOrigin.source(node, name), modifiers);
        }
        _ { raise ProjectReferenceError { }; }
    }
}

i32 run() raises CapacityError, LayoutError, AllocationError, BoundsError,
    ProjectReferenceError, FrontendReferenceError, SourceMapError,
    SyntaxValidationError, ArenaHandleError, NameReferenceError, Utf8Error {
    ArenaAllocator arena(usize(4096));
    defer arena.deinit();
    Memory memory(arena);
    ProjectBuilder builder = project_builder(memory);
    ProjectOptions options = project_options(memory);
    DiagnosticBag diagnostics(memory, usize(10));
    Memory allocator = memory;
    String(Memory) source(allocator,
        "void params(comptime usize N, comptime usize M) {}");
    ParsedFileId file = builder.parse_source("terms.jack", source, diagnostics, options.parser_options());
    NodeRef root = builder.project().frontend().root(file, usize(0));
    SyntaxData data = builder.project().frontend().node(root).payload();
    ChildRange parameters;
    match (&in data) { .function_declaration(_, _, _, items, _, _) { parameters = items; } _ { return 1; } }
    ScopeId scope = builder.add_scope(ScopeLink.none, ModuleLink.none, SymbolLink.none);
    SymbolId n = declare_parameter(builder, file, parameters, scope, usize(0), "N");
    SymbolId m = declare_parameter(builder, file, parameters, scope, usize(1), "M");
    NameId byte_name = builder.intern("u8");
    NameId int_name = builder.intern("i32");
    FrontendProject project = finish_project(builder);
    TypeTables tables = type_tables(project.identity_value(), memory);
    tables.prepare(project);
    TypeId byte_type = tables.intern(TypeShape.primitive(byte_name));
    TypeId int_type = tables.intern(TypeShape.primitive(int_name));
    TermId one = intern_term(project, tables, TermShape.integer(usize(1), int_type));
    TermId three = intern_term(project, tables, TermShape.integer(usize(3), int_type));
    TermId four = intern_term(project, tables, TermShape.integer(usize(4), int_type));
    TermId n_term = intern_term(project, tables, TermShape.binding(n));
    TermId m_term = intern_term(project, tables, TermShape.binding(m));
    TermId collision = intern_term(project, tables,
        TermShape.integer(usize(128) ^ n.symbol_ordinal(), int_type));
    if (collision.equals(n_term)) { return 3; }
    if (intern_term(project, tables, TermShape.binding(n)).equals(n_term) == false) { return 4; }
    TermId sum = intern_term(project, tables, TermShape.binary(SyntaxOperator.add, m_term, one));
    SubstitutionId empty = tables.terms().substitution_at(usize(0));
    tables.terms_mut().add_origin(project, sum, root, empty);
    TermId reversed = intern_term(project, tables, TermShape.binary(SyntaxOperator.add, one, m_term));
    if (sum.equals(reversed)) { return 5; }
    Memory inner_allocator = memory;
    Vector(SubstitutionBinding, Memory) inner_bindings(inner_allocator, usize(1));
    inner_bindings.push(SubstitutionBinding { parameter = n, argument = TypeArgument.value(sum) });
    Memory outer_allocator = memory;
    Vector(SubstitutionBinding, Memory) outer_bindings(outer_allocator, usize(1));
    outer_bindings.push(SubstitutionBinding { parameter = m, argument = TypeArgument.value(three) });
    SubstitutionId inner = tables.terms_mut().intern_substitution(project, inner_bindings.as_slice());
    SubstitutionId outer = tables.terms_mut().intern_substitution(project, outer_bindings.as_slice());
    // Origins may refer to environments containing the same shared literal.
    // Composing semantic bindings must not recursively compose that provenance.
    tables.terms_mut().add_origin(project, one, root, inner);
    SubstitutionId composed = compose_substitutions(project, tables, outer, inner, usize(0));
    usize dependency_start = tables.terms().operand_count();
    tables.terms_mut().add_operand(n_term);
    TermId invocation = intern_term(project, tables,
        TermShape.computation(root, empty, dependency_start, usize(1)));
    if (tables.terms().term(invocation).is_stable()) { return 25; }
    if (apply_term(project, tables, invocation, outer, usize(0)).equals(invocation) == false) { return 26; }
    TermId captured = apply_term(project, tables, invocation, inner, usize(0));
    TermId captured_then_outer = apply_term(project, tables, captured, outer, usize(0));
    TermId captured_composed = apply_term(project, tables, invocation, composed, usize(0));
    if (captured_then_outer.equals(captured_composed) == false) { return 27; }
    usize nested_start = tables.terms().operand_count();
    tables.terms_mut().add_operand(invocation);
    TermId nested = intern_term(project, tables,
        TermShape.computation(root, empty, nested_start, usize(1)));
    TermId nested_inner = apply_term(project, tables, nested, inner, usize(0));
    if (apply_term(project, tables, nested_inner, outer, usize(0)).equals(
        apply_term(project, tables, nested, composed, usize(0))) == false) { return 28; }
    TermId composed_value = apply_term(project, tables, n_term, composed, usize(0));
    TermId intermediate = apply_term(project, tables, n_term, inner, usize(0));
    TermId sequential = apply_term(project, tables, intermediate, outer, usize(0));
    if (composed_value.equals(sequential) == false || composed_value.equals(four)) { return 6; }
    usize applications_before = tables.terms().application_count();
    usize shared_origins_before = tables.terms().origin_count();
    usize repeated = usize(0);
    while (repeated < usize(100)) {
        if (apply_term(project, tables, n_term, composed, usize(0)).equals(composed_value) == false) { return 22; }
        repeated = repeated + usize(1);
    }
    if (tables.terms().application_count() != applications_before
        || tables.terms().origin_count() != shared_origins_before) { return 23; }
    TermShape result = tables.terms().term(composed_value).term_shape();
    match (&in result) {
        .binary(operation, left, right) {
            if (operation != SyntaxOperator.add || left.equals(three) == false || right.equals(one) == false) { return 7; }
        }
        _ { return 8; }
    }
    Memory simultaneous_allocator = memory;
    Vector(SubstitutionBinding, Memory) simultaneous_bindings(simultaneous_allocator, usize(2));
    simultaneous_bindings.push(SubstitutionBinding { parameter = n, argument = TypeArgument.value(m_term) });
    simultaneous_bindings.push(SubstitutionBinding { parameter = m, argument = TypeArgument.value(three) });
    SubstitutionId simultaneous = tables.terms_mut().intern_substitution(project, simultaneous_bindings.as_slice());
    if (apply_term(project, tables, n_term, simultaneous, usize(0)).equals(m_term) == false) { return 9; }
    TypeId dependent_array = tables.intern(TypeShape.symbolic_array(byte_type, sum));
    TypeId substituted_array = apply_type(project, tables, dependent_array, outer, usize(0));
    TypeShape array_shape = tables.shape(substituted_array);
    match (&in array_shape) {
        .symbolic_array(_, extent) {
            if (extent.equals(composed_value) == false) { return 10; }
            if (tables.terms().source_for(extent).equals(root) == false) { return 24; }
        }
        _ { return 11; }
    }
    Memory literal_allocator = memory;
    Vector(SubstitutionBinding, Memory) literal_binding(literal_allocator, usize(1));
    literal_binding.push(SubstitutionBinding { parameter = n, argument = TypeArgument.value(four) });
    SubstitutionId literal = tables.terms_mut().intern_substitution(project, literal_binding.as_slice());
    TypeId direct_array = tables.intern(TypeShape.symbolic_array(byte_type, n_term));
    TypeId fixed = apply_type(project, tables, direct_array, literal, usize(0));
    TypeShape fixed_shape = tables.shape(fixed);
    match (&in fixed_shape) { .array(element, count) { if (element.equals(byte_type) == false || count != usize(4)) { return 12; } } _ { return 13; } }
    bool rejected = false;
    Memory invalid_allocator = memory;
    Vector(SubstitutionBinding, Memory) invalid_bindings(invalid_allocator, usize(2));
    invalid_bindings.push(SubstitutionBinding { parameter = n, argument = TypeArgument.type_value(byte_type) });
    try { tables.terms_mut().intern_substitution(project, invalid_bindings.as_slice()); }
    catch ProjectReferenceError { rejected = true; }
    if (rejected == false) { return 19; }
    invalid_bindings.clear();
    invalid_bindings.push(SubstitutionBinding { parameter = n, argument = TypeArgument.value(one) });
    invalid_bindings.push(SubstitutionBinding { parameter = n, argument = TypeArgument.value(three) });
    rejected = false;
    try { tables.terms_mut().intern_substitution(project, invalid_bindings.as_slice()); }
    catch ProjectReferenceError { rejected = true; }
    if (rejected == false) { return 20; }
    tables.terms_mut().add_origin(project, one, root, empty);
    usize origins_before = tables.terms().origin_count();
    tables.terms_mut().add_origin(project, one, root, empty);
    if (tables.terms().origin_count() != origins_before) { return 14; }
    ProjectBuilder foreign_builder = project_builder(memory);
    FrontendProject foreign = finish_project(foreign_builder);
    SymbolicTables foreign_terms = symbolic_tables(foreign.identity_value(), memory);
    foreign_terms.begin(foreign.identity_value());
    TermId foreign_term = foreign_terms.intern(foreign, TermShape.integer(usize(1), int_type));
    rejected = false;
    try { tables.terms().term(foreign_term); } catch ProjectReferenceError { rejected = true; }
    if (rejected == false) { return 15; }
    rejected = false;
    try { apply_term(project, tables, one, foreign_terms.substitution_at(usize(0)), usize(0)); }
    catch ProjectReferenceError { rejected = true; }
    if (rejected == false) { return 21; }
    tables.enter_bodies(project.identity_value());
    TypeTables moved = move tables;
    TermShape retained = moved.terms().term(one).term_shape();
    match (&in retained) { .integer(value, _) { if (value != usize(1)) { return 17; } } _ { return 18; } }
    moved.finish_bodies(project.identity_value());
    validate_typed_tables(project, moved);
    rejected = false;
    try { moved.terms_mut(); } catch ProjectReferenceError { rejected = true; }
    if (rejected == false) { return 16; }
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
    catch SourceMapError { return 46; }
    catch SyntaxValidationError { return 47; }
    catch ArenaHandleError { return 48; }
    catch NameReferenceError { return 49; }
    catch Utf8Error { return 50; }
}
'''


class SymbolicTypesTests(unittest.TestCase):
    def test_storage_and_substitution_conformance(self):
        with tempfile.TemporaryDirectory() as directory:
            entry = Path(directory) / "symbolic.jack"
            entry.write_text(PROGRAM)
            driver = CompilerDriver(print_handler=None)
            # One frontend serves the interpreter and every native build.
            frontend = driver.compile_frontend(entry, CompilationOptions(module_roots=ROOTS))
            expected = run_hir_isolated(deepcopy(frontend.program), ["symbolic"], timeout=180,
                                        label="symbolic storage and substitution")
            self.assertEqual((0, "", ""), expected)
            for backend in ("llvm",):
                for optimization in (0, 2):
                    with self.subTest(backend=backend, optimization=optimization):
                        started = time.perf_counter()
                        print(f"symbolic {backend} -O{optimization} build started", file=sys.stderr, flush=True)
                        executable = Path(directory) / f"{backend}-{optimization}"
                        driver.emit_executable(
                            driver.lower_backend_program(deepcopy(frontend)), entry,
                            CompilationOptions(backend=backend, optimization=optimization,
                                               output=executable, module_roots=ROOTS))
                        result = subprocess.run([executable], capture_output=True,
                                                text=True, timeout=30)
                        self.assertEqual(expected, (result.returncode, result.stdout, result.stderr))
                        print(f"symbolic {backend} -O{optimization}: "
                              f"{time.perf_counter() - started:.2f}s", file=sys.stderr, flush=True)

